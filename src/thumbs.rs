//! 后台图片预处理：读尺寸、读 EXIF 方向、生成缩略图。
//!
//! 为什么要有这个模块：几十上百张 6–10 MB 的相机照片，如果每张都在 UI 线程上
//! 全量解码再缩成缩略图，导入就是几十秒的假死。这里把解码全部扔到后台线程，
//! 主线程只做两件事：发任务、把回传的像素上传成纹理。
//!
//! 任务分两级，同一个 FIFO 队列（缩略图优先）：
//!
//! - `Meta`：只读文件头拿宽高 + EXIF 方向，几毫秒一张，导入时对所有图全量发一遍
//! - `Thumb`：只对可见行及其下方几行发，滚到哪补到哪
//!
//! **缩略图解码走「先降采样再出像素」，不再全图解码**：
//! - JPEG：`zune-jpeg` 的 DCT 降采样解码（1/8、1/4…）直接解到小尺寸，比全图解码快数倍、省几十 MB 内存
//! - PNG ：`png` 流式逐行解码，只留中心正方形 + 采样成 128px（不分配整张画布，大图省内存）
//! - BMP ：按头读 24/32 位无压缩位图，只 seek 需要的 128 行（4K/8K BMP 从几百 ms 降到几 ms）
//! - WebP：`libwebp` 缩放解码（`use_scaling`）直接解到小尺寸
//! - 其它（GIF / TIFF / ICO / 罕见位深 PNG / 调色板 BMP…）：回退到 `image` 通用解码
//!
//! 格式一律按**文件头魔数**识别，不信扩展名：壁纸站常见「.png」其实是 JPEG，
//! `image::open` 按扩展名会解码失败（之前缩略图一直转圈的根因）。

use std::collections::VecDeque;
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;

use cpui::Waker;

/// 缩略图取样边长（像素）。队列里画 38px，留三倍余量给高分屏
const THUMB_EDGE: u32 = 128;

/// JPEG / WebP 降采样后短边至少留这么多像素，裁成正方形再缩到 128 时不至于糊
const SAMPLE_MIN: u32 = 72;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// 只读文件头
    Meta,
    /// 解码 + 缩略
    Thumb,
}

struct Task {
    epoch: u64,
    idx: usize,
    path: PathBuf,
    kind: Kind,
}

/// 后台回传的一条结果
pub struct Msg {
    pub epoch: u64,
    pub idx: usize,
    pub kind: Kind,
    pub dims: Option<(u32, u32)>,
    /// (宽, 高, RGBA 字节)；缩略图任务解码失败时为 None
    pub pixels: Option<(u32, u32, Vec<u8>)>,
}

struct Queues {
    /// 高优先级：缩略图（用户正盯着看）；低优先级：只读文件头的元数据
    hi: VecDeque<Task>,
    lo: VecDeque<Task>,
}

impl Queues {
    /// 取下一个任务：缩略图优先，避免几百个 Meta 排在前面把首屏缩略图堵住
    fn pop(&mut self) -> Option<Task> {
        self.hi.pop_front().or_else(|| self.lo.pop_front())
    }
}

struct Shared {
    q: Mutex<Queues>,
    cv: Condvar,
}

pub struct Worker {
    shared: Arc<Shared>,
}

impl Worker {
    /// 起 N 个后台线程。N 取 min(4, 核数)：G4560 这类 2 核 4 线程给满 4 个
    pub fn new(waker: Waker) -> (Self, Receiver<Msg>) {
        let (tx, rx) = channel::<Msg>();
        let shared = Arc::new(Shared {
            q: Mutex::new(Queues {
                hi: VecDeque::new(),
                lo: VecDeque::new(),
            }),
            cv: Condvar::new(),
        });

        let n = thread::available_parallelism()
            .map(|x| x.get())
            .unwrap_or(2)
            .clamp(1, 4);

        for _ in 0..n {
            let shared = shared.clone();
            let tx: Sender<Msg> = tx.clone();
            let waker = waker.clone();
            thread::spawn(move || loop {
                let task = {
                    let mut q = shared.q.lock().unwrap();
                    loop {
                        if let Some(t) = q.pop() {
                            break t;
                        }
                        q = shared.cv.wait(q).unwrap();
                    }
                };

                let msg = run_task(task);
                if tx.send(msg).is_err() {
                    break;
                }
                // 后台线程算完喊一嗓子，界面才不会等到下一次输入才刷新
                waker.wake();
            });
        }

        (Self { shared }, rx)
    }

    pub fn push(&self, epoch: u64, idx: usize, path: &Path, kind: Kind) {
        let task = Task {
            epoch,
            idx,
            path: path.to_path_buf(),
            kind,
        };
        {
            let mut q = self.shared.q.lock().unwrap();
            match kind {
                Kind::Thumb => q.hi.push_back(task),
                Kind::Meta => q.lo.push_back(task),
            }
        }
        self.shared.cv.notify_one();
    }

    /// 清空待办（用户清空队列时，前面排的几十个任务没意义了）
    pub fn clear(&self) {
        let mut q = self.shared.q.lock().unwrap();
        q.hi.clear();
        q.lo.clear();
    }
}

fn run_task(t: Task) -> Msg {
    // 尺寸只需要 Meta 读一次；缩略图任务别再开一遍文件头
    let dims = if t.kind == Kind::Meta {
        read_dims(&t.path)
    } else {
        None
    };
    let pixels = if t.kind == Kind::Thumb {
        make_thumb(&t.path)
    } else {
        None
    };
    Msg {
        epoch: t.epoch,
        idx: t.idx,
        kind: t.kind,
        dims,
        pixels,
    }
}

/// 按**文件头魔数**识别格式再打开，别信扩展名
fn open_guessed(path: &Path) -> Option<image::ImageReader<std::io::BufReader<std::fs::File>>> {
    image::ImageReader::open(path)
        .ok()?
        .with_guessed_format()
        .ok()
}

/// 只读文件头：像素尺寸 + EXIF 方向换算后的显示尺寸
fn read_dims(path: &Path) -> Option<(u32, u32)> {
    let (w, h) = open_guessed(path)?.into_dimensions().ok()?;
    Some(orient_dims(path, w, h))
}

// ---------------------------------------------------------------- 魔数

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind0 {
    Jpeg,
    Png,
    Webp,
    Bmp,
    Avif,
    Other,
}

fn sniff(path: &Path) -> Option<Kind0> {
    let mut f = File::open(path).ok()?;
    let mut b = [0u8; 16];
    let n = f.read(&mut b).ok()?;
    let s = &b[..n];
    if s.len() >= 3 && s[0] == 0xFF && s[1] == 0xD8 && s[2] == 0xFF {
        Some(Kind0::Jpeg)
    } else if s.len() >= 8 && s[..8] == [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A] {
        Some(Kind0::Png)
    } else if s.len() >= 12 && &s[..4] == b"RIFF" && &s[8..12] == b"WEBP" {
        Some(Kind0::Webp)
    } else if s.len() >= 2 && &s[..2] == b"BM" {
        Some(Kind0::Bmp)
    } else if crate::avif::is_avif(s) {
        Some(Kind0::Avif)
    } else {
        Some(Kind0::Other)
    }
}

// ---------------------------------------------------------------- 缩略图入口

fn make_thumb(path: &Path) -> Option<(u32, u32, Vec<u8>)> {
    match sniff(path)? {
        Kind0::Jpeg => thumb_jpeg(path).or_else(|| thumb_generic(path)),
        Kind0::Png => thumb_png(path).or_else(|| thumb_generic(path)),
        Kind0::Bmp => thumb_bmp(path).or_else(|| thumb_generic(path)),
        Kind0::Webp => thumb_webp(path).or_else(|| thumb_generic(path)),
        Kind0::Avif => thumb_avif(path).or_else(|| thumb_generic(path)),
        Kind0::Other => thumb_generic(path),
    }
}

/// 通用回退：整图解码 + `thumbnail`（GIF / TIFF / ICO / 罕见 PNG、BMP 等）
fn thumb_generic(path: &Path) -> Option<(u32, u32, Vec<u8>)> {
    let img = open_guessed(path)?.decode().ok()?;
    let img = downscale_to_thumb(img);
    finish_square(&img)
}

/// 把任意尺寸的图先缩到短边附近（JPEG / WebP / AVIF 已在解码阶段降采样，这里只兜底）
fn downscale_to_thumb(mut img: image::DynamicImage) -> image::DynamicImage {
    use image::GenericImageView;
    let (w, h) = img.dimensions();
    if w == 0 || h == 0 {
        return img;
    }
    let short = w.min(h);
    if short > THUMB_EDGE * 3 {
        let f = (THUMB_EDGE * 2) as f32 / short as f32;
        let tw = ((w as f32 * f).round() as u32).max(1);
        let th = ((h as f32 * f).round() as u32).max(1);
        img = img.thumbnail(tw, th);
    }
    img
}

/// 中心正方形裁剪 → 缩到 128×128 → 圆角烤进 alpha
fn finish_square(img: &image::DynamicImage) -> Option<(u32, u32, Vec<u8>)> {
    use image::GenericImageView;
    let (w, h) = img.dimensions();
    if w == 0 || h == 0 {
        return None;
    }
    let side = w.min(h);
    let x0 = (w - side) / 2;
    let y0 = (h - side) / 2;
    let sub = img.crop_imm(x0, y0, side, side).to_rgba8();
    let resized = if side == THUMB_EDGE {
        sub
    } else {
        image::imageops::resize(
            &sub,
            THUMB_EDGE,
            THUMB_EDGE,
            image::imageops::FilterType::Triangle,
        )
    };
    Some(rounded_square(resized.into_raw()))
}

/// 给 128×128 RGBA 烤抗锯齿圆角 alpha（界面按 cover 贴进 38px 圆角方块）
fn rounded_square(mut px: Vec<u8>) -> (u32, u32, Vec<u8>) {
    let side = THUMB_EDGE;
    let radius = (side as f32) * 0.14;
    for yy in 0..side {
        for xx in 0..side {
            let dst = ((yy * side + xx) * 4) as usize;
            let fx = xx as f32 + 0.5;
            let fy = yy as f32 + 0.5;
            let cx = fx.clamp(radius, side as f32 - radius);
            let cy = fy.clamp(radius, side as f32 - radius);
            let d = ((fx - cx).powi(2) + (fy - cy).powi(2)).sqrt();
            let cov = (radius - d + 0.5).clamp(0.0, 1.0);
            px[dst + 3] = (px[dst + 3] as f32 * cov).round() as u8;
        }
    }
    (side, side, px)
}

/// 把一块 RGBA 小图（已按短边采样成近正方形）裁中心正方形并缩放
fn finish_from_rgba(w: u32, h: u32, raw: Vec<u8>) -> Option<(u32, u32, Vec<u8>)> {
    if w == 0 || h == 0 || raw.len() != (w as usize * h as usize * 4) {
        return None;
    }
    let img = image::RgbaImage::from_raw(w, h, raw)?;
    finish_square(&image::DynamicImage::ImageRgba8(img))
}

// ---------------------------------------------------------------- JPEG（DCT 降采样）

fn thumb_jpeg(path: &Path) -> Option<(u32, u32, Vec<u8>)> {
    use zune_jpeg::zune_core::bytestream::ZCursor;
    use zune_jpeg::zune_core::colorspace::ColorSpace;
    use zune_jpeg::zune_core::options::DecoderOptions;
    use zune_jpeg::{JpegDecoder, JpegScale};

    let bytes = std::fs::read(path).ok()?;
    let opts = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::RGBA);
    let mut dec = JpegDecoder::new_with_options(ZCursor::new(&bytes), opts);
    dec.decode_headers().ok()?;
    let (w, h) = {
        let info = dec.info()?;
        (info.width as u32, info.height as u32)
    };
    if w == 0 || h == 0 {
        return None;
    }
    let min_side = w.min(h);
    let candidates: [(JpegScale, u32); 7] = [
        (JpegScale::Eighth, 1),
        (JpegScale::Quarter, 2),
        (JpegScale::ThreeEighths, 3),
        (JpegScale::Half, 4),
        (JpegScale::FiveEighths, 5),
        (JpegScale::ThreeQuarters, 6),
        (JpegScale::SevenEighths, 7),
    ];
    // 取「短边降采样后仍 ≥ SAMPLE_MIN」的最小档位：缩略图只需要 128px，够用就少解
    let mut scale: Option<JpegScale> = None;
    for (sc, n) in candidates {
        let m = (min_side as f32 * n as f32 / 8.0).ceil() as u32;
        if m >= SAMPLE_MIN {
            scale = Some(sc);
            break;
        }
    }
    let (raw, ow, oh) = if let Some(sc) = scale {
        let (sw, sh) = dec.scaled_dimensions(sc)?;
        let mut out = vec![0u8; sw * sh * 4];
        dec.decode_scaled_into(sc, &mut out).ok()?;
        (out, sw as u32, sh as u32)
    } else {
        let mut out = vec![0u8; w as usize * h as usize * 4];
        dec.decode_into(&mut out).ok()?;
        (out, w, h)
    };
    // 方向：zune-jpeg 不自动转，按 EXIF 把小图转正（小图旋转几乎不花时间）
    let img = image::RgbaImage::from_raw(ow, oh, raw)?;
    let mut di = image::DynamicImage::ImageRgba8(img);
    let orientation = orientation_of_bytes(&bytes);
    if orientation != image::metadata::Orientation::NoTransforms {
        di.apply_orientation(orientation);
    }
    finish_square(&di)
}

fn orientation_of_bytes(bytes: &[u8]) -> image::metadata::Orientation {
    use image::ImageDecoder;
    image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()
        .and_then(|r| r.into_decoder().ok())
        .and_then(|mut d| d.orientation().ok())
        .unwrap_or(image::metadata::Orientation::NoTransforms)
}

// ---------------------------------------------------------------- PNG（逐行流式）

fn thumb_png(path: &Path) -> Option<(u32, u32, Vec<u8>)> {
    use png::{ColorType, Transformations};

    let file = File::open(path).ok()?;
    let mut dec = png::Decoder::new(BufReader::new(file));
    // 调色板 / tRNS / 低灰度展开成 8-bit RGB(A)，16-bit 砍到 8-bit
    dec.set_transformations(Transformations::EXPAND | Transformations::STRIP_16);
    let mut reader = dec.read_info().ok()?;
    let (w, h, interlaced) = {
        let info = reader.info();
        (info.width, info.height, info.interlaced)
    };
    if w == 0 || h == 0 || interlaced {
        return None;
    }
    let (ct, _depth) = reader.output_color_type();
    let channels: usize = match ct {
        ColorType::Grayscale => 1,
        ColorType::GrayscaleAlpha => 2,
        ColorType::Rgb => 3,
        ColorType::Rgba => 4,
        // EXPAND 之后不应再出现索引色；出现了就回退通用路径
        ColorType::Indexed => return None,
    };

    let side = w.min(h);
    let x0 = (w - side) / 2;
    let y0 = (h - side) / 2;
    let edge = THUMB_EDGE;
    let mut out = vec![0u8; (edge * edge * 4) as usize];
    let mut sample_x = [0u32; THUMB_EDGE as usize];
    for ox in 0..edge {
        sample_x[ox as usize] =
            x0 + ((ox as u64 * 2 + 1) * side as u64 / (edge as u64 * 2)) as u32;
    }
    let mut needed_y = [0u32; THUMB_EDGE as usize];
    for oy in 0..edge {
        needed_y[oy as usize] =
            y0 + ((oy as u64 * 2 + 1) * side as u64 / (edge as u64 * 2)) as u32;
    }
    let last_y = *needed_y.last().unwrap_or(&0);

    let mut next_oy = 0usize;
    let mut y = 0u32;
    while y <= last_y {
        let row = match reader.next_row() {
            Ok(Some(r)) => r,
            _ => return None,
        };
        // 小图（边长 < 128）时相邻输出行会映射到同一源行，这里一次填满所有命中行
        while next_oy < edge as usize && y == needed_y[next_oy] {
            let data = row.data();
            let oy = next_oy as u32;
            for ox in 0..edge {
                let sx = sample_x[ox as usize] as usize;
                let i = sx * channels;
                if i + channels > data.len() {
                    return None;
                }
                let (r, g, b, a) = match channels {
                    1 => {
                        let g = data[i];
                        (g, g, g, 255)
                    }
                    2 => {
                        let g = data[i];
                        (g, g, g, data[i + 1])
                    }
                    3 => (data[i], data[i + 1], data[i + 2], 255),
                    _ => (data[i], data[i + 1], data[i + 2], data[i + 3]),
                };
                let o = ((oy * edge + ox) * 4) as usize;
                out[o] = r;
                out[o + 1] = g;
                out[o + 2] = b;
                out[o + 3] = a;
            }
            next_oy += 1;
        }
        y += 1;
    }
    Some(rounded_square(out))
}

// ---------------------------------------------------------------- BMP（只读需要的行）

fn thumb_bmp(path: &Path) -> Option<(u32, u32, Vec<u8>)> {
    let mut f = File::open(path).ok()?;
    let mut hdr = [0u8; 54];
    f.read_exact(&mut hdr).ok()?;
    if &hdr[..2] != b"BM" {
        return None;
    }
    let pixel_off = u32::from_le_bytes(hdr[10..14].try_into().ok()?) as u64;
    let dib = u32::from_le_bytes(hdr[14..18].try_into().ok()?);
    if dib < 40 {
        return None;
    }
    let w = i32::from_le_bytes(hdr[18..22].try_into().ok()?);
    let h_raw = i32::from_le_bytes(hdr[22..26].try_into().ok()?);
    let planes = u16::from_le_bytes(hdr[26..28].try_into().ok()?);
    let bpp = u16::from_le_bytes(hdr[28..30].try_into().ok()?);
    let compression = u32::from_le_bytes(hdr[30..34].try_into().ok()?);
    if planes != 1 || w <= 0 || h_raw == 0 || compression != 0 || !(bpp == 24 || bpp == 32) {
        return None;
    }
    let width = w as u32;
    let height = h_raw.unsigned_abs();
    let top_down = h_raw < 0;
    let bytes_pp = (bpp / 8) as u32;
    let stride = (width * bpp as u32 + 31) / 32 * 4;
    let side = width.min(height);
    let x0 = (width - side) / 2;
    let y0 = (height - side) / 2;
    let edge = THUMB_EDGE;
    let mut out = vec![0u8; (edge * edge * 4) as usize];
    let mut row = vec![0u8; stride as usize];
    for oy in 0..edge {
        let osy = ((oy as u64 * 2 + 1) * side as u64 / (edge as u64 * 2)) as u32;
        let sy = y0 + osy;
        let file_row = if top_down { sy } else { height - 1 - sy };
        f.seek(SeekFrom::Start(pixel_off + file_row as u64 * stride as u64))
            .ok()?;
        f.read_exact(&mut row).ok()?;
        for ox in 0..edge {
            let osx = ((ox as u64 * 2 + 1) * side as u64 / (edge as u64 * 2)) as u32;
            let sx = (x0 + osx) as usize;
            let i = sx * bytes_pp as usize;
            let (b, g, r) = (row[i], row[i + 1], row[i + 2]);
            let o = ((oy * edge + ox) * 4) as usize;
            out[o] = r;
            out[o + 1] = g;
            out[o + 2] = b;
            out[o + 3] = 255;
        }
    }
    Some(rounded_square(out))
}

// ---------------------------------------------------------------- WebP（libwebp 缩放解码）

fn thumb_webp(path: &Path) -> Option<(u32, u32, Vec<u8>)> {
    use libwebp_sys::*;
    let bytes = std::fs::read(path).ok()?;
    unsafe {
        let mut cfg: WebPDecoderConfig = std::mem::zeroed();
        if WebPInitDecoderConfig(&mut cfg) == 0 {
            return None;
        }
        if WebPGetFeatures(bytes.as_ptr(), bytes.len(), &mut cfg.input) != VP8_STATUS_OK {
            return None;
        }
        let (w, h) = (cfg.input.width, cfg.input.height);
        if w <= 0 || h <= 0 {
            return None;
        }
        let (wu, hu) = (w as u32, h as u32);
        let min_side = wu.min(hu);
        let target_min = THUMB_EDGE * 2;
        if min_side > target_min {
            let f = target_min as f32 / min_side as f32;
            let sw = ((wu as f32 * f).round() as u32).max(1);
            let sh = ((hu as f32 * f).round() as u32).max(1);
            cfg.options.use_scaling = 1;
            cfg.options.scaled_width = sw as i32;
            cfg.options.scaled_height = sh as i32;
        }
        cfg.output.colorspace = MODE_RGBA;
        let status = WebPDecode(bytes.as_ptr(), bytes.len(), &mut cfg);
        if status != VP8_STATUS_OK {
            return None;
        }
        let ow = cfg.output.width as u32;
        let oh = cfg.output.height as u32;
        let stride = cfg.output.u.RGBA.stride.max(0) as usize;
        let ptr = cfg.output.u.RGBA.rgba;
        if ptr.is_null() || ow == 0 || oh == 0 {
            WebPFreeDecBuffer(&mut cfg.output);
            return None;
        }
        let mut raw = vec![0u8; (ow as usize) * (oh as usize) * 4];
        for y in 0..oh as usize {
            let src_row = ptr.add(y * stride);
            let dst = &mut raw[y * ow as usize * 4..(y + 1) * ow as usize * 4];
            std::ptr::copy_nonoverlapping(src_row, dst.as_mut_ptr(), dst.len());
        }
        WebPFreeDecBuffer(&mut cfg.output);
        finish_from_rgba(ow, oh, raw)
    }
}

// ---------------------------------------------------------------- AVIF

fn thumb_avif(path: &Path) -> Option<(u32, u32, Vec<u8>)> {
    let bytes = std::fs::read(path).ok()?;
    let (w, h, rgba) = crate::avif::decode_rgba(&bytes).ok()?;
    let img = image::RgbaImage::from_raw(w, h, rgba)?;
    let di = downscale_to_thumb(image::DynamicImage::ImageRgba8(img));
    finish_square(&di)
}

/// 读 EXIF 方向后换算成显示用的宽高（竖拍照片会交换宽高）
pub fn orient_dims(path: &Path, w: u32, h: u32) -> (u32, u32) {
    use image::ImageDecoder;

    let swapped = image::ImageReader::open(path)
        .ok()
        .and_then(|r| r.with_guessed_format().ok())
        .and_then(|r| r.into_decoder().ok())
        .and_then(|mut d| d.orientation().ok())
        .map(|o| {
            matches!(
                o,
                image::metadata::Orientation::Rotate90
                    | image::metadata::Orientation::Rotate270
                    | image::metadata::Orientation::Rotate90FlipH
                    | image::metadata::Orientation::Rotate270FlipH
            )
        })
        .unwrap_or(false);

    if swapped {
        (h, w)
    } else {
        (w, h)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch() -> PathBuf {
        let dir = std::env::temp_dir().join("sprypic_thumb_selftest");
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn sample_rgb(w: u32, h: u32) -> image::RgbImage {
        image::RgbImage::from_fn(w, h, |x, y| {
            image::Rgb([(x * 255 / w.max(1)) as u8, (y * 255 / h.max(1)) as u8, 96])
        })
    }

    /// 回归：扩展名是 .png、内容其实是 JPEG 的图片，读尺寸和缩略图都要成功
    #[test]
    fn thumb_uses_magic_bytes_not_extension() {
        let dir = scratch();
        let path = dir.join("【测试】名字是 png 实际是 jpeg.png");
        let img = sample_rgb(160, 96);
        let mut jpeg = Vec::new();
        let enc = jpeg_encoder::Encoder::new(&mut jpeg, 80);
        enc.encode(img.as_raw(), 160, 96, jpeg_encoder::ColorType::Rgb)
            .unwrap();
        std::fs::write(&path, &jpeg).unwrap();

        assert_eq!(read_dims(&path), Some((160, 96)));
        let (w, h, px) = make_thumb(&path).expect("缩略图应能从 JPEG 魔数解码");
        assert_eq!((w, h), (THUMB_EDGE, THUMB_EDGE));
        assert_eq!(px.len(), (w * h * 4) as usize);
        let bad = dir.join("broken.png");
        std::fs::write(&bad, b"not an image at all").unwrap();
        assert!(make_thumb(&bad).is_none());
        assert!(read_dims(&bad).is_none());
    }

    /// 性能自查（手动跑）：
    /// `cargo test --release bench_large_thumbs -- --ignored --nocapture`
    /// 对比旧实现（全图解码 + thumbnail）与新降采样路径在大图上的耗时。
    #[test]
    #[ignore]
    fn bench_large_thumbs() {
        use std::time::Instant;
        let dir = scratch();
        let img = image::RgbImage::from_fn(4000, 3000, |x, y| {
            let n = ((x * 7 + y * 13) % 23) as u8;
            image::Rgb([
                (x * 255 / 4000) as u8 ^ n,
                (y * 255 / 3000) as u8,
                (((x + y) / 7) % 256) as u8,
            ])
        });
        let jpg = dir.join("bench_big.jpg");
        img.save(&jpg).unwrap();
        let bmp = dir.join("bench_big.bmp");
        img.save_with_format(&bmp, image::ImageFormat::Bmp).unwrap();
        let png = dir.join("bench_big.png");
        img.save(&png).unwrap();
        let webp = dir.join("bench_big.webp");
        img.save(&webp).unwrap();
        let mut files: Vec<(String, PathBuf)> = vec![
            (String::from("jpeg"), jpg),
            (String::from("png"), png),
            (String::from("bmp"), bmp),
            (String::from("webp"), webp),
        ];
        if let Ok(list) = std::env::var("SPRYPIC_THUMB_BENCH") {
            for (i, f) in list.split(';').filter(|s| !s.is_empty()).enumerate() {
                files.push((format!("real{i}"), PathBuf::from(f)));
            }
        }
        for (name, path) in files {
            let t0 = Instant::now();
            let old = thumb_generic(&path);
            let old_ms = t0.elapsed().as_millis();
            let t1 = Instant::now();
            let new = make_thumb(&path);
            let new_ms = t1.elapsed().as_millis();
            let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
            println!(
                "thumb bench {name:<6} {:>7.1}MB old(generic)={old_ms:>5}ms ok={}  new={new_ms:>4}ms ok={}",
                size as f64 / 1048576.0,
                old.is_some(),
                new.is_some()
            );
        }
    }

    /// 大图各条快速路径都要得到 128×128 RGBA，且颜色大致对得上
    #[test]
    fn fast_thumb_paths_for_jpeg_png_bmp_webp() {
        let dir = scratch();
        let img = sample_rgb(1200, 800);
        let jpg = dir.join("big.jpg");
        img.save(&jpg).unwrap();
        let png = dir.join("big.png");
        img.save(&png).unwrap();
        let bmp = dir.join("big.bmp");
        img.save_with_format(&bmp, image::ImageFormat::Bmp).unwrap();
        let webp = dir.join("big.webp");
        img.save(&webp).unwrap();
        // 小图（边长 < 128）走 PNG 采样时，相邻输出行映射同一源行也要全部填上
        let small = sample_rgb(40, 30);
        let small_png = dir.join("small.png");
        small.save(&small_png).unwrap();
        let (sw, sh, spx) = make_thumb(&small_png).expect("小 PNG 缩略图");
        assert_eq!((sw, sh), (THUMB_EDGE, THUMB_EDGE));
        assert!(spx[(64 * 128 + 64) * 4 + 3] == 255, "小图中心应不透明");

        for p in [&jpg, &png, &bmp, &webp] {
            let (w, h, px) = make_thumb(p).unwrap_or_else(|| panic!("{p:?} 缩略图失败"));
            assert_eq!((w, h), (THUMB_EDGE, THUMB_EDGE), "{p:?}");
            let mid = ((h / 2 * w + w / 2) * 4) as usize;
            assert_eq!(px[mid + 3], 255, "{p:?} 中心 alpha");
            assert!(px[mid] > 60, "{p:?} 中心像素不该全黑");
            assert!(px[3] < 128, "{p:?} 左上角圆角应压透明");
        }
    }
}
