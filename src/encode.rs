//! 真实编码管线：解码 → 按 EXIF 摆正 → 缩放 → 编码 → 原子落盘。
//!
//! 全部工作放在后台线程里跑，通过 `Pool` 把进度与结果回传给 UI。
//! 编码器分工：
//!   - JPEG：`mozjpeg-rs`（mozjpeg 的纯 Rust 移植：progressive + trellis 量化 +
//!           两遍优化霍夫曼 + 过冲去振铃，同画质比 baseline 小 30%~55%）
//!   - PNG ：`oxipng`（libdeflate 重压 + 色彩类型/位深/调色板归约）收尾，
//!           有损档先用 `imagequant` 量化到 N 色调色板，见 `png` 模块
//!   - WebP：`libwebp-sys2`（真 libwebp，有损编码，静态链接 C 源码）

use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Instant;

use image::imageops::FilterType;
use image::{DynamicImage, GenericImageView, ImageDecoder};

use crate::exif::{Container, Exif};
use crate::i18n::{t, tf};
use crate::model::{clean_suffix, OUT_SAME_DIR};
use crate::model::{target_dims, CompressMode, Conflict, OutFormat, Settings};
use crate::png;

// ---------------------------------------------------------------- 取消标记

use std::cell::RefCell;

thread_local! {
    /// 当前工作线程正在跑的任务对应的取消标记（暂停 / 停止 / 重配参数时置位）
    static CANCEL_TOKEN: RefCell<Option<Arc<AtomicBool>>> = const { RefCell::new(None) };
}

/// 被暂停 / 停止打断时的固定错误标记（不进翻译表，Pool 用字符串相等区分「被打断」和真失败）
pub const CANCELLED: &str = "\u{0}cancelled";

/// 给一段工作设置线程级取消标记；离开作用域自动恢复（panic 也会恢复）
pub fn with_cancel<R>(token: Arc<AtomicBool>, f: impl FnOnce() -> R) -> R {
    struct Restore(Option<Arc<AtomicBool>>);
    impl Drop for Restore {
        fn drop(&mut self) {
            CANCEL_TOKEN.with(|c| *c.borrow_mut() = self.0.take());
        }
    }
    let prev = CANCEL_TOKEN.with(|c| c.borrow_mut().take());
    CANCEL_TOKEN.with(|c| *c.borrow_mut() = Some(token));
    let _guard = Restore(prev);
    f()
}

/// 当前任务是否已被要求中止（编码 / 量化 / 搜索的各个阶段检查它）
#[inline]
pub(crate) fn cancelled() -> bool {
    CANCEL_TOKEN.with(|c| {
        c.borrow()
            .as_ref()
            .is_some_and(|t| t.load(Ordering::Relaxed))
    })
}

/// 暂停 / 停止后让 Windows 立刻回收进程工作集（把已释放的缓冲区还给系统，
/// 而不是留在进程私有堆里看起来仍占着几百 MB）。其它平台无操作。
pub fn trim_working_set() {
    #[cfg(target_os = "windows")]
    unsafe {
        let h = windows_sys::Win32::System::Threading::GetCurrentProcess();
        windows_sys::Win32::System::ProcessStatus::EmptyWorkingSet(h);
    }
}

// ---------------------------------------------------------------- 格式

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Format {
    Jpeg,
    Png,
    Webp,
    Avif,
}

impl Format {
    pub fn ext(self) -> &'static str {
        match self {
            Self::Jpeg => "jpg",
            Self::Png => "png",
            Self::Webp => "webp",
            Self::Avif => "avif",
        }
    }

    fn container(self) -> Container {
        match self {
            Self::Jpeg => Container::Jpeg,
            Self::Png => Container::Png,
            Self::Webp => Container::Webp,
            Self::Avif => Container::Avif,
        }
    }
}

/// 按文件头魔数识别真实格式，**不信扩展名**：壁纸站常见「.png」其实是 JPEG
/// （或反过来）。按扩展名匹配压缩算法会走错路：假 PNG 被当成真 PNG 去做无损重压 /
/// 调色板量化，一张几 MB 的照片要耗几秒到十几秒，最后还因为「没压小」丢掉结果。
pub(crate) fn sniff_format_bytes(b: &[u8]) -> Option<Format> {
    if b.len() >= 3 && b[0] == 0xFF && b[1] == 0xD8 && b[2] == 0xFF {
        Some(Format::Jpeg)
    } else if b.len() >= 8 && b[..8] == [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A] {
        Some(Format::Png)
    } else if b.len() >= 12 && &b[..4] == b"RIFF" && &b[8..12] == b"WEBP" {
        Some(Format::Webp)
    } else if b.len() >= 12
        && &b[4..8] == b"ftyp"
        && (&b[8..12] == b"avif" || &b[8..12] == b"avis" || &b[8..12] == b"mif1")
    {
        Some(Format::Avif)
    } else {
        None
    }
}

fn source_format(src: &Path) -> Option<Format> {
    use std::io::Read;
    let mut f = fs::File::open(src).ok()?;
    let mut buf = [0u8; 16];
    let n = f.read(&mut buf).ok()?;
    sniff_format_bytes(&buf[..n])
}

/// 决定实际输出格式。`保持原格式` 遇到 BMP/GIF/TIFF/ICO 时统一落为 PNG（单帧）。
fn resolve_format(src: &Path, want: OutFormat) -> Result<(Format, Option<String>), String> {
    Ok(match want {
        OutFormat::Jpeg => (Format::Jpeg, None),
        OutFormat::Png => (Format::Png, None),
        OutFormat::Webp => (Format::Webp, None),
        OutFormat::Avif => (Format::Avif, None),
        OutFormat::Keep => match source_format(src) {
            Some(f) => (f, None),
            None => (
                Format::Png,
                Some(String::from(t("该格式不支持直接写回，已转为 PNG"))),
            ),
        },
    })
}

// ---------------------------------------------------------------- 结果

pub struct Outcome {
    pub out_path: PathBuf,
    pub out_size: u64,
    pub out_dims: (u32, u32),
    /// 实际使用的质量档（PNG 无损档为 100，量化档没用这个字段，见 `colors`）
    pub quality: u8,
    /// PNG 调色板量化用到的色数；无损或非 PNG 为 `None`
    pub colors: Option<u16>,
    /// 耗时（毫秒）
    pub ms: u128,
    pub note: Option<String>,
    /// 因同名策略被跳过
    pub skipped: bool,
    /// 已是最优结果（原图沿用、未重新编码），界面按「跳过」显示
    pub kept: bool,
}

struct Encoded {
    bytes: Vec<u8>,
    quality: u8,
    colors: Option<u16>,
    dims: (u32, u32),
    note: Option<String>,
}

// ---------------------------------------------------------------- 解码

fn decode(src: &Path) -> Result<DynamicImage, String> {
    let reader = image::ImageReader::open(src).map_err(|e| tf("打不开文件：{}", &[&e]))?;
    let reader = reader
        .with_guessed_format()
        .map_err(|e| tf("无法识别格式：{}", &[&e]))?;
    let mut decoder = reader
        .into_decoder()
        .map_err(|e| tf("初始化解码器失败：{}", &[&e]))?;

    // 手机拍的竖图靠 EXIF 记方向，像素本身是横的，这里摆正再处理
    let orientation = decoder
        .orientation()
        .unwrap_or(image::metadata::Orientation::NoTransforms);

    let mut img = DynamicImage::from_decoder(decoder).map_err(|e| tf("解码失败：{}", &[&e]))?;
    img.apply_orientation(orientation);
    Ok(img)
}

// ---------------------------------------------------------------- 尺寸

/// 高质量缩放。
///
/// 两件事：
/// 1. 大幅缩小时先用 Triangle 降一级，再交给 Lanczos3 收尾——减少细密纹理上的摩尔纹，
///    也比一步 Lanczos 便宜；
/// 2. 带透明通道的图先预乘 alpha 再缩放。直接对 RGBA 各通道插值的话，
///    透明区域的 RGB 会混进邻居的颜色，边缘发灰、体积也变大（实测 1200×700 的
///    透明 PNG 能差出 10% 以上）。
fn resize_quality(img: DynamicImage, tw: u32, th: u32, sharpen: bool) -> DynamicImage {
    let (sw, sh) = img.dimensions();
    if (sw, sh) == (tw, th) || tw == 0 || th == 0 {
        return img;
    }
    let factor = sw as f32 / tw.max(1) as f32;

    let mut out = if img.color().has_alpha() {
        let rgba = img.to_rgba8();
        let scaled = two_stage_rgba(&premultiply(&rgba), tw, th);
        DynamicImage::ImageRgba8(unpremultiply(&scaled))
    } else if factor >= 2.0 {
        let (mw, mh) = half_again(tw, th);
        img.resize_exact(mw, mh, FilterType::Triangle)
            .resize_exact(tw, th, FilterType::Lanczos3)
    } else {
        img.resize_exact(tw, th, FilterType::Lanczos3)
    };

    // 只有真的缩小了才锐化，放大或原样返回时加锐会放大噪点
    if sharpen && factor >= 1.5 {
        out = sharpen_image(out, 0.22);
    }
    out
}

fn half_again(tw: u32, th: u32) -> (u32, u32) {
    (
        (tw as u64 * 2).min(65500) as u32,
        (th as u64 * 2).min(65500) as u32,
    )
}

fn two_stage_rgba(src: &image::RgbaImage, tw: u32, th: u32) -> image::RgbaImage {
    let (sw, _) = src.dimensions();
    if sw as f32 / tw.max(1) as f32 >= 2.0 {
        let (mw, mh) = half_again(tw, th);
        let mid = image::imageops::resize(src, mw, mh, FilterType::Triangle);
        image::imageops::resize(&mid, tw, th, FilterType::Lanczos3)
    } else {
        image::imageops::resize(src, tw, th, FilterType::Lanczos3)
    }
}

fn premultiply(src: &image::RgbaImage) -> image::RgbaImage {
    let mut out = src.clone();
    for px in out.pixels_mut() {
        let a = px[3] as u32;
        if a == 255 {
            continue;
        }
        for c in 0..3 {
            px[c] = ((px[c] as u32 * a + 127) / 255) as u8;
        }
    }
    out
}

fn unpremultiply(src: &image::RgbaImage) -> image::RgbaImage {
    let mut out = src.clone();
    for px in out.pixels_mut() {
        let a = px[3] as u32;
        if a == 0 {
            // 全透明像素统一成黑色，压缩率最好，显示上也看不出来
            px[0] = 0;
            px[1] = 0;
            px[2] = 0;
            continue;
        }
        if a == 255 {
            continue;
        }
        for c in 0..3 {
            px[c] = ((px[c] as u32 * 255 + a / 2) / a).min(255) as u8;
        }
    }
    out
}

/// 轻量 unsharp mask：四邻域拉普拉斯，alpha 不动，全透明像素跳过。
fn sharpen_image(img: DynamicImage, amount: f32) -> DynamicImage {
    let buf = img.to_rgba8();
    let (w, h) = (buf.width() as usize, buf.height() as usize);
    if w < 3 || h < 3 || amount <= 0.0 || w * h > 24_000_000 {
        return DynamicImage::ImageRgba8(buf);
    }

    let src = buf.as_raw().clone();
    let mut dst = src.clone();
    let center = 1.0 + 4.0 * amount;

    for y in 1..h - 1 {
        let row = y * w * 4;
        let up = row - w * 4;
        let down = row + w * 4;
        for x in 1..w - 1 {
            let i = row + x * 4;
            if src[i + 3] == 0 {
                continue;
            }
            let (l, r) = (i - 4, i + 4);
            let (u, d) = (up + x * 4, down + x * 4);
            for c in 0..3 {
                let v = src[i + c] as f32 * center
                    - (src[l + c] as f32
                        + src[r + c] as f32
                        + src[u + c] as f32
                        + src[d + c] as f32)
                        * amount;
                dst[i + c] = v.clamp(0.0, 255.0) as u8;
            }
        }
    }

    match image::RgbaImage::from_raw(w as u32, h as u32, dst) {
        Some(img) => DynamicImage::ImageRgba8(img),
        None => DynamicImage::ImageRgba8(buf),
    }
}

// ---------------------------------------------------------------- 编码

fn encode(img: &DynamicImage, fmt: Format, quality: u8) -> Result<Vec<u8>, String> {
    encode_full(img, fmt, quality).map(|(bytes, _)| bytes)
}

/// 编码一版，顺带把「实际用到的调色板色数」带出来给界面显示。
fn encode_full(
    img: &DynamicImage,
    fmt: Format,
    quality: u8,
) -> Result<(Vec<u8>, Option<u16>), String> {
    if fmt == Format::Png {
        // 质量 100 = 无损档，其余按 `png::colors_for_quality` 量化
        let e = png::encode(img, quality)?;
        return Ok((e.bytes, e.colors));
    }
    if fmt == Format::Avif {
        return Ok((crate::avif::encode(img, quality)?, None));
    }
    Ok((encode_chroma(img, fmt, quality, quality >= 88)?, None))
}

/// `use_444` 只对 JPEG 有意义：4:4:4 保留彩色边缘，代价是体积涨一倍多。
fn encode_chroma(
    img: &DynamicImage,
    fmt: Format,
    quality: u8,
    use_444: bool,
) -> Result<Vec<u8>, String> {
    match fmt {
        Format::Jpeg => encode_jpeg(img, quality, use_444),
        // PNG / AVIF 不走色度采样，入口在 `encode_full` 里就分流了
        Format::Png => png::encode(img, quality).map(|e| e.bytes),
        Format::Webp => encode_webp(img, quality),
        Format::Avif => crate::avif::encode(img, quality),
    }
}

fn encode_jpeg(img: &DynamicImage, quality: u8, use_444: bool) -> Result<Vec<u8>, String> {
    // 解码出来的 JPEG 本来就是 RGB8，这里直接借它的像素，不再整张拷一份
    // （4K 图一次拷贝 36MB，而目标体积模式下每张图要编码好几次）
    let rgb = match img {
        DynamicImage::ImageRgb8(b) => std::borrow::Cow::Borrowed(b.as_raw()),
        other => std::borrow::Cow::Owned(other.to_rgb8().into_raw()),
    };
    let (w, h) = (img.width(), img.height());
    if w > 65500 || h > 65500 {
        return Err(String::from(t("尺寸超出 JPEG 上限（65500 px）")));
    }
    let q = quality.clamp(1, 100);
    jpeg_builder(q, use_444)
        .encode_rgb(rgb.as_ref(), w, h)
        .map_err(|e| tf("JPEG 编码失败：{}", &[&e]))
}

/// mozjpeg 的 progressive 平衡档：trellis 量化 + 两遍优化霍夫曼 + 过冲去振铃，
/// 开销是固定 9 段扫描（不做更慢的 optimize_scans）。
fn jpeg_builder(q: u8, use_444: bool) -> mozjpeg_rs::Encoder {
    mozjpeg_rs::Encoder::progressive_balanced()
        .quality(q)
        .subsampling(if use_444 {
            mozjpeg_rs::Subsampling::S444
        } else {
            mozjpeg_rs::Subsampling::S420
        })
}

/// libwebp 的写出回调（把 `WebPMemoryWrite` 包成 `extern "C" fn` 指针给 `WebPPicture.writer`）
extern "C" fn webp_memory_writer(
    data: *const u8,
    size: usize,
    picture: *const libwebp_sys::WebPPicture,
) -> std::ffi::c_int {
    unsafe { libwebp_sys::WebPMemoryWrite(data, size, picture) }
}

/// WebP 有损编码：走 `WebPConfig` + `WebPPicture` 而不是一步到位的 `WebPEncodeRGBA`，
/// 以便细调 libwebp 参数（libcaesium 只用了 quality，这里补上它没做的部分）：
/// - `method=5`：默认 4；5 在基准样本上体积更小、耗时只多一点
/// - `use_sharp_yuv=1`：RGB→YUV 用锐利下采样，彩色边缘 / 文字边缘更干净
/// - `alpha_quality=100`：透明图的 alpha 平面保持无损
/// - `quality` 仍是 1..=100 的主参数，保证目标体积搜索沿质量轴单调
fn encode_webp(img: &DynamicImage, quality: u8) -> Result<Vec<u8>, String> {
    let rgba = img.to_rgba8();
    let (w, h) = (rgba.width() as i32, rgba.height() as i32);
    if w <= 0 || h <= 0 || w > 16383 || h > 16383 {
        return Err(String::from(t("WebP 编码失败")));
    }
    let stride = w * 4;

    unsafe {
        let mut cfg: libwebp_sys::WebPConfig = std::mem::zeroed();
        if libwebp_sys::WebPConfigInit(&mut cfg) == 0 {
            return Err(String::from(t("WebP 编码失败")));
        }
        cfg.quality = quality.clamp(1, 100) as f32;
        cfg.method = 5;
        cfg.use_sharp_yuv = 1;
        cfg.alpha_quality = 100;
        if libwebp_sys::WebPValidateConfig(&cfg) == 0 {
            return Err(String::from(t("WebP 编码失败")));
        }

        let mut pic: libwebp_sys::WebPPicture = std::mem::zeroed();
        if libwebp_sys::WebPPictureInit(&mut pic) == 0 {
            return Err(String::from(t("WebP 编码失败")));
        }
        pic.width = w;
        pic.height = h;
        pic.use_argb = 1;
        if libwebp_sys::WebPPictureImportRGBA(&mut pic, rgba.as_raw().as_ptr(), stride) == 0 {
            libwebp_sys::WebPPictureFree(&mut pic);
            return Err(String::from(t("WebP 编码失败")));
        }

        let mut writer: libwebp_sys::WebPMemoryWriter = std::mem::zeroed();
        libwebp_sys::WebPMemoryWriterInit(&mut writer);
        pic.writer = Some(webp_memory_writer);
        pic.custom_ptr = &mut writer as *mut _ as *mut std::ffi::c_void;

        let ok = libwebp_sys::WebPEncode(&cfg, &mut pic);
        let bytes = if ok != 0 && !writer.mem.is_null() && writer.size > 0 {
            std::slice::from_raw_parts(writer.mem, writer.size).to_vec()
        } else {
            Vec::new()
        };
        libwebp_sys::WebPMemoryWriterClear(&mut writer);
        libwebp_sys::WebPPictureFree(&mut pic);
        if bytes.is_empty() {
            return Err(String::from(t("WebP 编码失败")));
        }
        Ok(bytes)
    }
}

// ---------------------------------------------------------------- 目标体积

fn quality_profile(s: &Settings, fmt: Format) -> u8 {
    match s.mode {
        CompressMode::KeepDetail => match fmt {
            Format::Jpeg => 90,
            Format::Webp => 92,
            Format::Png => 100,
            Format::Avif => 82,
        },
        CompressMode::Smaller => s.quality.clamp(1, 100),
        // 目标体积模式会被二分搜索覆盖
        CompressMode::TargetSize => 82,
    }
}

/// 一次编码的产物。
///
/// `param` 是请求的参数（JPEG/WebP 的质量、PNG 的色数），`colors` 是实际用上的
/// 调色板色数——截图往往只有几十种颜色，请求 192 色最后只用 40 色，界面该显示后者。
/// 无损档与非 PNG 的 `colors` 为 `None`。
struct Probe {
    bytes: Vec<u8>,
    param: u16,
    colors: Option<u16>,
    dims: (u32, u32),
}

/// 搜索的产物：装得下预算的最好一版，外加已知最小的一版（留给缩尺寸时当起点）
struct Fit {
    hit: Option<Probe>,
    smallest: Option<Probe>,
}

/// 在「装得下」和「装不下」两个探点之间按对数插值，猜下一个参数。
///
/// 体积随质量大约按指数涨（色数则接近线性），在 `ln(体积)` 上插值两种情形都够准；
/// 只用夹逼区间里的这两点，是因为它们离目标最近、局部斜率最有代表性。
fn interpolate_param(good: (u16, u64), bad: (u16, u64), target: u64) -> u16 {
    let (gq, gs) = good;
    let (bq, bs) = bad;
    let (lng, lnb, lnt) = (
        (gs as f64).ln(),
        (bs as f64).ln(),
        (target as f64).ln(),
    );
    let t = if (lnb - lng).abs() < 1e-9 {
        0.5
    } else {
        (lnt - lng) / (lnb - lng)
    };
    let q = gq as f64 + t.clamp(0.0, 1.0) * (bq as f64 - gq as f64);
    if !q.is_finite() {
        return gq;
    }
    q.round().clamp(gq as f64, bq as f64) as u16
}

/// 在单调递增的体积曲线上，找「装得下」的最大参数。
///
/// 一次 trellis 编码在 4K 图上要一秒以上、一次调色板量化要三秒，所以探点必须少：
/// 起手 `start`，之后每次都在「装得下 / 装不下」之间插值，一般 3~4 次就夹到相邻整数。
fn search_best<F>(
    range: (u16, u16),
    start: u16,
    max_probes: usize,
    target: u64,
    mut enc: F,
) -> Result<Fit, String>
where
    F: FnMut(u16) -> Result<Probe, String>,
{
    let (lo, hi) = range;
    let mut hit: Option<Probe> = None;
    let mut smallest: Option<Probe> = None;
    let mut tried: Vec<u16> = Vec::new();
    // 已知装得下的最高参数与其体积；已知装不下的最低参数与其体积
    let mut good: Option<(u16, u64)> = None;
    let mut bad: Option<(u16, u64)> = None;

    let mut n = start.clamp(lo, hi);
    for _ in 0..max_probes {
        if cancelled() {
            return Err(String::from(CANCELLED));
        }
        let probe = enc(n)?;
        let size = probe.bytes.len() as u64;
        if size <= target {
            if hit.as_ref().is_none_or(|p| n > p.param) {
                hit = Some(probe);
            }
            if good.is_none_or(|(g, _)| n > g) {
                good = Some((n, size));
            }
        } else {
            if bad.is_none_or(|(b, _)| n < b) {
                bad = Some((n, size));
            }
            if smallest.as_ref().is_none_or(|p| n < p.param) {
                smallest = Some(probe);
            }
        }
        tried.push(n);

        // 夹到相邻整数就没有更细的空档了
        let (l, h) = match (good, bad) {
            (Some((g, _)), Some((b, _))) if g + 2 <= b => (g + 1, b - 1),
            (Some((g, _)), None) => (g + 1, hi),
            (None, Some((b, _))) => (lo, b.saturating_sub(1)),
            _ => break,
        };
        if l > h {
            break;
        }
        let mut next = match (good, bad) {
            (Some(g), Some(b)) => {
                let interp = interpolate_param(g, b, target);
                // 目标体积几乎贴着「装不下」那一版的体积时（例如只超 300 字节），
                // 对数插值会一直落在上边界 b-1 上：体积曲线在高端很平，探点被逐个
                // b-1、b-2… 耗光，最后只能交出一个压在低质量上的旧命中（基准里
                // 210KB→200KB 曾被压成 26KB/q42）。这时按区间宽度往回跨一步（至少 2），
                // 让夹逼在几次内收敛到贴边质量。
                if interp >= b.0.saturating_sub(1) && b.0.saturating_sub(g.0) > 2 {
                    let step = ((b.0 - g.0) / 4).max(2);
                    b.0.saturating_sub(step)
                } else {
                    interp
                }
            }
            // 低侧都装得下、高侧还没试过：直接试顶，装得下就收工
            (Some(_), None) => hi,
            _ => (l + h) / 2,
        }
        .clamp(l, h);
        if tried.contains(&next) {
            next = (l + h) / 2;
            if tried.contains(&next) {
                break;
            }
        }
        n = next;
    }

    // 一直没命中说明连最低参数都超标；补一次，好让缩尺寸 / 体积回退拿到真实的起点
    if hit.is_none() && !tried.contains(&lo) {
        if cancelled() {
            return Err(String::from(CANCELLED));
        }
        let probe = enc(lo)?;
        if probe.bytes.len() as u64 <= target {
            hit = Some(probe);
        } else if smallest.as_ref().is_none_or(|p| p.param > lo) {
            // 补的这一版比之前留下的「最小」还小（参数最低），换它当兜底
            smallest = Some(probe);
        }
    }

    Ok(Fit { hit, smallest })
}

/// 按「体积与像素数成正比」推下一步的长宽；缩不动了返回 `None`。
fn next_dims(w: u32, h: u32, target: u64, size: usize) -> Option<(u32, u32)> {
    let ratio = (target as f64 / size.max(1) as f64).sqrt() * 0.97;
    if !(0.05..0.995).contains(&ratio) {
        return None;
    }
    let nw = ((w as f64 * ratio).round() as u32).max(16);
    let nh = ((h as f64 * ratio).round() as u32).max(16);
    ((nw, nh) != (w, h)).then_some((nw, nh))
}

/// 无损档的体积超出预算不到这个倍数时，宁可缩一点点边长也要保住无损。
///
/// 1.4 倍对应「长宽各缩 15%、面积 −28%」——肉眼几乎看不出；
/// 再往上缩就明显了，那时量化反而是更划算的手段。
const LOSSLESS_SHRINK_MARGIN: f64 = 1.4;

/// 在预算内挑最高质量，装不下才缩长宽，最多四轮。
fn fit_target(img: DynamicImage, fmt: Format, target: u64) -> Result<Encoded, String> {    if fmt == Format::Png {
        fit_target_png(img, target)
    } else {
        fit_target_lossy(img, fmt, target)
    }
}

/// JPEG / WebP：在质量轴上找「装得下」的最高质量。
fn fit_target_lossy(img: DynamicImage, fmt: Format, target: u64) -> Result<Encoded, String> {
    let mut cur = img;
    let mut note: Option<String> = None;
    let mut last: Option<Probe> = None;

    for _ in 0..4 {
        if cancelled() {
            return Err(String::from(CANCELLED));
        }
        let (w, h) = cur.dimensions();

        // 色度采样按「每像素预算」一次性定死：目标体积模式里质量会跨过 88，
        // 如果让 4:4:4 跟着质量跳，体积在 87→88 之间会突然涨一倍多，
        // 搜索撞上这个断点就只能在断点下面停住，白扔一半预算。
        let bpp = target as f64 * 8.0 / (w as f64 * h as f64).max(1.0);
        let use_444 = bpp >= 0.9;
        // WebP 细调（method=5 + sharp_yuv）后体积曲线更陡一点，给 6 个探点更稳；
        // AVIF 单次编码以秒计，减到 4 个探点
        let probes = 6;
        let fit = search_best((1, 100), 85, probes, target, |q| {
            let bytes = encode_chroma(&cur, fmt, q as u8, use_444)?;
            Ok(Probe {
                bytes,
                param: q,
                colors: None,
                dims: (w, h),
            })
        })?;
        if let Some(p) = fit.hit {
            return Ok(Encoded {
                bytes: p.bytes,
                quality: p.param as u8,
                colors: None,
                dims: (w, h),
                note,
            });
        }

        // 最低质量也超标，只能缩尺寸
        let p = match fit.smallest {
            Some(p) => p,
            None => Probe {
                bytes: encode(&cur, fmt, 1)?,
                param: 1,
                colors: None,
                dims: (w, h),
            },
        };
        let next = next_dims(w, h, target, p.bytes.len());
        last = Some(p);
        note = Some(String::from(t("已缩小长宽以贴近目标体积")));
        match next {
            Some((nw, nh)) => cur = cur.resize_exact(nw, nh, FilterType::Lanczos3),
            None => break,
        }
    }

    finish_target(last, &cur, fmt, note)
}

/// PNG：先试无损，装不下再在调色板色数上找上限。
///
/// 老实现「无损装不下就直接缩尺寸」，把截图缩成糊图；量化到几十色往往就够小。
/// 但如果只差一点点，缩一点点边长保住无损比量化更划算。
fn fit_target_png(img: DynamicImage, target: u64) -> Result<Encoded, String> {
    let mut cur = img;
    let mut note: Option<String> = None;
    let mut last: Option<Probe> = None;

    for _ in 0..4 {
        if cancelled() {
            return Err(String::from(CANCELLED));
        }
        let (w, h) = cur.dimensions();

        // 无损装得下就用无损：画质一个字节都不丢，也省掉量化那几秒
        let lossless = png::encode_lossless(&cur)?;
        if lossless.len() as u64 <= target {
            return Ok(Encoded {
                bytes: lossless,
                quality: 100,
                colors: None,
                dims: (w, h),
                note,
            });
        }

        if lossless.len() as f64 > target as f64 * LOSSLESS_SHRINK_MARGIN {
            // 差得远：在色数上找上限。下限只到 16 色：再往下抖动噪声会把体积顶回来
            // （3840×2400 的照片，16 色和 192 色都是 1 MB 上下，只有 2 色才突然塌到
            // 60 KB，但那是彻底糊掉）。真压不进预算时该缩尺寸，不该塌色。
            let fit = search_best((16, 256), 128, 4, target, |n| {
                let e = png::encode_palette(&cur, n)?;
                Ok(Probe {
                    bytes: e.bytes,
                    param: n,
                    colors: e.colors,
                    dims: (w, h),
                })
            })?;
            if let Some(p) = fit.hit {
                let colors = p.colors;
                return Ok(Encoded {
                    bytes: p.bytes,
                    quality: 100,
                    colors,
                    dims: (w, h),
                    note,
                });
            }
            // 连 16 色都超标，只能缩尺寸
            last = Some(fit.smallest.unwrap_or(Probe {
                bytes: lossless,
                param: 256,
                colors: None,
                dims: (w, h),
            }));
            note = Some(String::from(t("已缩小长宽以贴近目标体积")));
        } else {
            // 只超出一点点：缩 10% 出头的边长肉眼几乎看不出，画质保住无损
            note = Some(String::from(t("已略微缩小长宽，画质仍为无损")));
            last = Some(Probe {
                bytes: lossless,
                param: 100,
                colors: None,
                dims: (w, h),
            });
        }

        let next = last
            .as_ref()
            .and_then(|p| next_dims(w, h, target, p.bytes.len()));
        match next {
            Some((nw, nh)) => cur = cur.resize_exact(nw, nh, FilterType::Lanczos3),
            None => break,
        }
    }

    finish_target(last, &cur, Format::Png, note)
}

/// 目标体积搜索走完还没命中：交出手上最小的那一版，实在没有就按默认档编一次。
fn finish_target(
    last: Option<Probe>,
    cur: &DynamicImage,
    fmt: Format,
    note: Option<String>,
) -> Result<Encoded, String> {
    match last {
        Some(p) => Ok(Encoded {
            bytes: p.bytes,
            quality: p.param.min(100) as u8,
            colors: p.colors,
            dims: p.dims,
            note,
        }),
        None => {
            let q = quality_profile(&Settings::default(), fmt);
            let (bytes, colors) = encode_full(cur, fmt, q)?;
            Ok(Encoded {
                bytes,
                quality: q,
                colors,
                dims: cur.dimensions(),
                note,
            })
        }
    }
}

// ---------------------------------------------------------------- 输出路径


/// 把文件名模板展开成主文件名（不含扩展名）。
///
/// 支持的占位符：`{name}` 原名、`{suffix}` 后缀、`{index}` 序号、
/// `{date}` 拍摄/修改日期、`{width}` `{height}` 输出尺寸、`{foldername}` 目录名。
fn expand_template(
    tpl: &str,
    src: &Path,
    s: &Settings,
    seq: usize,
    dims: (u32, u32),
) -> String {
    let stem = src
        .file_stem()
        .map(|x| x.to_string_lossy().to_string())
        .unwrap_or_else(|| String::from("image"));
    let n = seq.max(1);

    // 日期：优先取源文件修改时间，拿不到就用当前时间
    let stamp = std::fs::metadata(src)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or_else(|| {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0)
        });
    let date = ymd(stamp);

    let mut out = tpl.to_string();
    out = out.replace("{name}", &stem);
    out = out.replace("{suffix}", &clean_suffix(&s.suffix));
    out = out.replace(
        "{index}",
        &format!("{n:0width$}", width = s.index_width.max(2)),
    );
    out = out.replace("{date}", &date);
    out = out.replace("{width}", &dims.0.to_string());
    out = out.replace("{height}", &dims.1.to_string());
    out = out.replace("{foldername}", &folder_name(src));
    // 模板可能带子目录/非法字符：压平成安全文件名
    let cleaned: String = out
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            c => c,
        })
        .collect();
    let cleaned = cleaned.trim().trim_matches('.').trim().to_string();
    if cleaned.is_empty() {
        stem
    } else {
        cleaned
    }
}

/// 秒级时间戳 → YYYYMMDD（不引 chrono，自己算公历）
fn ymd(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    // Howard Hinnant 的 civil_from_days
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{:04}{:02}{:02}", y, m, d)
}

fn output_path(
    src: &Path,
    s: &Settings,
    fmt: Format,
    seq: usize,
    dims: (u32, u32),
) -> Result<(PathBuf, bool), String> {
    let raw_dir = s.out_dir.trim();
    let dir = if raw_dir.is_empty() || raw_dir == OUT_SAME_DIR {
        src.parent()
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| PathBuf::from("."))
    } else {
        PathBuf::from(raw_dir)
    };
    if !dir.exists() {
        fs::create_dir_all(&dir).map_err(|e| tf("创建输出目录失败：{}", &[&e]))?;
    }

    let ext = fmt.ext();

    // 文件名模板：{name}{suffix} 之类，展开后走重名策略
    let stem = expand_template(&s.name_template, src, s, seq, dims);

    match s.conflict {
        Conflict::Suffix => {
            let mut cand = dir.join(format!("{stem}.{ext}"));
            let mut n = 2;
            while cand.exists() {
                cand = dir.join(format!("{stem}-{n}.{ext}"));
                n += 1;
                if n > 999 {
                    break;
                }
            }
            Ok((cand, false))
        }
        Conflict::Overwrite => Ok((dir.join(format!("{stem}.{ext}")), false)),
        Conflict::Skip => {
            let p = dir.join(format!("{stem}.{ext}"));
            let skip = p.exists();
            Ok((p, skip))
        }
    }
}

/// 输出用的「文件夹名」：取源文件所在目录名，清洗掉文件名非法字符
fn folder_name(src: &Path) -> String {
    let raw = src
        .parent()
        .and_then(|p| p.file_name())
        .map(|x| x.to_string_lossy().to_string())
        .filter(|x| !x.is_empty())
        .unwrap_or_else(|| String::from("image"));
    let cleaned: String = raw
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    // Windows 上以点开头/结尾的目录名也麻烦，一并修掉
    let cleaned = cleaned.trim_matches('.').trim().to_string();
    if cleaned.is_empty() {
        String::from("image")
    } else {
        cleaned
    }
}

fn src_size(path: &Path) -> u64 {
    fs::metadata(path).map(|m| m.len()).unwrap_or(0)
}

/// 先写临时文件再改名，避免中途失败留下半个文件（覆盖原图时尤其重要）。
///
/// 这里踩过两个坑，都补上了：
///
/// 1. **临时文件名不能只用 stem**。同一个目录里 4 个 worker 并发写
///    `photo.jpg` / `photo.png` 时，两者都落到 `photo.pictmp`——一个刚写完，
///    另一个已经把它改名走了，或者两个同时抢同一个文件（Windows 直接报
///    「拒绝访问」/「正在使用」）。
/// 2. **目标文件带只读属性时 rename 会失败**（MoveFileEx 返回 ERROR_ACCESS_DENIED，
///    也就是 os error 5）。从相机/SD 卡/压缩包解出来的照片经常带只读属性，
///    「覆盖原图」或重压到同名文件时就会踩到。
fn write_atomic(path: &Path, data: &[u8]) -> Result<(), String> {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let name = path
        .file_name()
        .map(|x| x.to_string_lossy().to_string())
        .unwrap_or_else(|| String::from("output"));
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = dir.join(format!(".{name}.{}.{seq}.pictmp", std::process::id()));

    if let Err(e) = fs::write(&tmp, data) {
        let _ = fs::remove_file(&tmp);
        return Err(write_error(dir, path, &e));
    }

    // 只读属性会挡住改名，先摘掉（覆盖原图时尤其常见）
    if let Ok(meta) = fs::metadata(path) {
        if meta.permissions().readonly() {
            let mut perm = meta.permissions();
            perm.set_readonly(false);
            let _ = fs::set_permissions(path, perm);
        }
    }

    // 改名偶尔会被杀毒/索引服务短暂占用，重试几次再退回「复制覆盖」
    let mut last = None;
    for attempt in 0..5u64 {
        match fs::rename(&tmp, path) {
            Ok(()) => return Ok(()),
            Err(e) => {
                last = Some(e);
                std::thread::sleep(std::time::Duration::from_millis(40 * (attempt + 1)));
            }
        }
    }

    // 跨卷或一直被占用：复制过去再删临时文件。这时不是原子的，
    // 但总比「压缩成功却没写出来」强
    match fs::copy(&tmp, path) {
        Ok(_) => {
            let _ = fs::remove_file(&tmp);
            Ok(())
        }
        Err(e) => {
            let _ = fs::remove_file(&tmp);
            let _ = last;
            Err(replace_error(dir, path, &e))
        }
    }
}

/// 目录能不能写：真拿一个探针文件试，别猜
fn dir_writable(dir: &Path) -> bool {
    let probe = dir.join(format!(".sprypic-probe-{}", std::process::id()));
    match fs::write(&probe, b"") {
        Ok(()) => {
            let _ = fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

/// 把「os error 5」翻译成用户能动手排查的一句话
fn write_error(dir: &Path, path: &Path, e: &std::io::Error) -> String {
    let mut msg = tf("写入失败：{} · 目标 {}", &[&e, &path.display()]);
    if e.kind() == std::io::ErrorKind::PermissionDenied {
        msg.push_str(&tf(" · 输出目录 {}", &[&dir.display()]));
        if !dir_writable(dir) {
            msg.push_str(t(
                "（试写探针失败：目录只读、被「受控文件夹访问」拦截，或需要管理员权限；右侧「保存位置」可以换一个目录）",
            ));
        } else {
            msg.push_str(t("（目录本身可写：可能是同名文件正被别的程序占用，或带只读属性）"));
        }
    }
    msg
}

fn replace_error(dir: &Path, path: &Path, e: &std::io::Error) -> String {
    let mut msg = tf("替换文件失败：{} · 目标 {}", &[&e, &path.display()]);
    if e.kind() == std::io::ErrorKind::PermissionDenied {
        msg.push_str(&tf(" · 输出目录 {}", &[&dir.display()]));
        if !dir_writable(dir) {
            msg.push_str(t("（目录不可写：检查只读属性 / 受控文件夹访问 / 权限）"));
        } else {
            msg.push_str(t("（目标文件可能正被占用或带只读属性）"));
        }
    }
    msg
}

// ---------------------------------------------------------------- 带水印的体积兜底

/// 带水印 + 压缩：为不超过原图回退质量时，最多降到这一档
const WM_COMPRESS_FLOOR_Q: u8 = 70;
/// 只加水印：原图本身可能压得很紧，回退下限放宽到 50（仅测试里的 encode_wm_budget 用例还在用）
#[cfg_attr(not(test), allow(dead_code))]
const WM_ONLY_FLOOR_Q: u8 = 50;
/// 缩放过尺寸后重编反而变大：自动降质量的下限
const RESIZE_FLOOR_Q: u8 = 60;
/// 转换输出格式（如 JPEG→WebP）后反而比原图大：自动降质量的下限
const CONVERT_FLOOR_Q: u8 = 60;

/// 带水印的图必须重编码（水印得写进像素），没法像无水印那样直接沿用原文件字节。
/// 所以「不比原图大」只能靠质量回退来守：
///
/// - 先按 `start_q` 编一版；不超过 `budget` 就直接用，正常情况只编这一次；
/// - 超了就在 `[floor_q, start_q)` 里找装得下的最高质量（体积随质量单调，走 `search_best`）；
/// - 连 `floor_q` 都装不下时交出最小的那版，并在 `note` 里如实说明。
///
/// 返回的 `Encoded.quality` 是真正用上的质量，降过质量会写进 `note`。
/// PNG 不走质量回退：低于 100 就从无损变成调色板量化，与档位语义不符，原样返回并说明。
fn encode_wm_budget(
    img: &DynamicImage,
    fmt: Format,
    start_q: u8,
    floor_q: u8,
    budget: u64,
) -> Result<Encoded, String> {
    encode_under_budget(img, fmt, start_q, floor_q, budget, BudgetKind::Watermark)
}

/// 转换输出格式（如 JPEG→WebP）时守住「不比原图大」：指定质量编出来超了原图，
/// 就沿质量轴回退找装得下的最高质量（下限 `CONVERT_FLOOR_Q`）；只是换了 note 文案。
fn encode_convert_budget(
    img: &DynamicImage,
    fmt: Format,
    start_q: u8,
    floor_q: u8,
    budget: u64,
) -> Result<Encoded, String> {
    encode_under_budget(img, fmt, start_q, floor_q, budget, BudgetKind::Convert)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BudgetKind {
    Watermark,
    Convert,
}

fn encode_under_budget(
    img: &DynamicImage,
    fmt: Format,
    start_q: u8,
    floor_q: u8,
    budget: u64,
    kind: BudgetKind,
) -> Result<Encoded, String> {
    let start_q = start_q.clamp(1, 100);
    let floor_q = floor_q.min(start_q);
    let enc_at = |q: u16| -> Result<Probe, String> {
        if cancelled() {
            return Err(String::from(CANCELLED));
        }
        let q = q.clamp(1, 100) as u8;
        let (bytes, colors) = encode_full(img, fmt, q)?;
        Ok(Probe {
            bytes,
            param: q as u16,
            colors,
            dims: img.dimensions(),
        })
    };

    let first = enc_at(start_q as u16)?;
    if first.bytes.len() as u64 <= budget {
        return Ok(Encoded {
            bytes: first.bytes,
            quality: start_q,
            colors: first.colors,
            dims: first.dims,
            note: None,
        });
    }
    let note_early = || match kind {
        BudgetKind::Watermark => String::from(t("带水印后体积略大于原图")),
        BudgetKind::Convert => String::from(t("转换格式后体积略大于原图")),
    };
    if fmt == Format::Png || start_q <= floor_q {
        return Ok(Encoded {
            bytes: first.bytes,
            quality: start_q,
            colors: first.colors,
            dims: first.dims,
            note: Some(note_early()),
        });
    }

    // JPEG 88 及以上是 4:4:4 色度档，体积会跳一截：刚才在那一档已经装不下了，
    // 88 / 89 同样装不下，搜索区间直接从 87 往下，省掉一次白编码。
    let mut hi = (start_q - 1) as u16;
    if fmt == Format::Jpeg && start_q >= 88 {
        hi = hi.min(87);
    }
    let lo = floor_q as u16;
    if lo > hi {
        return Ok(Encoded {
            bytes: first.bytes,
            quality: start_q,
            colors: first.colors,
            dims: first.dims,
            note: Some(note_early()),
        });
    }

    let fit = search_best((lo, hi), (lo + hi) / 2, 4, budget, enc_at)?;
    let (chosen, fits) = match (fit.hit, fit.smallest) {
        (Some(p), _) => (p, true),
        (None, Some(p)) => (p, false),
        (None, None) => {
            return Ok(Encoded {
                bytes: first.bytes,
                quality: start_q,
                colors: first.colors,
                dims: first.dims,
                note: Some(note_early()),
            })
        }
    };
    let quality = chosen.param as u8;
    let note = if fits {
        match kind {
            BudgetKind::Watermark => {
                tf("带水印后为不比原图大，质量从 {} 自动降到 {}", &[&start_q, &quality])
            }
            BudgetKind::Convert => {
                tf("转换格式后为不比原图大，质量从 {} 自动降到 {}", &[&start_q, &quality])
            }
        }
    } else {
        match kind {
            BudgetKind::Watermark => {
                tf("带水印后体积仍略大于原图（质量已降到 {}）", &[&quality])
            }
            BudgetKind::Convert => tf("转换后体积仍略大于原图（质量已降到 {}）", &[&quality]),
        }
    };
    Ok(Encoded {
        bytes: chosen.bytes,
        quality,
        colors: chosen.colors,
        dims: chosen.dims,
        note: Some(note),
    })
}

/// 缩放后同格式重编、体积反而超过原图时的兜底：
/// 沿质量轴回退到装得下（≤ `budget`）的最高质量；PNG 不动（无损变调色板会改语义）。
/// 连下限都装不下时交出下限那版，并在 note 里如实说明。
fn shrink_to_budget(
    img: &DynamicImage,
    fmt: Format,
    start_q: u8,
    floor_q: u8,
    budget: u64,
) -> Result<Encoded, String> {
    let start_q = start_q.clamp(1, 100);
    let floor_q = floor_q.min(start_q);
    let enc_at = |q: u16| -> Result<Probe, String> {
        if cancelled() {
            return Err(String::from(CANCELLED));
        }
        let q = q.clamp(1, 100) as u8;
        let (bytes, colors) = encode_full(img, fmt, q)?;
        Ok(Probe {
            bytes,
            param: q as u16,
            colors,
            dims: img.dimensions(),
        })
    };

    let first = enc_at(start_q as u16)?;
    if first.bytes.len() as u64 <= budget {
        return Ok(Encoded {
            bytes: first.bytes,
            quality: start_q,
            colors: first.colors,
            dims: first.dims,
            note: None,
        });
    }
    if fmt == Format::Png || start_q <= floor_q {
        return Ok(Encoded {
            bytes: first.bytes,
            quality: start_q,
            colors: first.colors,
            dims: first.dims,
            note: Some(String::from(t("缩放后体积仍略大于原图"))),
        });
    }

    // 同 encode_wm_budget：JPEG 88 及以上是 4:4:4 色度档，刚在那一档装不下，直接从 87 往下找
    let mut hi = (start_q - 1) as u16;
    if fmt == Format::Jpeg && start_q >= 88 {
        hi = hi.min(87);
    }
    let lo = floor_q as u16;
    if lo > hi {
        return Ok(Encoded {
            bytes: first.bytes,
            quality: start_q,
            colors: first.colors,
            dims: first.dims,
            note: Some(String::from(t("缩放后体积仍略大于原图"))),
        });
    }

    let fit = search_best((lo, hi), (lo + hi) / 2, 4, budget, enc_at)?;
    let (chosen, fits) = match (fit.hit, fit.smallest) {
        (Some(p), _) => (p, true),
        (None, Some(p)) => (p, false),
        (None, None) => {
            return Ok(Encoded {
                bytes: first.bytes,
                quality: start_q,
                colors: first.colors,
                dims: first.dims,
                note: Some(String::from(t("缩放后体积仍略大于原图"))),
            })
        }
    };
    let quality = chosen.param as u8;
    let note = if fits {
        tf(
            "缩放后为避免比原图更大，质量从 {} 自动降到 {}",
            &[&start_q, &quality],
        )
    } else {
        tf("缩放后体积仍略大于原图（质量已降到 {}）", &[&quality])
    };
    Ok(Encoded {
        bytes: chosen.bytes,
        quality,
        colors: chosen.colors,
        dims: chosen.dims,
        note: Some(note),
    })
}

// ---------------------------------------------------------------- 单张入口

#[cfg_attr(not(test), allow(dead_code))]
pub fn run(src: &Path, s: &Settings) -> Result<Outcome, String> {
    run_at(src, s, 0)
}

/// 带批次序号：`naming = 文件夹名+序号` 时用它编号，其余情况忽略
pub fn run_at(src: &Path, s: &Settings, seq: usize) -> Result<Outcome, String> {
    let t0 = Instant::now();
    if cancelled() {
        return Err(String::from(CANCELLED));
    }
    // PNG 压缩强度走线程局部守卫（像 AVIF EXIF 一样），所有 PNG 编码路径自动生效
    let _png_effort_guard = crate::png::set_effort(s.png_effort);

    // 真实格式按魔数识别一次：假 .png（实为 JPEG）等错扩展名不能被当成 PNG 去压
    let src_fmt = source_format(src);
    // 只加水印：格式跟原图走，压缩参数全部忽略
    let wm_only = s.wm_only;
    let want_fmt = if wm_only { crate::model::OutFormat::Keep } else { s.format };
    let (fmt, mut note) = resolve_format(src, want_fmt)?;
    // 先拿源图尺寸算目标尺寸：{width}/{height} 占位符要用
    let src_dims = image::image_dimensions(src).unwrap_or((0, 0));
    let out_dims = crate::model::target_dims(s, src_dims.0, src_dims.1)
        .map(|d| (d.w, d.h))
        .unwrap_or(src_dims);
    let (path, skip) = output_path(src, s, fmt, seq, out_dims)?;
    if skip {
        return Ok(Outcome {
            out_path: path,
            out_size: 0,
            out_dims: (0, 0),
            quality: 0,
            colors: None,
            ms: t0.elapsed().as_millis(),
            note: Some(String::from(t("同名文件已存在，已跳过"))),
            skipped: true,
            kept: false,
        });
    }

    // ---- JPEG 系数级无损重压（不降画质，只重编霍夫曼表 / 扫描）----
    // 适用：开关打开、源与输出都是真 JPEG（魔数）、未缩放、未加水印、非目标体积模式。
    // 不做整图解码/重编码，比常规有损路径快，且像素逐字节不变。
    if s.jpeg_lossless && !wm_only && fmt == Format::Jpeg && src_fmt == Some(Format::Jpeg) {
        let disp_dims = crate::thumbs::orient_dims(src, src_dims.0, src_dims.1);
        let would_resize = !s.wm_on
            && target_dims(s, disp_dims.0, disp_dims.1)
                .is_some_and(|d| d.changed_from(disp_dims.0, disp_dims.1));
        if !s.wm_on
            && !would_resize
            && !matches!(s.mode, CompressMode::TargetSize)
        {
            let original =
                fs::read(src).map_err(|e| tf("读取原文件失败：{}", &[&e]))?;
            if cancelled() {
                return Err(String::from(CANCELLED));
            }
            let optimized = crate::jpegopt::optimize(&original, s.keep_exif);
            let improved = optimized
                .as_ref()
                .ok()
                .filter(|b| b.len() < original.len())
                .cloned();
            if cancelled() {
                return Err(String::from(CANCELLED));
            }
            return match improved {
                Some(bytes) => {
                    let saved = original.len().saturating_sub(bytes.len());
                    let pct = saved as f64 * 100.0 / original.len().max(1) as f64;
                    let pct_s = format!("{pct:.1}");
                    let msg = tf(
                        "JPEG 无损重压：不改画质，体积再小 {} 字节（{}%）",
                        &[&saved, &pct_s],
                    );
                    write_atomic(&path, &bytes)?;
                    Ok(Outcome {
                        out_path: path,
                        out_size: bytes.len() as u64,
                        out_dims: disp_dims,
                        quality: 100,
                        colors: None,
                        ms: t0.elapsed().as_millis(),
                        note: Some(msg),
                        skipped: false,
                        kept: false,
                    })
                }
                None => {
                    // 已是最优 / 格式不支持无损重压：原样保留，绝不偷偷转成有损
                    if path != src {
                        write_atomic(&path, &original)?;
                    }
                    Ok(Outcome {
                        out_path: path,
                        out_size: original.len() as u64,
                        out_dims: disp_dims,
                        quality: 100,
                        colors: None,
                        ms: t0.elapsed().as_millis(),
                        note: Some(String::from(t("JPEG 已是最优结果，无损重压未改动文件"))),
                        skipped: false,
                        kept: true,
                    })
                }
            };
        }
    }

    let img = decode(src)?;
    if cancelled() {
        return Err(String::from(CANCELLED));
    }
    // EXIF 在解码之后立刻抽：像素这时已经按方向摆正过了，搬的时候要把方向标记归零
    let mut exif = if s.keep_exif { Exif::load(src) } else { None };
    // ICC 始终透传（不受 keep_exif 影响）：它决定颜色怎么解释，剥掉会让广色域照片发灰
    let icc = crate::icc::Icc::load(src);
    let (sw, sh) = img.dimensions();
    // PNG 是无损的：锐化只会给平涂图形和截图加噪点、把体积推上去，收益极小
    let want_sharpen = s.sharpen && fmt != Format::Png;
    let (img, resized, kept_original) = if wm_only {
        (img, false, false)
    } else {
        match target_dims(s, sw, sh) {
        Some(d) if d.changed_from(sw, sh) => {
            (resize_quality(img, d.w, d.h, want_sharpen), true, false)
        }
        Some(d) => (img, false, d.kept_original),
        None => (img, false, false),
        }
    };

    if cancelled() {
        return Err(String::from(CANCELLED));
    }
    // 水印：画在缩放之后、编码之前（EXIF 方向已经摆正）
    let img = if s.wm_on || s.wm_only {
        crate::watermark::apply(img, s, &src.file_stem().map(|x| x.to_string_lossy().to_string()).unwrap_or_default())
    } else {
        img
    };

    // 带水印的图必须重新编码（水印要写进像素），没法像无水印那样直接沿用原文件，
    // 「不比原图大」只能靠质量回退来守。预算扣掉 EXIF 预留，口径和「目标体积」一致。
    let orig_bytes = src_size(src);
    let exif_reserve = exif.as_ref().map(|e| e.overhead()).unwrap_or(0)
        + icc.as_ref().map(|i| i.overhead()).unwrap_or(0);
    let wm_budget = orig_bytes.saturating_sub(exif_reserve).max(1024);

    // AVIF 的 EXIF 只能编码时写入（ravif）：用线程局部守卫，函数任何出口都会恢复
    let avif_exif: Option<&[u8]> = if fmt == Format::Avif && s.keep_exif {
        exif.as_ref().map(|e| e.raw())
    } else {
        None
    };
    let _avif_exif_guard = crate::avif::set_exif(avif_exif);
    let _avif_icc_guard = crate::avif::set_icc(icc.as_ref().map(|i| i.data()));
    let enc = if wm_only {
        // 只加水印：不缩放、不改格式、不参与「不超过原图」的体积守卫——只加水印
        // 必然要让体积变大，硬压回原图大小等于偷偷降质量。JPEG/WebP 按 92 重编
        // （88 以上是 4:4:4，水印边缘更干净），PNG 仍是无损 100。
        let q = if fmt == Format::Png { 100 } else { 92 };
        let (bytes, colors) = encode_full(&img, fmt, q)?;
        Encoded {
            bytes,
            quality: q,
            colors,
            dims: img.dimensions(),
            note: Some(String::from(t("只加水印，不压缩"))),
        }
    } else {
        match s.mode {
        CompressMode::TargetSize => {
            // 原图本身就没超预算：直接沿用原文件，一个像素都不动
            let asked = (s.target_kb as u64) * 1024;
            if src_fmt == Some(fmt) && !resized && !s.wm_on && src_size(src) <= asked {
                let original = fs::read(src).map_err(|e| tf("读取原文件失败：{}", &[&e]))?;
                write_atomic(&path, &original)?;
                return Ok(Outcome {
                    out_path: path,
                    out_size: original.len() as u64,
                    out_dims: (sw, sh),
                    quality: 0,
                    colors: None,
                    ms: t0.elapsed().as_millis(),
                    note: Some(String::from(t("原图已在目标体积内，直接沿用原文件"))),
                    skipped: false,
                    kept: true,
                });
            }
            // EXIF 要占几百到几 KB，先把这部分预算扣掉，压完才不会超目标
            let reserve = exif_reserve;
            let budget = asked.saturating_sub(reserve).max(1024);
            fit_target(img, fmt, budget)?
        }
        _ => {
            let q = quality_profile(s, fmt);
            let same = src_fmt == Some(fmt);
            let lossy = fmt != Format::Png;
            if s.wm_on {
                // 压缩 + 水印（同格式 / 跨格式 / 缩放都算）：先按用户质量编，
                // 超过原图就回退到装得下的最高质量；PNG 不走质量回退、原样返回并说明
                encode_wm_budget(&img, fmt, q, WM_COMPRESS_FLOOR_Q, wm_budget)?
            } else if !same && !resized && lossy {
                // 转换输出格式（如 JPEG→WebP，1.3.0 记录的已知问题）：q 高时编出来可能
                // 比原图大得多，同样沿质量轴回退守住「不压大」（PNG 无损输出不走这里）
                encode_convert_budget(&img, fmt, q, CONVERT_FLOOR_Q, wm_budget)?
            } else if resized && same && q > 1 {
                // 缩放过尺寸、同格式输出：q=100 这类高档位重编（4:4:4）常比原图大 20~30%，
                // 用户要的是「压小」，不是把图撑大：超了就沿质量轴回退到不超过原图
                shrink_to_budget(&img, fmt, q, RESIZE_FLOOR_Q, wm_budget)?
            } else {
                let (bytes, colors) = encode_full(&img, fmt, q)?;
                let mut enc = Encoded {
                    bytes,
                    quality: q,
                    colors,
                    dims: img.dimensions(),
                    note: None,
                };
                // 高画质档（≥88）默认走 4:4:4，体积比 4:2:0 大一截：同格式重编若反而
                // 比原图大，先退到同质量的 4:2:0 再决定是否沿用原文件
                //（Caesium「候选实编取小」思路，只在会失败的那一侧多编一次）
                if fmt == Format::Jpeg
                    && same
                    && !resized
                    && !s.wm_on
                    && q >= 88
                    && enc.bytes.len() as u64 >= orig_bytes
                {
                    if let Ok(b420) = encode_jpeg(&img, q, false) {
                        if b420.len() < enc.bytes.len() {
                            enc.bytes = b420;
                            enc.note = Some(String::from(t(
                                "高画质档改用 4:2:0 色度采样以避免体积变大",
                            )));
                        }
                    }
                }
                enc
            }
        }
        }
    };

    if cancelled() {
        return Err(String::from(CANCELLED));
    }
    // 挂元数据：先 ICC（WebP 要求 ICCP 排在 EXIF 前），再 EXIF（按输出尺寸改写宽高）
    let mut enc = enc;
    if let Some(ic) = icc.as_ref() {
        enc.bytes = ic.attach(std::mem::take(&mut enc.bytes), fmt.container(), enc.dims);
    }
    if let Some(ex) = exif.as_mut() {
        ex.set_dims(enc.dims.0, enc.dims.1);
        enc.bytes = ex.attach(std::mem::take(&mut enc.bytes), fmt.container(), enc.dims);
    }

    if enc.note.is_some() {
        note = enc.note.clone();
    } else if kept_original {
        note = Some(String::from(t("原图小于目标尺寸，已保持原样（未放大）")));
    }

    let same_format = src_fmt == Some(fmt);
    // 跨格式转 PNG 没有质量轴可退（无损语义），体积比原图大时至少如实说明
    if note.is_none()
        && !same_format
        && fmt == Format::Png
        && !resized
        && !s.wm_on
        && !s.wm_only
        && !matches!(s.mode, CompressMode::TargetSize)
        && enc.bytes.len() as u64 >= src_size(src)
    {
        note = Some(String::from(t("转换为 PNG 后体积大于原图")));
    }

    // 「压缩不该把文件搞大」：同格式重建若没占到便宜，就直接沿用原文件
    // （指定大小模式除外，那时用户明确要求压到某个体积；
    //   做过缩放的也不能回退，否则用户设的尺寸就白设了）
    if same_format
        && !resized
        && !s.wm_on
        && !s.wm_only
        && !matches!(s.mode, CompressMode::TargetSize)
        && enc.bytes.len() as u64 >= src_size(src)
    {
        let original = fs::read(src).map_err(|e| tf("读取原文件失败：{}", &[&e]))?;
        if original.len() as u64 <= enc.bytes.len() as u64 {
            write_atomic(&path, &original)?;
            return Ok(Outcome {
                out_path: path,
                out_size: original.len() as u64,
                out_dims: (sw, sh),
                quality: enc.quality,
                colors: enc.colors,
                ms: t0.elapsed().as_millis(),
                note: Some(String::from(t("重新编码反而更大，已保留原文件"))),
                skipped: false,
                kept: true,
            });
        }
    }

    if cancelled() {
        return Err(String::from(CANCELLED));
    }
    write_atomic(&path, &enc.bytes)?;

    Ok(Outcome {
        out_path: path,
        out_size: enc.bytes.len() as u64,
        out_dims: enc.dims,
        quality: enc.quality,
        colors: enc.colors,
        ms: t0.elapsed().as_millis(),
        note,
        skipped: false,
        kept: false,
    })
}

// ---------------------------------------------------------------- 线程池

pub struct Job {
    pub idx: usize,
    /// 批次内的序号（从 1 起），「文件夹名+序号」命名用它
    pub seq: usize,
    pub src: PathBuf,
    pub settings: Settings,
}

pub enum Msg {
    Started(usize),
    Done(usize, Outcome),
    Failed(usize, String),
    /// 被暂停 / 停止打断，任务已放回待办队首（界面应把这一项改回「待处理」）
    Interrupted(usize),
}

struct PoolState {
    queue: VecDeque<Job>,
    /// 当前这一轮运行使用的参数：暂停期间改参数后 `reconfigure` 会改写它，
    /// 还在排队的和被打断放回的任务都会按最新的这份跑
    settings: Settings,
    paused: bool,
    stop: bool,
    /// 并发数（活跃 worker 的目标数量）
    target_workers: usize,
    /// 当前活跃的 worker id；缩并发时把多余的移进 `retiring`
    active: Vec<u64>,
    retiring: Vec<u64>,
    next_id: u64,
}

struct Shared {
    st: Mutex<PoolState>,
    cv: Condvar,
    /// 暂停 / 停止 / 重配时的打断标记：正在跑的任务各个阶段检查它并尽快退出
    abort: Arc<AtomicBool>,
    waker: cpui::Waker,
}

/// 并行编码池。
///
/// 相比最初版本多了三件事：
/// 1. **任务可打断**：暂停 / 停止立刻置 `abort`，正在解码 / 试编的任务在阶段/探点之间退出，
///    把任务放回队首（暂停）或直接丢弃（停止），不再让用户等当前那张跑完；
/// 2. **暂停期间可改参数**：`reconfigure` 原地改写排队任务的参数并调整 worker 数
///    （并发数调大补线程、调小让多余线程退出），恢复后按新参数继续；
/// 3. **空闲零 CPU**：worker 等条件变量而不是 25ms 轮询，暂停 / 跑完不占 CPU。
pub struct Pool {
    rx: Receiver<Msg>,
    tx: Sender<Msg>,
    shared: Arc<Shared>,
    pub total: usize,
    pub processed: usize,
}

fn spawn_worker(shared: Arc<Shared>, tx: Sender<Msg>, id: u64) {
    let _ = std::thread::Builder::new()
        .name(String::from("sprypic-encode"))
        .spawn(move || loop {
            let (mut job, avif_threads) = {
                let mut st = match shared.st.lock() {
                    Ok(g) => g,
                    Err(_) => return,
                };
                loop {
                    if st.stop || st.retiring.contains(&id) {
                        st.retiring.retain(|x| *x != id);
                        return;
                    }
                    if !st.paused && !shared.abort.load(Ordering::Acquire) {
                        if let Some(mut j) = st.queue.pop_front() {
                            j.settings = st.settings.clone();
                            // AVIF 编码线程预算 = 硬件线程 ÷ 当前 worker 数（最少 1）：
                            // 并发 4 时每个 worker 单线程，只勾 1 张时单个任务吃满 4 线程
                            let hw = std::thread::available_parallelism()
                                .map(|n| n.get())
                                .unwrap_or(4);
                            let threads = (hw / st.target_workers.max(1)).clamp(1, 4);
                            break (j, threads);
                        }
                    }
                    st = match shared.cv.wait(st) {
                        Ok(g) => g,
                        Err(_) => return,
                    };
                }
            };
            let idx = job.idx;
            let _ = tx.send(Msg::Started(idx));
            shared.waker.wake();

            let token = Arc::clone(&shared.abort);
            let _avif_threads_guard = crate::avif::set_threads(avif_threads);
            let result = with_cancel(token, || run_at(&job.src, &job.settings, job.seq));
            if matches!(&result, Err(e) if e == CANCELLED) {
                // 被打断：暂停时放回队首等恢复后按（可能已更新的）新参数重跑；停止则丢弃
                if let Ok(mut st) = shared.st.lock() {
                    if !st.stop {
                        job.settings = st.settings.clone();
                        st.queue.push_front(job);
                    }
                }
                let _ = tx.send(Msg::Interrupted(idx));
                shared.waker.wake();
                trim_working_set();
                continue;
            }
            let msg = match result {
                Ok(o) => Msg::Done(idx, o),
                Err(e) => Msg::Failed(idx, e),
            };
            let _ = tx.send(msg);
            shared.waker.wake();
        });
}

impl Pool {
    pub fn spawn(jobs: Vec<Job>, concurrency: usize, waker: cpui::Waker) -> Self {
        let total = jobs.len();
        let settings = jobs
            .first()
            .map(|j| j.settings.clone())
            .unwrap_or_default();
        let (tx, rx) = mpsc::channel::<Msg>();
        let want = concurrency.clamp(1, 16).min(total.max(1));
        let shared = Arc::new(Shared {
            st: Mutex::new(PoolState {
                queue: VecDeque::from(jobs),
                settings,
                paused: false,
                stop: false,
                target_workers: want,
                active: (0..want as u64).collect(),
                retiring: Vec::new(),
                next_id: want as u64,
            }),
            cv: Condvar::new(),
            abort: Arc::new(AtomicBool::new(false)),
            waker,
        });
        for id in 0..want as u64 {
            spawn_worker(Arc::clone(&shared), tx.clone(), id);
        }
        Self {
            rx,
            tx,
            shared,
            total,
            processed: 0,
        }
    }

    pub fn cancel(&self) {
        if let Ok(mut st) = self.shared.st.lock() {
            st.stop = true;
            st.paused = false;
            self.shared.abort.store(true, Ordering::Release);
        }
        self.shared.cv.notify_all();
    }

    /// 暂停 / 继续：暂停立即打断在途任务（放回队首），worker 进入条件变量等待、不占 CPU
    pub fn pause(&self, on: bool) {
        if let Ok(mut st) = self.shared.st.lock() {
            if !st.stop {
                st.paused = on;
                self.shared.abort.store(on, Ordering::Release);
            }
        }
        self.shared.cv.notify_all();
        if on {
            trim_working_set();
        }
    }

    /// 暂停期间修改参数 / 并发数：改写所有待办任务的参数，并按新并发数增减 worker。
    /// 恢复（`pause(false)`）后按新参数继续跑剩下的，已完成的不受影响。
    pub fn reconfigure(&self, settings: Settings, concurrency: usize) {
        let mut spawn_ids: Vec<u64> = Vec::new();
        {
            let Ok(mut st) = self.shared.st.lock() else {
                return;
            };
            if st.stop {
                return;
            }
            st.settings = settings.clone();
            for j in st.queue.iter_mut() {
                j.settings = settings.clone();
            }
            let want = concurrency.clamp(1, 16).min(self.total.max(1));
            st.target_workers = want;
            let cur = st.active.len();
            if want > cur {
                for _ in cur..want {
                    let id = st.next_id;
                    st.next_id += 1;
                    st.active.push(id);
                    spawn_ids.push(id);
                }
            } else if want < cur {
                for _ in want..cur {
                    if let Some(id) = st.active.pop() {
                        st.retiring.push(id);
                    }
                }
            }
        }
        for id in spawn_ids {
            spawn_worker(Arc::clone(&self.shared), self.tx.clone(), id);
        }
        self.shared.cv.notify_all();
    }

    pub fn drain(&mut self) -> Vec<Msg> {
        let mut out = Vec::new();
        while let Ok(m) = self.rx.try_recv() {
            out.push(m);
        }
        out
    }
}

impl Drop for Pool {
    fn drop(&mut self) {
        self.cancel();
    }
}

// ---------------------------------------------------------------- 测试

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Naming, PxMode, ResizeMode};

    fn scratch_dir() -> PathBuf {
        let dir = std::env::temp_dir().join("sprypic_selftest");
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// 造一张有噪声的彩色图，压缩比才有意义
    fn make_sample(path: &Path, w: u32, h: u32) {
        let mut img = image::RgbImage::new(w, h);
        for (x, y, px) in img.enumerate_pixels_mut() {
            let n = ((x * 7919 + y * 104729) % 23) as u8;
            *px = image::Rgb([
                (x * 255 / w.max(1)) as u8 ^ n,
                (y * 255 / h.max(1)) as u8,
                (((x + y) % 256) as u8).saturating_add(n),
            ]);
        }
        img.save(path).unwrap();
    }

    #[test]
    fn interpolate_hits_the_target_between_brackets() {
        // 合成曲线：体积 ≈ exp(0.05·q)，夹逼区间取 40（装得下）与 80（装不下）
        let size = |q: u16| (0.05 * q as f64).exp() as u64;
        let q = interpolate_param((40, size(40)), (80, size(80)), size(60));
        assert!((q as i32 - 60).abs() <= 1, "插值到了 {q}");
    }

    #[test]
    fn search_lands_near_budget_in_few_probes() {
        // 合成编码器：严格单调，一次调用就当成一次真实编码
        let size = |q: u16| (2000.0 * (0.06 * q as f64).exp()) as usize;
        let target = ((size(70) + size(71)) / 2) as u64;
        let calls = std::cell::Cell::new(0);
        let fit = search_best((1, 100), 85, 5, target, |q| {
            calls.set(calls.get() + 1);
            Ok(Probe {
                bytes: vec![0u8; size(q)],
                param: q,
                colors: None,
                dims: (1, 1),
            })
        })
        .expect("不该出错");
        let hit = fit.hit.expect("应该命中预算");
        assert!(size(hit.param) as u64 <= target, "越界了：q={}", hit.param);
        let ideal = (1..=100).filter(|v| size(*v) as u64 <= target).max().unwrap();
        assert!(hit.param + 1 >= ideal, "q={} 离理想 {ideal} 太远", hit.param);
        assert!(calls.get() <= 5, "探了 {} 次，太贵", calls.get());
    }

    /// 回归：目标体积只比高质量档小一点点时，不能像旧实现那样一路撞墙、
    /// 最后交出远低于预算的旧命中（基准里 photo_medium 210KB→200KB 曾被压成 26KB/q42）
    #[test]
    fn search_does_not_stall_when_target_hugs_high_quality() {
        // 近似基准里的真实曲线：q42 处 26KB，往上一路爬到 q82 的 205,107B，高端很平
        let size = |q: u16| -> usize {
            if q <= 42 {
                26_000
            } else if q <= 82 {
                let t = (q - 42) as f64 / 40.0;
                (26_000.0 + 179_107.0 * t.powi(3)) as usize
            } else {
                205_107 + (q - 82) as usize * 3_000
            }
        };
        let target = 200 * 1024; // 204,800B：q82 只超 307B，理想答案是 q81
        let calls = std::cell::Cell::new(0);
        let fit = search_best((1, 100), 85, 5, target, |q| {
            calls.set(calls.get() + 1);
            Ok(Probe {
                bytes: vec![0u8; size(q)],
                param: q,
                colors: None,
                dims: (1, 1),
            })
        })
        .expect("不该出错");
        let hit = fit.hit.expect("应该命中预算");
        assert!(size(hit.param) as u64 <= target);
        assert!(
            hit.param >= 80,
            "贴边时质量掉到 q{}（{} 字节），预算只用了 {:.0}%",
            hit.param,
            size(hit.param),
            100.0 * size(hit.param) as f64 / target as f64
        );
        assert!(calls.get() <= 5, "探了 {} 次，太贵", calls.get());
    }

    #[test]
    fn target_size_jpeg_uses_the_whole_budget() {
        let dir = scratch_dir();
        let src = dir.join("jpeg_target.jpg");
        make_sample(&src, 1200, 800);
        // 样本必须比预算大，否则会走「原图已在目标体积内」的捷径，测不到搜索
        assert!(
            fs::read(&src).unwrap().len() > 48 * 1024,
            "样本图比目标还小，测不到搜索"
        );

        let mut s = Settings::default();
        s.format = OutFormat::Keep;
        s.mode = CompressMode::TargetSize;
        s.target_kb = 48;
        s.out_dir = dir.display().to_string();
        s.conflict = Conflict::Suffix;

        let out = run(&src, &s).expect("JPEG 编码应成功");
        assert!(out.out_size <= 48 * 1024, "结果 {} 字节超过目标", out.out_size);
        // 质量搜索要把预算吃满：落在 85% 以下说明提前收手了
        assert!(
            out.out_size >= 40 * 1024,
            "只用了预算的 {:.0}%（{} 字节）",
            100.0 * out.out_size as f64 / (48.0 * 1024.0),
            out.out_size
        );
        assert_eq!(out.out_dims, (1200, 800));
    }

    /// 原图本来就在目标体积内：一个像素都不该动
    #[test]
    fn target_size_keeps_original_when_it_already_fits() {
        let dir = scratch_dir();
        let src = dir.join("already_small.jpg");
        make_sample(&src, 400, 300);
        let original = fs::read(&src).unwrap();

        let mut s = Settings::default();
        s.format = OutFormat::Keep;
        s.mode = CompressMode::TargetSize;
        s.target_kb = 4096;
        s.out_dir = dir.display().to_string();
        s.conflict = Conflict::Suffix;

        let out = run(&src, &s).expect("应直接沿用原文件");
        assert_eq!(out.out_size, original.len() as u64);
        assert_eq!(fs::read(&out.out_path).unwrap(), original);
        assert!(out.kept, "沿用原文件应标记 kept（界面显示橙色跳过图标）");
        assert!(
            out.note.as_deref().unwrap_or("").contains("沿用"),
            "提示语：{:?}",
            out.note
        );
    }

    #[test]
    fn target_size_webp_hits_budget() {
        let dir = scratch_dir();
        let src = dir.join("webp_src.png");
        make_sample(&src, 1000, 700);

        let mut s = Settings::default();
        s.format = OutFormat::Webp;
        s.mode = CompressMode::TargetSize;
        s.target_kb = 60;
        s.out_dir = dir.display().to_string();
        s.conflict = Conflict::Suffix;

        let out = run(&src, &s).expect("WebP 编码应成功");
        assert_eq!(
            out.out_path.extension().unwrap().to_string_lossy(),
            "webp"
        );
        assert!(out.out_size > 0);
        assert!(
            out.out_size <= 60 * 1024,
            "结果 {} 字节，超过 60KB 目标",
            out.out_size
        );
        assert_eq!(out.out_dims, (1000, 700));
    }

    /// 平滑渐变：可压缩、颜色数远超 256，PNG 两档都能测出差别
    fn gradient_png(path: &Path, w: u32, h: u32) {
        let img = image::RgbImage::from_fn(w, h, |x, y| {
            image::Rgb([
                (x * 255 / w.max(1)) as u8,
                (y * 255 / h.max(1)) as u8,
                ((x + y) % 256) as u8,
            ])
        });
        img.save(path).unwrap();
    }

    /// 「保持清晰」档的 PNG：像素一字不差
    #[test]
    fn png_lossless_is_pixel_perfect() {
        let dir = scratch_dir();
        let src = dir.join("png_lossless_src.png");
        gradient_png(&src, 320, 240);

        let mut s = Settings::default();
        s.format = OutFormat::Png;
        s.mode = CompressMode::KeepDetail;
        s.out_dir = dir.display().to_string();
        s.conflict = Conflict::Suffix;

        let out = run(&src, &s).expect("PNG 编码应成功");
        assert_eq!(
            image::open(&src).unwrap().to_rgba8(),
            image::open(&out.out_path).unwrap().to_rgba8(),
            "无损档不能动任何像素"
        );
        assert_eq!(out.colors, None, "保持清晰档不该量化");
    }

    /// 「文件更小」档的 PNG：量化到调色板，色数受滑块约束
    #[test]
    fn png_smaller_quantizes_to_a_palette() {
        let dir = scratch_dir();
        let src = dir.join("png_quant_src.png");
        make_photo(&src, 400, 300);
        let original = fs::metadata(&src).unwrap().len();

        let mut s = Settings::default();
        s.format = OutFormat::Png;
        s.mode = CompressMode::Smaller;
        s.quality = 75; // 192 色
        s.out_dir = dir.display().to_string();
        s.conflict = Conflict::Suffix;

        let out = run(&src, &s).expect("PNG 编码应成功");
        let colors = out.colors.expect("量化档要报出实际色数");
        assert!(colors <= 192, "请求 192 色，实际用了 {colors} 色");
        assert!(
            out.out_size < original,
            "量化后 {} 字节，不比原图 {} 字节小",
            out.out_size,
            original
        );
    }

    /// 照片类样本：平滑底色叠高频噪声。无损压不动、量化压得动，
    /// 才能测出「装不下时先量化」而不是靠结构化的噪声图蒙混过关。
    fn make_photo(path: &Path, w: u32, h: u32) {
        photo_rgb(w, h).save(path).unwrap();
    }

    /// 照片类像素：渐变底 + 高频噪声，JPEG 压缩比和真实照片接近
    fn photo_rgb(w: u32, h: u32) -> image::RgbImage {
        image::RgbImage::from_fn(w, h, |x, y| {
            // 真加噪：用哈希而不是线性同余，否则噪声自己有周期性，
            // PNG 行滤波能把它预言掉，测出来的体积完全不真实
            let mut h = x.wrapping_mul(0x9E37_79B1) ^ y.wrapping_mul(0x85EB_CA77);
            h ^= h >> 15;
            h = h.wrapping_mul(0x2545_F491);
            h ^= h >> 13;
            let n = (h % 61) as i32 - 30;
            let f = |v: i32| v.clamp(0, 255) as u8;
            image::Rgb([
                f((x * 255 / w.max(1)) as i32 + n),
                f((y * 255 / h.max(1)) as i32 + n / 2),
                f((((x + y) / 2) % 256) as i32 + n / 3),
            ])
        })
    }

    /// 造一张「已经压过」的 JPEG 源图，模拟用户手上现成的照片
    fn make_jpeg_photo(path: &Path, w: u32, h: u32, q: u8) {
        let img = photo_rgb(w, h);
        let mut buf = Vec::new();
        jpeg_encoder::Encoder::new(&mut buf, q)
            .encode(img.as_raw(), w as u16, h as u16, jpeg_encoder::ColorType::Rgb)
            .unwrap();
        fs::write(path, buf).unwrap();
    }

    fn wm_only_settings(dir: &Path) -> Settings {
        let mut s = Settings::default();
        s.format = OutFormat::Keep;
        s.out_dir = dir.display().to_string();
        s.conflict = Conflict::Suffix;
        s.wm_only = true;
        s.wm_text = String::from("SpryPic");
        s.wm_size = 10;
        s
    }

    /// 只差一点点：缩一点点边长保住无损，别急着量化
    #[test]
    fn png_target_size_prefers_lossless_when_close() {
        let dir = scratch_dir();
        let src = dir.join("png_close_src.png");
        // 图别太大：debug 构建里 libdeflate 慢十倍，测试跑一分钟不值得
        make_photo(&src, 320, 240);

        let lossless = png::encode_lossless(&image::open(&src).unwrap())
            .expect("无损编码应成功")
            .len() as u64;
        // 只要求省 15%：在 1.4 倍的「缩一点也值」区间内
        let target_kb = (lossless * 85 / 100 / 1024).max(4) as u32;

        let mut s = Settings::default();
        s.format = OutFormat::Png;
        s.mode = CompressMode::TargetSize;
        s.target_kb = target_kb;
        s.out_dir = dir.display().to_string();
        s.conflict = Conflict::Suffix;

        let out = run(&src, &s).expect("PNG 编码应成功");
        assert_eq!(out.colors, None, "只差一成半，应当缩尺寸保住无损");
        assert!(out.out_dims.0 < 320, "应当把边长缩了一点");
        assert!(
            out.out_size <= target_kb as u64 * 1024,
            "结果 {} 字节，超过 {} KB 目标",
            out.out_size,
            target_kb
        );
    }

    /// 差得远：靠量化进预算，这时才动色数
    #[test]
    fn png_target_size_quantizes_when_far_below() {
        let dir = scratch_dir();
        let src = dir.join("png_target_src.png");
        make_photo(&src, 320, 240);

        let lossless = png::encode_lossless(&image::open(&src).unwrap())
            .expect("无损编码应成功")
            .len() as u64;
        // 只给四成：远超「缩一点就行」的范围，只能量化
        let target_kb = (lossless * 40 / 100 / 1024).max(4) as u32;

        let mut s = Settings::default();
        s.format = OutFormat::Png;
        s.mode = CompressMode::TargetSize;
        s.target_kb = target_kb;
        s.out_dir = dir.display().to_string();
        s.conflict = Conflict::Suffix;

        let out = run(&src, &s).expect("PNG 编码应成功");
        assert!(out.colors.is_some(), "目标体积模式应当走量化档");
        assert!(
            out.out_size <= target_kb as u64 * 1024,
            "结果 {} 字节，超过 {} KB 目标",
            out.out_size,
            target_kb
        );
    }

    /// 「文件夹名+序号」：批次序号决定编号，撞到已有文件就往后顺延，绝不覆盖
    #[test]
    fn folder_seq_names_by_index() {
        let dir = scratch_dir().join("seq_batch");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let a = dir.join("a.png");
        let b = dir.join("b.png");
        make_sample(&a, 300, 200);
        make_sample(&b, 300, 200);

        let mut s = Settings::default();
        s.format = OutFormat::Jpeg;
        s.out_dir = dir.display().to_string();
        // 0.9.4 起文件名走模板：界面选「文件夹名+序号」时会写入这个模板
        s.naming = Naming::FolderSeq;
        s.name_template = String::from("{foldername}-{index}");
        s.index_width = 3;

        let out1 = run_at(&a, &s, 1).unwrap();
        let out2 = run_at(&b, &s, 2).unwrap();
        assert_eq!(out1.out_path.file_name().unwrap(), "seq_batch-001.jpg");
        assert_eq!(out2.out_path.file_name().unwrap(), "seq_batch-002.jpg");

        // 同一个序号再来一次：不能覆盖，按重名策略（加后缀）另存
        let out3 = run_at(&b, &s, 2).unwrap();
        assert_eq!(out3.out_path.file_name().unwrap(), "seq_batch-002-2.jpg");
        assert!(out1.out_path.exists() && out2.out_path.exists() && out3.out_path.exists());
    }

    /// 后缀可以自定义，且会自动补分隔符
    #[test]
    fn custom_suffix_is_used() {
        let dir = scratch_dir().join("suffix_test");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let src = dir.join("photo.png");
        make_sample(&src, 200, 150);

        let mut s = Settings::default();
        s.format = OutFormat::Jpeg;
        s.out_dir = dir.display().to_string();
        s.conflict = Conflict::Suffix;
        s.suffix = String::from("web");

        let out = run(&src, &s).unwrap();
        assert_eq!(out.out_path.file_name().unwrap(), "photo_web.jpg");
    }

    #[test]
    fn jpeg_long_edge_resize() {
        let dir = scratch_dir();
        let src = dir.join("jpeg_src.png");
        make_sample(&src, 1600, 900);

        let mut s = Settings::default();
        s.format = OutFormat::Jpeg;
        s.resize_on = true;
        s.resize_mode = ResizeMode::LongEdge;
        s.long_edge = 800;
        s.out_dir = dir.display().to_string();

        let out = run(&src, &s).expect("JPEG 编码应成功");
        assert_eq!(out.out_dims, (800, 450));
        assert_eq!(
            out.out_path.extension().unwrap().to_string_lossy(),
            "jpg"
        );
    }

    #[test]
    fn never_inflates_same_format() {
        let dir = scratch_dir();
        let src = dir.join("tiny.jpg");

        // 一张已经很小的纯色 JPEG，重新编码几乎必然变大
        let img = image::RgbImage::from_pixel(64, 64, image::Rgb([120, 130, 140]));
        img.save(&src).unwrap();
        let original_len = fs::metadata(&src).unwrap().len();

        let mut s = Settings::default();
        s.format = OutFormat::Keep;
        s.out_dir = dir.display().to_string();
        s.conflict = Conflict::Suffix;

        let out = run(&src, &s).expect("应当成功");
        assert!(out.out_size <= original_len, "输出不应大于原图");
    }

    /// 回归 BUG_1.3：JPEG → WebP、高质量时输出不能比原图大（之前跨格式没守卫会涨 70%+）
    #[test]
    fn cross_format_to_webp_never_inflates() {
        let dir = scratch_dir();
        let src = dir.join("cross_webp.jpg");
        make_sample(&src, 480, 320);
        let original_len = fs::metadata(&src).unwrap().len();

        let mut s = Settings::default();
        s.format = OutFormat::Webp;
        s.mode = CompressMode::Smaller;
        s.quality = 95;
        s.out_dir = dir.display().to_string();
        s.conflict = Conflict::Suffix;

        let out = run(&src, &s).expect("应当成功");
        assert_eq!(out.out_path.extension().unwrap().to_string_lossy(), "webp");
        assert!(
            out.out_size <= original_len,
            "跨格式转换后 {} 字节 > 原图 {} 字节",
            out.out_size,
            original_len
        );
        assert!(out.quality < 95, "应回退过质量：q={}", out.quality);
        assert!(
            out.note.as_deref().unwrap_or("").contains("转换"),
            "提示语：{:?}",
            out.note
        );
    }

    /// 跨格式转无损 PNG 没有质量轴可退：体积比原图大时至少给说明
    #[test]
    fn cross_format_to_png_notes_larger_output() {
        let dir = scratch_dir();
        let src = dir.join("cross_png.jpg");
        make_sample(&src, 480, 320);
        let original_len = fs::metadata(&src).unwrap().len();

        let mut s = Settings::default();
        s.format = OutFormat::Png;
        s.mode = CompressMode::KeepDetail;
        s.out_dir = dir.display().to_string();
        s.conflict = Conflict::Suffix;

        let out = run(&src, &s).expect("应当成功");
        assert_eq!(out.out_path.extension().unwrap().to_string_lossy(), "png");
        assert!(out.out_size > original_len, "前提：无损 PNG 应比 JPEG 源大");
        assert!(
            out.note.as_deref().unwrap_or("").contains("PNG"),
            "提示语应说明转 PNG 后变大：{:?}",
            out.note
        );
    }

    /// 只加水印的 JPEG：不参与「不超过原图」的体积守卫（只加水印必然变大），
    /// 按高质量重编，质量不砸到地板，提示里写明「只加水印，不压缩」。
    #[test]
    fn watermark_only_jpeg_keeps_high_quality() {
        let dir = scratch_dir();
        let src = dir.join("wm_only_src.jpg");
        make_jpeg_photo(&src, 480, 320, 82);
        let _original = fs::metadata(&src).unwrap().len();

        let s = wm_only_settings(&dir);
        let out = run(&src, &s).expect("只加水印应成功");
        assert_eq!(out.out_dims, (480, 320), "只加水印不改尺寸");
        assert_eq!(out.out_path.extension().unwrap().to_string_lossy(), "jpg");
        assert!(out.quality >= 90, "只加水印不该为了体积降质量：{}", out.quality);
        assert!(
            out.note.as_deref().unwrap_or("").contains("只加水印"),
            "提示语：{:?}",
            out.note
        );
    }

    /// 压缩 + 水印、质量 95、同格式：这正是 1.2.0 体积涨大的场景。
    /// 不能沿用原文件（水印得写进去），但必须自动回退质量把体积压回原图以内。
    #[test]
    fn watermark_compress_high_quality_does_not_inflate() {
        let dir = scratch_dir();
        let src = dir.join("wm95_src.jpg");
        make_jpeg_photo(&src, 480, 320, 78);
        let original = fs::metadata(&src).unwrap().len();

        let mut s = wm_only_settings(&dir);
        s.wm_only = false;
        s.wm_on = true;
        s.mode = CompressMode::Smaller;
        s.quality = 95;
        s.wm_size = 8;

        let out = run(&src, &s).expect("压缩 + 水印应成功");
        assert_eq!(out.out_dims, (480, 320));
        assert!(
            out.out_size <= original,
            "带水印 q95 输出 {} 字节，比原图 {original} 字节还大",
            out.out_size
        );
        assert!(out.quality < 95, "应当自动降质量，实际还按 {} 编的", out.quality);
        assert!(out.quality >= WM_COMPRESS_FLOOR_Q, "质量跌破下限：{}", out.quality);
        assert!(
            out.note.as_deref().unwrap_or("").contains("降到"),
            "降质量要如实写进提示：{:?}",
            out.note
        );
    }

    /// 无水印的常规压缩不走带水印兜底：同格式体积变大仍沿用原文件（原有承诺不动）
    #[test]
    fn plain_compress_still_keeps_original_bytes() {
        let dir = scratch_dir();
        let src = dir.join("plain_keep_src.jpg");
        make_jpeg_photo(&src, 480, 320, 60);
        let original = fs::read(&src).unwrap();

        let mut s = Settings::default();
        s.format = OutFormat::Keep;
        s.out_dir = dir.display().to_string();
        s.conflict = Conflict::Suffix;
        s.mode = CompressMode::Smaller;
        s.quality = 98;

        let out = run(&src, &s).expect("应成功");
        assert_eq!(
            fs::read(&out.out_path).unwrap(),
            original,
            "重编变大时应原样沿用原文件字节"
        );
        assert!(out.kept, "沿用原文件应标记 kept");
        assert!(
            out.note.as_deref().unwrap_or("").contains("保留原文件"),
            "提示语：{:?}",
            out.note
        );
    }

    /// 预算紧到连最低质量都装不下：交最低质量那版，并在 note 里如实说明
    #[test]
    fn watermark_budget_reports_when_floor_still_exceeds() {
        let img = DynamicImage::ImageRgb8(photo_rgb(160, 120));
        let e = encode_wm_budget(&img, Format::Jpeg, 90, WM_ONLY_FLOOR_Q, 64).expect("编码应成功");
        assert_eq!(e.quality, WM_ONLY_FLOOR_Q, "装不下时应交出最低质量那版");
        assert!(e.bytes.len() > 64);
        assert!(
            e.note.as_deref().unwrap_or("").contains("仍略大于原图"),
            "提示语：{:?}",
            e.note
        );
    }

    /// 只加水印的 PNG 仍是无损档：不改色数、水印真的画进了像素
    #[test]
    fn watermark_only_png_stays_lossless() {
        let dir = scratch_dir();
        let src = dir.join("wm_only_src.png");
        gradient_png(&src, 320, 240);

        let s = wm_only_settings(&dir);
        let out = run(&src, &s).expect("只加水印应成功");
        assert_eq!(out.quality, 100, "PNG 只加水印应保持无损档");
        assert_eq!(out.colors, None, "无损档不该走调色板量化");
        let before = image::open(&src).unwrap().to_rgba8();
        let after = image::open(&out.out_path).unwrap().to_rgba8();
        assert_eq!(before.dimensions(), after.dimensions(), "只加水印不改尺寸");
        assert_ne!(before.as_raw(), after.as_raw(), "水印应当画进输出");
    }

    #[test]
    fn suffix_does_not_collide() {
        let dir = scratch_dir();
        let src = dir.join("dup.png");
        make_sample(&src, 120, 120);

        let mut s = Settings::default();
        s.format = OutFormat::Png;
        s.out_dir = dir.display().to_string();
        s.conflict = Conflict::Suffix;

        let a = run(&src, &s).expect("第一次");
        let b = run(&src, &s).expect("第二次");
        assert_ne!(a.out_path, b.out_path, "重名时应换一个文件名");
        assert!(a.out_path.exists() && b.out_path.exists());
    }

    /// 质量 100 + 缩放 + 原格式：重编后比原图大时，自动降质量到不超过原图（尺寸仍是缩放后的）
    #[test]
    fn resized_high_quality_does_not_inflate() {
        let dir = scratch_dir();
        let src = dir.join("resize_q100_src.jpg");
        make_jpeg_photo(&src, 1200, 900, 80);
        let original = fs::metadata(&src).unwrap().len();

        let mut s = Settings::default();
        s.format = OutFormat::Keep;
        s.out_dir = dir.display().to_string();
        s.conflict = Conflict::Suffix;
        s.mode = CompressMode::Smaller;
        s.quality = 100;
        s.resize_on = true;
        s.resize_mode = ResizeMode::LongEdge;
        s.long_edge = 1100;

        let out = run(&src, &s).expect("应成功");
        assert!(out.out_dims.0 <= 1100, "尺寸仍应是缩放后的：{:?}", out.out_dims);
        assert!(
            out.out_size <= original,
            "缩放后 q100 输出 {} 字节，比原图 {original} 字节还大",
            out.out_size
        );
        assert!(out.quality < 100, "应当自动降质量，实际还是 {}", out.quality);
        assert!(out.quality >= RESIZE_FLOOR_Q, "质量跌破下限：{}", out.quality);
        assert!(
            out.note.as_deref().unwrap_or("").contains("降到"),
            "降质量要如实写进提示：{:?}",
            out.note
        );
    }

    #[test]
    fn resize_survives_even_when_encode_grows() {
        let dir = scratch_dir();
        let src = dir.join("flat_wide.jpg");

        // 已经很压缩的纯色图，重编码必然变大；但不能因此把用户设的尺寸丢掉
        let img = image::RgbImage::from_pixel(2000, 1000, image::Rgb([30, 40, 50]));
        img.save_with_format(&src, image::ImageFormat::Jpeg).unwrap();

        let mut s = Settings::default();
        s.format = OutFormat::Keep;
        s.conflict = Conflict::Suffix;
        s.resize_on = true;
        s.px_mode = PxMode::Width;
        s.width = 800;
        s.out_dir = dir.display().to_string();

        let out = run(&src, &s).expect("应当成功");
        assert_eq!(out.out_dims, (800, 400), "输出必须是缩放后的尺寸");
    }

    #[test]
    fn sharpen_keeps_dimensions_and_alpha() {
        let img = DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
            40,
            40,
            image::Rgba([200, 100, 50, 255]),
        ));
        let out = sharpen_image(img, 0.22);
        assert_eq!(out.dimensions(), (40, 40));
        assert!(out.color().has_alpha());
    }
    /// 端到端：写盘之后把文件读回来，确认磁盘上的像素尺寸真的变了
    #[test]
    fn uniform_width_lands_on_disk() {
        let dir = scratch_dir();
        let mut s = Settings::default();
        s.format = OutFormat::Jpeg;
        s.conflict = Conflict::Suffix;
        s.resize_on = true;
        s.px_mode = PxMode::Width;
        s.width = 600;
        s.out_dir = dir.display().to_string();

        for (name, w, h) in [("land_wide.png", 2000u32, 1000u32), ("land_tall.png", 1000, 2000)] {
            let src = dir.join(name);
            make_sample(&src, w, h);
            let out = run(&src, &s).expect("应当成功");
            let (ow, oh) = image::image_dimensions(&out.out_path).expect("能读回输出文件");
            assert_eq!(ow, 600, "宽度应统一为 600");
            assert_eq!(oh, (h as u64 * 600 / w as u64) as u32, "高度按各自比例");
        }
    }

    // ---- EXIF 搬运 ----

    /// 只含 IFD0 的小端 TIFF：方向 + 原图宽高
    fn tiff_meta(orientation: u16, w: u32, h: u32) -> Vec<u8> {
        let items: [(u16, u16, u32); 3] = [
            (0x0100, 4, w),           // ImageWidth
            (0x0101, 4, h),           // ImageLength
            (0x0112, 3, orientation as u32), // Orientation
        ];
        let mut t = Vec::new();
        t.extend_from_slice(b"II");
        t.extend_from_slice(&42u16.to_le_bytes());
        t.extend_from_slice(&8u32.to_le_bytes());
        t.extend_from_slice(&(items.len() as u16).to_le_bytes());
        for (tag, ty, v) in items {
            t.extend_from_slice(&tag.to_le_bytes());
            t.extend_from_slice(&ty.to_le_bytes());
            t.extend_from_slice(&1u32.to_le_bytes());
            if ty == 3 {
                t.extend_from_slice(&(v as u16).to_le_bytes());
                t.extend_from_slice(&[0, 0]);
            } else {
                t.extend_from_slice(&v.to_le_bytes());
            }
        }
        t.extend_from_slice(&0u32.to_le_bytes());
        t
    }

    /// 造一张带 EXIF 的 JPEG（像素本身是横的，方向靠 EXIF 记）
    fn jpeg_with_meta(path: &Path, w: u32, h: u32, orientation: u16) {
        let img = image::RgbImage::from_fn(w, h, |x, y| {
            image::Rgb([(x % 256) as u8, (y % 256) as u8, 90])
        });
        let mut buf = Vec::new();
        jpeg_encoder::Encoder::new(&mut buf, 92)
            .encode(img.as_raw(), w as u16, h as u16, jpeg_encoder::ColorType::Rgb)
            .unwrap();

        let tiff = tiff_meta(orientation, w, h);
        let total = 2 + 6 + tiff.len();
        let mut seg = Vec::new();
        seg.extend_from_slice(&[0xFF, 0xE1]);
        seg.extend_from_slice(&(total as u16).to_be_bytes());
        seg.extend_from_slice(b"Exif\0\0");
        seg.extend_from_slice(&tiff);
        // 塞在 SOI 之后（APP0 之前也合法，解码器都能读）
        buf.splice(2..2, seg);
        fs::write(path, buf).unwrap();
    }

    fn read_orientation(path: &Path) -> image::metadata::Orientation {
        let bytes = fs::read(path).unwrap();
        let mut dec = image::ImageReader::new(std::io::Cursor::new(bytes))
            .with_guessed_format()
            .unwrap()
            .into_decoder()
            .unwrap();
        dec.orientation()
            .unwrap_or(image::metadata::Orientation::NoTransforms)
    }

    #[test]
    fn exif_orientation_is_not_applied_twice() {
        let dir = scratch_dir();
        let src = dir.join("exif_rot.jpg");
        // 像素 300×200 的横图，EXIF 说方向 6（顺时针 90）→ 摆正后应为 200×300
        jpeg_with_meta(&src, 300, 200, 6);

        let mut s = Settings::default();
        s.format = OutFormat::Jpeg;
        s.conflict = Conflict::Suffix;
        s.out_dir = dir.display().to_string();
        s.keep_exif = true;
        s.mode = CompressMode::Smaller;
        s.quality = 60;

        let out = run(&src, &s).expect("应当成功");
        assert_eq!(out.out_dims, (200, 300), "像素要摆正");

        // 关键：输出里的方向必须已经是 1，否则看图软件会再转一次
        assert_eq!(
            read_orientation(&out.out_path),
            image::metadata::Orientation::NoTransforms,
            "方向标记必须归零"
        );
    }

    #[test]
    fn exif_dims_follow_resize() {
        let dir = scratch_dir();
        let src = dir.join("exif_resize.jpg");
        jpeg_with_meta(&src, 800, 600, 1);

        let mut s = Settings::default();
        s.format = OutFormat::Jpeg;
        s.conflict = Conflict::Suffix;
        s.out_dir = dir.display().to_string();
        s.keep_exif = true;
        s.mode = CompressMode::Smaller;
        s.quality = 70;
        s.resize_on = true;
        s.px_mode = PxMode::Width;
        s.width = 400;

        let out = run(&src, &s).expect("应当成功");
        assert_eq!(out.out_dims, (400, 300));

        // EXIF 里的宽高要跟着改，不然软件按 800×600 排版
        let ex = Exif::load(&out.out_path).expect("输出里应当还有 EXIF");
        assert_eq!(ex.tag(0x0112), Some(1), "方向归零");
        assert_eq!(ex.tag(0x0100), Some(400), "ImageWidth 要改成新宽度");
        assert_eq!(ex.tag(0x0101), Some(300), "ImageLength 要改成新高度");
    }

    #[test]
    fn exif_does_not_blow_the_size_budget() {
        let dir = scratch_dir();
        let src = dir.join("exif_budget.jpg");
        jpeg_with_meta(&src, 600, 400, 1);

        let mut s = Settings::default();
        s.format = OutFormat::Jpeg;
        s.conflict = Conflict::Suffix;
        s.out_dir = dir.display().to_string();
        s.keep_exif = true;
        s.mode = CompressMode::TargetSize;
        s.target_kb = 20;

        let out = run(&src, &s).expect("应当成功");
        // EXIF 的字节要算进预算里，不能压到 20KB 再挂上元数据变成 24KB
        assert!(
            out.out_size <= 20 * 1024,
            "结果 {} 字节，超过 20KB（EXIF 没扣预算？）",
            out.out_size
        );
        assert!(Exif::load(&out.out_path).is_some(), "EXIF 应当仍在");
    }

    #[test]
    fn keep_exif_off_strips_metadata() {
        let dir = scratch_dir();
        let src = dir.join("exif_strip.jpg");
        jpeg_with_meta(&src, 300, 200, 6);

        let mut s = Settings::default();
        s.format = OutFormat::Jpeg;
        s.conflict = Conflict::Suffix;
        s.out_dir = dir.display().to_string();
        s.keep_exif = false;
        s.mode = CompressMode::Smaller;
        s.quality = 60;

        let out = run(&src, &s).expect("应当成功");
        // 关掉开关就该干净：没有任何方向信息（像素已经摆正，无需再转）
        assert_eq!(
            read_orientation(&out.out_path),
            image::metadata::Orientation::NoTransforms,
            "关闭后不应残留 EXIF"
        );
    }

    /// ICC 不受 keep_exif 影响：剥掉 EXIF 也要原样带上色彩配置（兼容性 / 广色域不发灰）
    #[test]
    fn icc_profile_survives_even_when_exif_is_stripped() {
        let dir = scratch_dir();
        let src = dir.join("with_icc.jpg");
        make_sample(&src, 480, 320);
        // 给源图塞一段 ICC（APP2）：ICC_PROFILE\0 + 序号 1/1 + 200 字节 profile（含 'acsp'）
        let mut jpg = fs::read(&src).unwrap();
        let mut profile = vec![0u8; 200];
        let plen = profile.len() as u32;
        profile[..4].copy_from_slice(&plen.to_be_bytes());
        profile[36..40].copy_from_slice(b"acsp");
        let total = 2 + 14 + profile.len();
        let mut seg = vec![0xFF, 0xE2];
        seg.extend_from_slice(&(total as u16).to_be_bytes());
        seg.extend_from_slice(b"ICC_PROFILE\0");
        seg.push(1);
        seg.push(1);
        seg.extend_from_slice(&profile);
        jpg.splice(2..2, seg);
        fs::write(&src, &jpg).unwrap();

        let mut s = Settings::default();
        s.format = OutFormat::Jpeg;
        s.conflict = Conflict::Suffix;
        s.out_dir = dir.display().to_string();
        s.keep_exif = false;
        s.mode = CompressMode::Smaller;
        s.quality = 70;

        let out = run(&src, &s).expect("应当成功");
        let bytes = fs::read(&out.out_path).unwrap();
        assert!(
            bytes.windows(12).any(|w| w == b"ICC_PROFILE\0"),
            "输出里应保留 ICC APP2"
        );
        assert!(bytes.windows(4).any(|w| w == b"acsp"), "ICC profile 内容应完整带上");
    }

    /// 高画质档（≥88）的 4:4:4 色度采样若让体积反而变大，应退到同质量 4:2:0 再压，
    /// 而不是直接放弃（沿用原文件）
    #[test]
    fn high_quality_jpeg_falls_back_to_420_before_giving_up() {
        let dir = scratch_dir();
        let src = dir.join("baseline_420.jpg");
        // 用 baseline 4:2:0 编码器造源图：体积夹在 mozjpeg 4:2:0 与 4:4:4 之间
        // （比 4:4:4 小 → 直接重编 4:4:4 会「变大」；比 4:2:0 大 → 退回 4:2:0 能真正压小）
        let img = image::RgbImage::from_fn(800, 600, |x, y| {
            let n = ((x * 7919 + y * 104729) % 17) as u8;
            image::Rgb([
                ((x * 255 / 800) as u8).wrapping_add(n),
                ((y * 255 / 600) as u8).wrapping_add(n),
                (((x + y) % 256) as u8) ^ n,
            ])
        });
        let dynimg = DynamicImage::ImageRgb8(img.clone());
        let size_420 = encode_jpeg(&dynimg, 90, false).unwrap().len();
        let size_444 = encode_jpeg(&dynimg, 90, true).unwrap().len();
        assert!(size_420 < size_444, "前提：4:2:0 应比 4:4:4 小");
        let mut buf = Vec::new();
        let mut picked = false;
        for q in (70..=95u8).rev() {
            let mut b = Vec::new();
            let enc = jpeg_encoder::Encoder::new(&mut b, q);
            enc.encode(img.as_raw(), 800, 600, jpeg_encoder::ColorType::Rgb)
                .unwrap();
            if b.len() > size_420 && b.len() <= size_444 {
                buf = b;
                picked = true;
                break;
            }
        }
        assert!(picked, "没找到尺寸落在 (420={size_420}, 444={size_444}] 的 baseline 源图");
        fs::write(&src, &buf).unwrap();

        let mut s = Settings::default();
        s.format = OutFormat::Jpeg;
        s.conflict = Conflict::Suffix;
        s.out_dir = dir.display().to_string();
        s.mode = CompressMode::KeepDetail;

        let out = run(&src, &s).expect("应当成功");
        assert!(!out.kept, "退到 4:2:0 后应能真正压小，而不是沿用原文件");
        assert!(
            out.out_size < buf.len() as u64,
            "输出 {} 应小于原图 {}",
            out.out_size,
            buf.len()
        );
        assert!(
            out.note.as_deref().unwrap_or("").contains("4:2:0"),
            "提示语应说明改用了 4:2:0：{:?}",
            out.note
        );
    }

    /// 假扩展名回归：文件名是 .png、内容其实是 JPEG，「保持原格式」必须按真 JPEG 压，
    /// 不能把照片当 PNG 去无损重压/调色板量化（之前耗时数秒到十几秒还白干）
    #[test]
    fn fake_png_is_compressed_as_jpeg_by_magic() {
        let dir = scratch_dir();
        let src = dir.join("fake_wallpaper.png");
        let img = image::RgbImage::from_fn(640, 480, |x, y| {
            image::Rgb([(x * 255 / 640) as u8, (y * 255 / 480) as u8, 120])
        });
        let mut jpeg = Vec::new();
        let enc = jpeg_encoder::Encoder::new(&mut jpeg, 85);
        enc.encode(img.as_raw(), 640, 480, jpeg_encoder::ColorType::Rgb)
            .unwrap();
        fs::write(&src, &jpeg).unwrap();

        assert_eq!(
            resolve_format(&src, OutFormat::Keep).unwrap().0,
            Format::Jpeg,
            "魔数识别应认为这是 JPEG"
        );
        let mut s = Settings::default();
        s.format = OutFormat::Keep;
        s.mode = CompressMode::Smaller;
        s.quality = 70;
        s.out_dir = dir.display().to_string();
        s.conflict = Conflict::Suffix;
        let out = run(&src, &s).expect("假 PNG 应按 JPEG 成功压缩");
        assert_eq!(
            out.out_path.extension().unwrap().to_string_lossy(),
            "jpg",
            "输出扩展名应跟随真实格式"
        );
        let bytes = fs::read(&out.out_path).unwrap();
        assert_eq!(&bytes[..3], &[0xFF, 0xD8, 0xFF], "输出应是 JPEG 字节");
    }

    /// JPEG 无损重压开关：不降画质（像素逐字节一致），输出比原图小或标 kept
    #[test]
    fn jpeg_lossless_switch_keeps_pixels_identical() {
        let dir = scratch_dir();
        let src = dir.join("lossless_src.jpg");
        make_sample(&src, 640, 480);
        let original = fs::read(&src).unwrap();
        let orig_img = image::load_from_memory(&original).unwrap().to_rgb8();

        let mut s = Settings::default();
        s.format = OutFormat::Keep;
        s.mode = CompressMode::KeepDetail;
        s.jpeg_lossless = true;
        s.keep_exif = false;
        s.out_dir = dir.display().to_string();
        s.conflict = Conflict::Suffix;
        let out = run(&src, &s).expect("JPEG 无损重压应成功");
        assert_eq!(out.quality, 100);
        let bytes = fs::read(&out.out_path).unwrap();
        assert!(
            bytes.len() <= original.len(),
            "无损重压不应变大：{} -> {}",
            original.len(),
            bytes.len()
        );
        let out_img = image::load_from_memory(&bytes).unwrap().to_rgb8();
        assert_eq!(orig_img.as_raw(), out_img.as_raw(), "像素必须逐字节一致");
        assert!(
            out.note.as_deref().is_some_and(|n| n.contains("无损")),
            "提示语：{:?}",
            out.note
        );
    }

    /// 暂停期间改参数 + 改并发数：在途任务被打断回队，恢复后全部按新参数跑
    #[test]
    fn pool_pause_reconfigure_applies_new_settings_and_concurrency() {
        let dir = scratch_dir();
        let mut jobs = Vec::new();
        for i in 0..3usize {
            let src = dir.join(format!("pause_reconf_{i}.jpg"));
            make_sample(&src, 1600, 1200);
            let mut s = Settings::default();
            s.format = OutFormat::Keep;
            s.mode = CompressMode::Smaller;
            s.quality = 30;
            s.out_dir = dir.display().to_string();
            s.conflict = Conflict::Suffix;
            s.suffix = format!("_p{i}");
            jobs.push(Job {
                idx: i,
                seq: i + 1,
                src,
                settings: s,
            });
        }
        // 立即暂停：worker 刚起就被打断，任务放回队首
        let mut pool = Pool::spawn(jobs, 1, cpui::Waker::new(|| {}));
        pool.pause(true);
        std::thread::sleep(std::time::Duration::from_millis(80));
        for m in pool.drain() {
            assert!(
                !matches!(m, Msg::Done(..)),
                "暂停得足够早，不应有任务已完成"
            );
        }
        // 暂停中改质量与并发数：应有新参数生效、且 worker 数从 1 变 3
        let mut s = Settings::default();
        s.format = OutFormat::Keep;
        s.mode = CompressMode::Smaller;
        s.quality = 92;
        s.concurrency = 3;
        s.out_dir = dir.display().to_string();
        s.conflict = Conflict::Suffix;
        pool.reconfigure(s, 3);
        pool.pause(false);
        let mut done = Vec::new();
        let deadline = Instant::now() + std::time::Duration::from_secs(60);
        while done.len() < 3 && Instant::now() < deadline {
            for m in pool.drain() {
                match m {
                    Msg::Done(i, o) => done.push((i, o)),
                    Msg::Failed(i, e) => panic!("job {i} failed: {e}"),
                    _ => {}
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert_eq!(done.len(), 3, "恢复后三张都应完成");
        for (i, o) in done {
            assert_eq!(o.quality, 92, "job {i} 应按新质量 92 编码，实际 {}", o.quality);
            assert!(o.out_size > 0);
        }
    }
}
