//! 预览区：`custom_area` + `App::paint` 的对比视图（左：原图，右：压缩结果 / 水印预览）。
//!
//! - 解码在后台线程完成：原图、结果、水印预览各一条 latest-wins 的槽位（新任务覆盖旧任务，
//!   过期结果按代号丢弃），快速切图不会排队；JPEG 走 zune-jpeg 的降采样 IDCT，只解到
//!   预览所需尺寸附近，比全量解码快数倍；
//! - 解码结果按「路径 + 大小 + 修改时间」缓存（LRU，限制数量与内存），切回看过的图秒显；
//! - 换图 / 换结果时保留旧图层直到新图解码完成，不再整块闪「解码中…」；
//! - 水印开着且没有真实输出时，后台用当前原图预览 + 水印参数生成「水印预览」层，改水印
//!   参数实时重算（旧层保留到新层回来，不闪不排队）；
//! - 交互（滚轮锚点缩放、放大后拖拽平移、未放大时拖分割线、双击复位）在 `ui()` 里更新状态，
//!   按内容快照 bump `revision`；`paint()` 只按当前状态确定性作画；
//! - 缩小显示时按目标物理像素做一次定点双线性并缓存；连续缩放过程中不重采样（最近邻直绘），
//!   停手后补一帧精确重采样（策略与 spike 模块 A 的实测结论一致）。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use cpui::{
    Bitmap, Color, CursorIcon, Font, FontWeight, Frame, Rect, Sizing, Stroke, StrokeStyle, Theme,
    Ui, Waker,
};

use crate::i18n::{t, tf};
use crate::model::{human_size, Settings};

/// 预览区在 `App::paint` 里的 tag。
pub const TAG: u32 = 0x5350_5631;

const MAX_EDGE: u32 = 1600;
/// 屏幕需求像素超过基础预览层这个比例时，按需解码 1:1 细节层
const DETAIL_TRIGGER: f32 = 0.92;
/// 细节层允许全量解码的像素上限（4K ≈ 8.3 MP、8K ≈ 33.2 MP 都能到真实 1:1）
const DETAIL_MAX_PIXELS: u64 = 36_000_000;
/// 超过上限的超大图，细节层封顶到这条长边（仍远高于 1600 基础层）
const DETAIL_CAP_EDGE: u32 = 4096;
const FIT_PAD: f32 = 24.0;
const RADIUS: f32 = 12.0;
const ZOOM_MIN: f32 = 1.0;
const WHEEL_K: f32 = 0.0018;
const DRAG_THRESHOLD: f32 = 4.0;
const DOUBLE_CLICK_MS: u64 = 400;
const DOUBLE_CLICK_DIST: f32 = 6.0;
/// 中间圆形手柄的命中半径（手柄白盘半径 18，命中范围略放宽）
const HANDLE_HIT: f32 = 22.0;

/// 预览缓存上限：张数与估算内存取先到者
const CACHE_MAX_ITEMS: usize = 14;
const CACHE_MAX_BYTES: usize = 128 * 1024 * 1024;

// ───────────────────────── 后台解码 ─────────────────────────

/// 一张解码好的预览图（原图 / 压缩结果 / 水印预览共用）。
struct Content {
    bitmap: Bitmap,
    /// bitmap 的实际像素尺寸（基础层 ≤ MAX_EDGE，细节层为全分辨率或封顶尺寸）
    preview_dims: (u32, u32),
    /// 原文件（方向纠正后）的完整像素尺寸，用于真实缩放比例与 1:1 判定
    full_dims: (u32, u32),
    bytes: u64,
    opaque: bool,
    /// 非不透明源：预乘 alpha 的 RGBA，供重采样走整数快路径
    premul: Option<Vec<u8>>,
    /// 来源文件路径（水印预览沿用原图路径）
    path: PathBuf,
}

impl Content {
    /// 是否已经是原图完整分辨率（小图或已加载/封顶的细节层可能为 true）
    fn is_full(&self) -> bool {
        self.preview_dims == self.full_dims
    }

    fn estimated_bytes(&self) -> usize {
        let (w, h) = self.preview_dims;
        let base = (w as usize).saturating_mul(h as usize).saturating_mul(4);
        if self.premul.is_some() { base * 2 } else { base }
    }
}

/// 把解码出来的 RGBA 按嵌入 ICC 转到 sRGB 显示空间；不改变 alpha 语义。
fn apply_preview_icc(mut rgba: Vec<u8>, w: u32, icc: Option<&crate::icc::Icc>) -> Vec<u8> {
    if let Some(profile) = icc {
        // 失败时 to_srgb_rgba 不改动原像素，页面照常显示原值
        let _ = profile.to_srgb_rgba(&mut rgba, w.max(1) as usize);
    }
    rgba
}

/// 缩小显示时的预缩放缓存（键：目标物理尺寸）。
struct Scaled {
    w: u32,
    h: u32,
    rgba: Vec<u8>,
}

/// 一张图层（原图或压缩结果）及其缩放缓存。
struct Layer {
    content: Arc<Content>,
    scaled: Option<Scaled>,
    /// 上一帧的 (目标物理宽, 目标物理高)，用来判断是否正在连续缩放
    last_target: Option<(u32, u32)>,
    /// 本帧走了「缩放中」快速路径，需要补一帧精确重采样
    need_refine: bool,
}

impl Layer {
    fn new(content: Arc<Content>) -> Self {
        Self {
            content,
            scaled: None,
            last_target: None,
            need_refine: false,
        }
    }

    /// 按目标物理像素准备缩放缓存；返回 true 表示这一帧只画了最近邻、还需要补一帧精确重采样。
    fn prepare(&mut self, img: Rect, scale: f32) -> bool {
        let tw = (img.w * scale).round().max(1.0) as u32;
        let th = (img.h * scale).round().max(1.0) as u32;
        let (bw, bh) = self.content.preview_dims;
        let key = (tw, th);
        let moving = self.last_target.is_some() && self.last_target != Some(key);
        self.last_target = Some(key);
        if tw >= bw && th >= bh {
            self.scaled = None;
            self.need_refine = false;
            return false;
        }
        if moving {
            self.need_refine = true;
            return true;
        }
        let need = self.need_refine
            || self
                .scaled
                .as_ref()
                .map_or(true, |s| s.w != tw || s.h != th);
        if need {
            let src = if self.content.opaque {
                self.content.bitmap.rgba()
            } else {
                self.content
                    .premul
                    .as_deref()
                    .unwrap_or(self.content.bitmap.rgba())
            };
            let rgba = resample_bilinear(src, bw, bh, tw, th, self.content.opaque);
            self.scaled = Some(Scaled { w: tw, h: th, rgba });
        }
        self.need_refine = false;
        false
    }
}

/// 后台回传消息。
enum MsgKind {
    Before(Option<PathBuf>, Result<Arc<Content>, String>),
    After(Option<PathBuf>, Result<Arc<Content>, String>),
    Wm(Arc<Content>),
    BeforeDetail(Option<PathBuf>, Result<Arc<Content>, String>),
    AfterDetail(Option<PathBuf>, Result<Arc<Content>, String>),
    WmDetail(Arc<Content>),
}

struct Msg {
    serial: u64,
    kind: MsgKind,
}

/// 单槽位（latest-wins）：新任务直接覆盖还没开工的旧任务。
struct Slot<J> {
    inner: Mutex<Option<(u64, J)>>,
    cv: Condvar,
}

impl<J> Slot<J> {
    fn new() -> Self {
        Self {
            inner: Mutex::new(None),
            cv: Condvar::new(),
        }
    }

    fn submit(&self, serial: u64, job: J) {
        if let Ok(mut g) = self.inner.lock() {
            *g = Some((serial, job));
        }
        self.cv.notify_one();
    }

    /// 丢掉还没开工的任务（在途任务靠 serial 丢弃）。
    fn cancel(&self) {
        if let Ok(mut g) = self.inner.lock() {
            *g = None;
        }
    }
}

struct WmJob {
    base: Arc<Content>,
    settings: Settings,
    stem: String,
}

fn spawn_slot_worker<J>(
    name: &str,
    slot: Arc<Slot<J>>,
    waker: Arc<Mutex<Option<Waker>>>,
    tx: Sender<Msg>,
    work: impl Fn(J) -> MsgKind + Send + 'static,
) where
    J: Send + 'static,
{
    let _ = std::thread::Builder::new()
        .name(name.into())
        .spawn(move || loop {
            let (serial, job) = {
                let mut g = match slot.inner.lock() {
                    Ok(g) => g,
                    Err(_) => break,
                };
                loop {
                    if let Some(j) = g.take() {
                        break j;
                    }
                    g = match slot.cv.wait(g) {
                        Ok(g) => g,
                        Err(_) => return,
                    };
                }
            };
            let kind = work(job);
            if tx.send(Msg { serial, kind }).is_err() {
                break;
            }
            let w = waker.lock().ok().and_then(|g| g.clone());
            if let Some(w) = w {
                w.wake();
            }
        });
}

/// 获取 EXIF 方向 + 源尺寸 + 格式（只解文件头，不解像素）。
fn probe_image(bytes: &[u8]) -> Result<(image::ImageFormat, (u32, u32), image::metadata::Orientation), String> {
    use image::ImageDecoder;
    let reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|e| tf("无法识别格式：{}", &[&e]))?;
    let fmt = reader
        .format()
        .ok_or_else(|| String::from(t("无法识别格式")))?;
    let mut decoder = reader
        .into_decoder()
        .map_err(|e| tf("解码失败：{}", &[&e]))?;
    let dims = decoder.dimensions();
    let orientation = decoder
        .orientation()
        .unwrap_or(image::metadata::Orientation::NoTransforms);
    Ok((fmt, dims, orientation))
}

fn load_preview(path: &PathBuf) -> Result<Arc<Content>, String> {
    let bytes = std::fs::read(path).map_err(|e| tf("读取失败：{}", &[&e]))?;
    let nbytes = bytes.len() as u64;
    let icc = crate::icc::Icc::from_bytes(&bytes);
    // AVIF（压缩输出结果）：image crate 不带 AV1 解码器，走 avif-decode（rav1d）
    if crate::avif::is_avif(&bytes) {
        let (w, h, rgba) = crate::avif::decode_rgba(&bytes)?;
        let full = (w, h);
        let maxe = w.max(h);
        let (raw, pw, ph) = if maxe > MAX_EDGE {
            let di = image::DynamicImage::ImageRgba8(
                image::RgbaImage::from_raw(w, h, rgba)
                    .ok_or_else(|| String::from(t("AVIF 解码结果尺寸不匹配")))?,
            );
            let th = di.thumbnail(MAX_EDGE, MAX_EDGE).into_rgba8();
            let (nw, nh) = th.dimensions();
            (th.into_raw(), nw, nh)
        } else {
            (rgba, w, h)
        };
        return Ok(Arc::new(content_from_rgba(
            raw,
            pw,
            ph,
            full,
            nbytes,
            path.clone(),
            None,
            icc.as_ref(),
        )?));
    }
    let (fmt, _dims, orientation) = probe_image(&bytes)?;

    // JPEG 走降采样 IDCT：只解预览需要的大小；失败再退回通用路径
    if fmt == image::ImageFormat::Jpeg {
        if let Ok(c) = decode_jpeg_preview(&bytes, path, nbytes, orientation, icc.as_ref()) {
            return Ok(Arc::new(c));
        }
    }
    let _ = orientation;
    let c = decode_generic(&bytes, path, nbytes, icc.as_ref())?;
    Ok(Arc::new(c))
}

/// 选 JPEG DCT 降采样档位：长边尽量落到 target 附近；原图比 target 小则全量解。
fn pick_jpeg_scale(maxe: u32, target: u32) -> Option<zune_jpeg::JpegScale> {
    use zune_jpeg::JpegScale;
    if maxe <= target {
        return None;
    }
    let candidates: [(JpegScale, u32); 7] = [
        (JpegScale::Eighth, 1),
        (JpegScale::Quarter, 2),
        (JpegScale::ThreeEighths, 3),
        (JpegScale::Half, 4),
        (JpegScale::FiveEighths, 5),
        (JpegScale::ThreeQuarters, 6),
        (JpegScale::SevenEighths, 7),
    ];
    let mut below: Option<JpegScale> = None;
    let mut above: Option<JpegScale> = None;
    for (sc, n) in candidates {
        let m = (maxe as f32 * n as f32 / 8.0).ceil() as u32;
        if m <= target {
            below = Some(sc);
        } else if above.is_none() {
            above = Some(sc);
        }
    }
    match (below, above) {
        (Some(b), Some(a)) => {
            let bm = (maxe as f32 * b.numerator() as f32 / b.denominator() as f32).ceil() as u32;
            if bm as f32 >= target as f32 * 0.72 {
                Some(b)
            } else {
                Some(a)
            }
        }
        (Some(b), None) => Some(b),
        (None, Some(a)) => Some(a),
        (None, None) => None,
    }
}

/// JPEG 预览：zune-jpeg 的 DCT 降采样（1/8 ~ 7/8）直接解到目标尺寸附近。
fn decode_jpeg_preview(
    bytes: &[u8],
    path: &PathBuf,
    nbytes: u64,
    orientation: image::metadata::Orientation,
    icc: Option<&crate::icc::Icc>,
) -> Result<Content, String> {
    use zune_jpeg::zune_core::bytestream::ZCursor;
    use zune_jpeg::zune_core::colorspace::ColorSpace;
    use zune_jpeg::zune_core::options::DecoderOptions;
    use zune_jpeg::JpegDecoder;

    let opts = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::RGBA);
    let mut dec = JpegDecoder::new_with_options(ZCursor::new(bytes), opts);
    dec.decode_headers()
        .map_err(|e| format!("jpeg header: {e:?}"))?;
    let info = dec.info().ok_or_else(|| String::from("jpeg info"))?;
    let (w, h) = (info.width as u32, info.height as u32);
    if w == 0 || h == 0 {
        return Err(String::from("jpeg empty"));
    }
    let swaps = matches!(
        orientation,
        image::metadata::Orientation::Rotate90
            | image::metadata::Orientation::Rotate270
            | image::metadata::Orientation::Rotate90FlipH
            | image::metadata::Orientation::Rotate270FlipH
    );
    let full = if swaps { (h, w) } else { (w, h) };
    let maxe = w.max(h);
    let target = MAX_EDGE.min(maxe);

    let scale = pick_jpeg_scale(maxe, target);

    let (raw, ow, oh) = if let Some(sc) = scale {
        let (sw, sh) = dec
            .scaled_dimensions(sc)
            .ok_or_else(|| String::from("jpeg scale dims"))?;
        let mut out = vec![0u8; sw * sh * 4];
        dec.decode_scaled_into(sc, &mut out)
            .map_err(|e| format!("jpeg scaled: {e:?}"))?;
        (out, sw as u32, sh as u32)
    } else {
        let mut out = vec![0u8; w as usize * h as usize * 4];
        dec.decode_into(&mut out)
            .map_err(|e| format!("jpeg decode: {e:?}"))?;
        (out, w, h)
    };

    let mut rgba = rgba_apply_orientation(raw, ow, oh, orientation)?;
    if rgba.1.max(rgba.2) > MAX_EDGE {
        let di = image::DynamicImage::ImageRgba8(
            image::RgbaImage::from_raw(rgba.1, rgba.2, rgba.0)
                .ok_or_else(|| String::from("jpeg rgba"))?,
        );
        let th = di.thumbnail(MAX_EDGE, MAX_EDGE).into_rgba8();
        let (nw, nh) = th.dimensions();
        rgba = (th.into_raw(), nw, nh);
    }
    let (raw, pw, ph) = rgba;
    content_from_rgba(raw, pw, ph, full, nbytes, path.clone(), Some(true), icc)
}

/// 通用解码路径（PNG / WebP / GIF / BMP / TIFF / ICO，以及 JPEG 兜底）。
fn decode_generic(
    bytes: &[u8],
    path: &PathBuf,
    nbytes: u64,
    icc: Option<&crate::icc::Icc>,
) -> Result<Content, String> {
    use image::{DynamicImage, ImageDecoder};

    let reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|e| tf("无法识别格式：{}", &[&e]))?;
    let mut decoder = reader
        .into_decoder()
        .map_err(|e| tf("解码失败：{}", &[&e]))?;
    // 需在解码前记录方向（into_decoder 后 header 已读）
    let o = decoder
        .orientation()
        .unwrap_or(image::metadata::Orientation::NoTransforms);
    let mut img = DynamicImage::from_decoder(decoder).map_err(|e| tf("解码失败：{}", &[&e]))?;
    img.apply_orientation(o);
    let (w, h) = image::GenericImageView::dimensions(&img);
    let full = (w, h);
    let maxe = w.max(h);
    let rgba = if maxe > MAX_EDGE {
        img.thumbnail(MAX_EDGE, MAX_EDGE).to_rgba8()
    } else {
        img.to_rgba8()
    };
    let (pw, ph) = rgba.dimensions();
    content_from_rgba(rgba.into_raw(), pw, ph, full, nbytes, path.clone(), None, icc)
}

fn rgba_apply_orientation(
    raw: Vec<u8>,
    w: u32,
    h: u32,
    orientation: image::metadata::Orientation,
) -> Result<(Vec<u8>, u32, u32), String> {
    if orientation == image::metadata::Orientation::NoTransforms {
        return Ok((raw, w, h));
    }
    let img = image::RgbaImage::from_raw(w, h, raw).ok_or_else(|| String::from("rgba buffer"))?;
    let mut di = image::DynamicImage::ImageRgba8(img);
    di.apply_orientation(orientation);
    let out = di.into_rgba8();
    let (nw, nh) = out.dimensions();
    Ok((out.into_raw(), nw, nh))
}

fn content_from_rgba(
    raw: Vec<u8>,
    w: u32,
    h: u32,
    full_dims: (u32, u32),
    bytes: u64,
    path: PathBuf,
    opaque_hint: Option<bool>,
    icc: Option<&crate::icc::Icc>,
) -> Result<Content, String> {
    let raw = apply_preview_icc(raw, w, icc);
    let opaque = opaque_hint
        .unwrap_or_else(|| raw.chunks_exact(4).all(|p| p[3] == 255));
    let premul = if opaque { None } else { Some(premultiply(&raw)) };
    let bitmap = Bitmap::from_rgba(w, h, raw).ok_or_else(|| String::from(t("解码失败")))?;
    Ok(Content {
        bitmap,
        preview_dims: (w, h),
        full_dims,
        bytes,
        opaque,
        premul,
        path,
    })
}

/// 预览水印层：在已解码的原图预览（基础层或细节层）上应用当前水印设置。
fn make_wm_content(base: &Content, settings: &Settings, stem: &str) -> Arc<Content> {
    let (w, h) = base.preview_dims;
    let raw = base.bitmap.rgba().to_vec();
    let Some(img) = image::RgbaImage::from_raw(w, h, raw) else {
        return Arc::new(Content {
            bitmap: base.bitmap.clone(),
            preview_dims: base.preview_dims,
            full_dims: base.full_dims,
            bytes: base.bytes,
            opaque: base.opaque,
            premul: base.premul.clone(),
            path: base.path.clone(),
        });
    };
    let out = crate::watermark::apply(image::DynamicImage::ImageRgba8(img), settings, stem);
    let rgba = out.into_rgba8();
    let (nw, nh) = rgba.dimensions();
    let raw = rgba.into_raw();
    let opaque = base.opaque;
    let premul = if opaque { None } else { Some(premultiply(&raw)) };
    let bitmap = match Bitmap::from_rgba(nw, nh, raw) {
        Some(b) => b,
        None => base.bitmap.clone(),
    };
    Arc::new(Content {
        bitmap,
        preview_dims: (nw, nh),
        full_dims: base.full_dims,
        bytes: base.bytes,
        opaque,
        premul,
        path: base.path.clone(),
    })
}

/// 细节层尺寸策略：未超过像素上限就保持原尺寸，否则缩到封顶长边。
fn detail_target_dims(w: u32, h: u32) -> (u32, u32) {
    let pixels = w as u64 * h as u64;
    let maxe = w.max(h);
    if pixels <= DETAIL_MAX_PIXELS {
        return (w, h);
    }
    let scale = DETAIL_CAP_EDGE as f32 / maxe.max(1) as f32;
    (
        ((w as f32 * scale).round() as u32).max(1).min(w.max(1)),
        ((h as f32 * scale).round() as u32).max(1).min(h.max(1)),
    )
}

/// 把 RGBA 缩到指定尺寸（仅细节层封顶超大图时使用）；等比缩放后精确落位。
fn downscale_rgba_to(raw: Vec<u8>, w: u32, h: u32, tw: u32, th: u32) -> Result<Vec<u8>, String> {
    if (w, h) == (tw, th) {
        return Ok(raw);
    }
    let img = image::RgbaImage::from_raw(w, h, raw).ok_or_else(|| String::from("detail rgba"))?;
    let out = image::imageops::resize(&img, tw, th, image::imageops::FilterType::Lanczos3);
    Ok(out.into_raw())
}

/// 1:1 细节层：解码完整分辨率（超大图封顶 DETAIL_CAP_EDGE），并应用预览 ICC。
fn load_detail(path: &PathBuf) -> Result<Arc<Content>, String> {
    let bytes = std::fs::read(path).map_err(|e| tf("读取失败：{}", &[&e]))?;
    let nbytes = bytes.len() as u64;
    let icc = crate::icc::Icc::from_bytes(&bytes);
    if crate::avif::is_avif(&bytes) {
        let (w, h, rgba) = crate::avif::decode_rgba(&bytes)?;
        let (tw, th) = detail_target_dims(w, h);
        let raw = downscale_rgba_to(rgba, w, h, tw, th)?;
        return Ok(Arc::new(content_from_rgba(
            raw,
            tw,
            th,
            (w, h),
            nbytes,
            path.clone(),
            None,
            icc.as_ref(),
        )?));
    }
    let (fmt, _dims, orientation) = probe_image(&bytes)?;
    if fmt == image::ImageFormat::Jpeg {
        // JPEG 走 zune-jpeg：未封顶全量解码；超过上限的大图直接用 DCT 降采样解到 4096 附近
        if let Ok(c) = decode_jpeg_detail(&bytes, path, nbytes, orientation, icc.as_ref()) {
            return Ok(Arc::new(c));
        }
    }
    use image::{DynamicImage, ImageDecoder};
    let reader = image::ImageReader::new(std::io::Cursor::new(&bytes))
        .with_guessed_format()
        .map_err(|e| tf("无法识别格式：{}", &[&e]))?;
    let mut decoder = reader
        .into_decoder()
        .map_err(|e| tf("解码失败：{}", &[&e]))?;
    let o = decoder
        .orientation()
        .unwrap_or(image::metadata::Orientation::NoTransforms);
    let mut img = DynamicImage::from_decoder(decoder).map_err(|e| tf("解码失败：{}", &[&e]))?;
    img.apply_orientation(o);
    let (w, h) = image::GenericImageView::dimensions(&img);
    let (tw, th) = detail_target_dims(w, h);
    let rgba = if (tw, th) != (w, h) {
        img.resize_exact(tw, th, image::imageops::FilterType::Lanczos3)
            .to_rgba8()
    } else {
        img.to_rgba8()
    };
    let raw = rgba.into_raw();
    content_from_rgba(
        raw,
        tw,
        th,
        (w, h),
        nbytes,
        path.clone(),
        None,
        icc.as_ref(),
    )
    .map(Arc::new)
}

/// JPEG 细节层：小图全量解；超过细节像素上限用 DCT 降采样解到封顶附近（避免 48MP 全量解码 + 大幅缩小）。
fn decode_jpeg_detail(
    bytes: &[u8],
    path: &PathBuf,
    nbytes: u64,
    orientation: image::metadata::Orientation,
    icc: Option<&crate::icc::Icc>,
) -> Result<Content, String> {
    use zune_jpeg::zune_core::bytestream::ZCursor;
    use zune_jpeg::zune_core::colorspace::ColorSpace;
    use zune_jpeg::zune_core::options::DecoderOptions;
    use zune_jpeg::JpegDecoder;

    let opts = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::RGBA);
    let mut dec = JpegDecoder::new_with_options(ZCursor::new(bytes), opts);
    dec.decode_headers()
        .map_err(|e| format!("jpeg header: {e:?}"))?;
    let info = dec.info().ok_or_else(|| String::from("jpeg info"))?;
    let (w, h) = (info.width as u32, info.height as u32);
    if w == 0 || h == 0 {
        return Err(String::from("jpeg empty"));
    }
    let swaps = matches!(
        orientation,
        image::metadata::Orientation::Rotate90
            | image::metadata::Orientation::Rotate270
            | image::metadata::Orientation::Rotate90FlipH
            | image::metadata::Orientation::Rotate270FlipH
    );
    let full = if swaps { (h, w) } else { (w, h) };
    let maxe = w.max(h);
    let scale = if (w as u64 * h as u64) > DETAIL_MAX_PIXELS {
        pick_jpeg_scale(maxe, DETAIL_CAP_EDGE)
    } else {
        None
    };
    let (raw, ow, oh) = if let Some(sc) = scale {
        let (sw, sh) = dec
            .scaled_dimensions(sc)
            .ok_or_else(|| String::from("jpeg scale dims"))?;
        let mut out = vec![0u8; sw * sh * 4];
        dec.decode_scaled_into(sc, &mut out)
            .map_err(|e| format!("jpeg scaled: {e:?}"))?;
        (out, sw as u32, sh as u32)
    } else {
        let mut out = vec![0u8; w as usize * h as usize * 4];
        dec.decode_into(&mut out)
            .map_err(|e| format!("jpeg decode: {e:?}"))?;
        (out, w, h)
    };
    let (raw, pw, ph) = rgba_apply_orientation(raw, ow, oh, orientation)?;
    content_from_rgba(raw, pw, ph, full, nbytes, path.clone(), Some(true), icc)
}

// ───────────────────────── 预览缓存 ─────────────────────────

struct CacheEntry {
    stamp: (u64, u64),
    content: Arc<Content>,
    used: u64,
}

struct Cache {
    map: HashMap<PathBuf, CacheEntry>,
    tick: u64,
    bytes: usize,
}

fn file_stamp(path: &Path) -> Option<(u64, u64)> {
    let md = std::fs::metadata(path).ok()?;
    let mtime = md.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?;
    let nanos = mtime.as_secs().saturating_mul(1_000_000_000) + mtime.subsec_nanos() as u64;
    Some((md.len(), nanos))
}

impl Cache {
    /// 清空缓存（暂停 / 停止时释放最多 128 MiB 的解码结果；当前显示图层仍保留）
    fn clear(&mut self) {
        self.map.clear();
        self.bytes = 0;
        self.tick = 0;
    }

    fn new() -> Self {
        Self {
            map: HashMap::new(),
            tick: 0,
            bytes: 0,
        }
    }

    fn get(&mut self, path: &Path) -> Option<Arc<Content>> {
        let st = file_stamp(path)?;
        let hit = match self.map.get(path) {
            Some(e) if e.stamp == st => Some(e.content.clone()),
            Some(_) => {
                if let Some(old) = self.map.remove(path) {
                    self.bytes = self.bytes.saturating_sub(old.content.estimated_bytes());
                }
                None
            }
            None => None,
        };
        if hit.is_some() {
            self.tick = self.tick.wrapping_add(1);
            if let Some(e) = self.map.get_mut(path) {
                e.used = self.tick;
            }
        }
        hit
    }

    fn put(&mut self, path: PathBuf, content: Arc<Content>) {
        let Some(st) = file_stamp(&path) else {
            return;
        };
        self.tick = self.tick.wrapping_add(1);
        let n = content.estimated_bytes();
        if let Some(old) = self.map.remove(&path) {
            self.bytes = self.bytes.saturating_sub(old.content.estimated_bytes());
        }
        self.map.insert(
            path,
            CacheEntry {
                stamp: st,
                content,
                used: self.tick,
            },
        );
        self.bytes = self.bytes.saturating_add(n);
        while self.map.len() > CACHE_MAX_ITEMS
            || (self.bytes > CACHE_MAX_BYTES && self.map.len() > 1)
        {
            let Some(oldest) = self
                .map
                .iter()
                .min_by_key(|(_, e)| e.used)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            if let Some(old) = self.map.remove(&oldest) {
                self.bytes = self.bytes.saturating_sub(old.content.estimated_bytes());
            }
        }
    }
}

/// 水印配置：只存选中项的设置 + 文件名主干（`{name}` 占位符用）。
struct WmCfg {
    hash: u64,
    settings: Settings,
    stem: String,
}

fn wm_hash(s: &Settings, stem: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (
        s.wm_on,
        s.wm_only,
        s.wm_kind,
        s.wm_size,
        s.wm_opacity,
        s.wm_pos,
        s.wm_margin,
        s.wm_tile,
        s.wm_gap,
        s.wm_img_scale,
        s.wm_angle,
    )
        .hash(&mut h);
    s.wm_color.hash(&mut h);
    s.wm_text.hash(&mut h);
    s.wm_font.hash(&mut h);
    s.wm_image.hash(&mut h);
    stem.hash(&mut h);
    h.finish()
}

// ───────────────────────── 布局与绘制 ─────────────────────────

#[derive(Clone, Copy, PartialEq)]
enum DragMode {
    Split,
    Pan,
}

struct Layout {
    inner: Rect,
    img: Rect,
}

fn layout(area: Rect, dims: (u32, u32), zoom: f32, pan: (f32, f32)) -> Layout {
    let inner = area.inset(FIT_PAD, FIT_PAD);
    let (w, h) = (dims.0.max(1) as f32, dims.1.max(1) as f32);
    let base = (inner.w / w).min(inner.h / h);
    let sc = base * zoom;
    let (sw, sh) = (w * sc, h * sc);
    let img = Rect::new(
        inner.x + (inner.w - sw) * 0.5 + pan.0,
        inner.y + (inner.h - sh) * 0.5 + pan.1,
        sw,
        sh,
    );
    Layout { inner, img }
}

/// 适应窗口时：每个图像像素占多少逻辑像素
fn fit_scale(area: Rect, full_dims: (u32, u32)) -> f32 {
    let inner = area.inset(FIT_PAD, FIT_PAD);
    let w = full_dims.0.max(1) as f32;
    let h = full_dims.1.max(1) as f32;
    (inner.w / w).min(inner.h / h).max(1e-6)
}

/// 屏幕需求像素超过基础层可提供的像素（按 DETAIL_TRIGGER 留一点余量）时才要细节层。
fn wants_detail(base: &Content, target_w: f32, target_h: f32) -> bool {
    !base.is_full()
        && (target_w > base.preview_dims.0 as f32 * DETAIL_TRIGGER
            || target_h > base.preview_dims.1 as f32 * DETAIL_TRIGGER)
}

/// 在基础层与已加载的细节层之间选当前该画的一层。
fn pick_layer<'a>(
    base: &'a Layer,
    detail: Option<&'a Layer>,
    target_w: f32,
    target_h: f32,
) -> &'a Layer {
    if let Some(d) = detail {
        if wants_detail(&base.content, target_w, target_h)
            && d.content.preview_dims.0 > base.content.preview_dims.0
            && d.content.preview_dims.1 >= base.content.preview_dims.1
        {
            return d;
        }
    }
    base
}

// ───────────────────────── 预览面板 ─────────────────────────

#[derive(Clone, Copy, PartialEq)]
struct Snap {
    before_serial: u64,
    after_serial: u64,
    area: [u32; 4],
    zoom: u32,
    pan_x: u32,
    pan_y: u32,
    split: u32,
    theme_bg: [u32; 3],
    wm_preview: bool,
    single: bool,
    mask: bool,
    /// 图层内容代号：解码完成 / 失败 / 清空 / 水印预览更新时加一，缓存帧才会重画
    content_gen: u64,
}

pub struct PreviewPane {
    theme: Theme,
    before_slot: Arc<Slot<PathBuf>>,
    after_slot: Arc<Slot<PathBuf>>,
    wm_slot: Arc<Slot<WmJob>>,
    before_detail_slot: Arc<Slot<PathBuf>>,
    after_detail_slot: Arc<Slot<PathBuf>>,
    wm_detail_slot: Arc<Slot<WmJob>>,
    rx: Receiver<Msg>,
    waker: Arc<Mutex<Option<Waker>>>,
    waker_installed: bool,

    next_serial: u64,
    before_serial: u64,
    after_serial: u64,
    wm_serial: u64,
    before_loading: bool,
    after_loading: bool,
    wm_loading: bool,
    before: Option<Layer>,
    after: Option<Layer>,
    /// 水印预览层（只有水印开着且没有真实结果时显示）
    wm_layer: Option<Layer>,
    /// 1:1 细节层（按需加载；水印预览的细节层也单独缓存）
    before_detail: Option<Layer>,
    after_detail: Option<Layer>,
    wm_detail_layer: Option<Layer>,
    before_detail_serial: u64,
    after_detail_serial: u64,
    wm_detail_serial: u64,
    before_detail_loading: bool,
    after_detail_loading: bool,
    wm_detail_loading: bool,
    before_detail_err: Option<String>,
    after_detail_err: Option<String>,
    before_detail_gen: u64,
    wm_detail_target: Option<(u64, u64, PathBuf)>,
    /// 当前画面是否需要细节层（由屏幕物理像素需求计算）
    detail_needed: bool,
    /// 当前帧布局下的整幅图物理像素宽（用于 detail_note 判断封顶）
    detail_target_w: f32,
    /// 顶栏提示：正在加载细节 / 解码失败 / 超大图封顶（None 表示无需提示）
    detail_note: Option<String>,
    /// 预览区 DPI 缩放（1 图像像素对 1 屏幕物理像素判定用）
    pixel_scale: f32,
    /// 暂停 / 停止回收内存后暂时不再自动加载细节层，直到用户再次缩放 / 切图
    detail_suppressed: bool,
    before_err: Option<String>,
    after_err: Option<String>,
    before_path: Option<PathBuf>,
    after_path: Option<PathBuf>,
    /// 当前水印配置
    wm_cfg: Option<WmCfg>,
    /// 上次交给水印线程的 (配置指纹, 原图路径)，避免重复下单
    wm_target: Option<(u64, PathBuf)>,
    /// 主界面传进来的水印配置指纹（用于比较是否变化）
    wm_key: Option<(u64, String)>,
    cache: Cache,
    /// 水印开着但还没有输出时，右层角标显示「水印预览」而不是「未处理」
    wm_preview: bool,
    /// 只加水印模式：单张铺满，不做左右对比、不画分割线
    single: bool,
    /// 处理中遮罩：盖一层半透明 + 转圈，并禁止缩放 / 拖动
    mask: bool,
    /// 有模态弹窗时也禁止交互（避免鼠标落在预览区变成 ↔ 箭头）
    blocked: bool,
    /// 转圈动画用的时间（秒）
    anim_time: f32,
    /// 图层内容每变一次（解码完成、失败、清空、水印层更新）加一
    content_gen: u64,

    pub split: f32,
    pub zoom: f32,
    pub pan: (f32, f32),

    area: Option<Rect>,
    pressing: bool,
    dragging: bool,
    /// 本次按下拖动的语义：手柄 → 调分割线；放大后空白处 → 平移
    drag_mode: Option<DragMode>,
    press_pos: (f32, f32),
    last_ptr: Option<(f32, f32)>,
    last_click: Option<(Duration, (f32, f32))>,

    revision: u64,
    snap: Option<Snap>,
}

impl Default for PreviewPane {
    fn default() -> Self {
        Self::new()
    }
}

impl PreviewPane {
    pub fn new() -> Self {
        let waker: Arc<Mutex<Option<Waker>>> = Arc::new(Mutex::new(None));
        let (tx, rx) = mpsc::channel::<Msg>();
        let before_slot = Arc::new(Slot::<PathBuf>::new());
        let after_slot = Arc::new(Slot::<PathBuf>::new());
        let wm_slot = Arc::new(Slot::<WmJob>::new());
        let before_detail_slot = Arc::new(Slot::<PathBuf>::new());
        let after_detail_slot = Arc::new(Slot::<PathBuf>::new());
        let wm_detail_slot = Arc::new(Slot::<WmJob>::new());

        spawn_slot_worker(
            "sprypic-preview-before",
            before_slot.clone(),
            waker.clone(),
            tx.clone(),
            |path: PathBuf| {
                let res = load_preview(&path);
                MsgKind::Before(Some(path), res)
            },
        );
        spawn_slot_worker(
            "sprypic-preview-after",
            after_slot.clone(),
            waker.clone(),
            tx.clone(),
            |path: PathBuf| {
                let res = load_preview(&path);
                MsgKind::After(Some(path), res)
            },
        );
        spawn_slot_worker(
            "sprypic-preview-wm",
            wm_slot.clone(),
            waker.clone(),
            tx.clone(),
            |job: WmJob| MsgKind::Wm(make_wm_content(&job.base, &job.settings, &job.stem)),
        );
        spawn_slot_worker(
            "sprypic-preview-before-detail",
            before_detail_slot.clone(),
            waker.clone(),
            tx.clone(),
            |path: PathBuf| {
                let res = load_detail(&path);
                MsgKind::BeforeDetail(Some(path), res)
            },
        );
        spawn_slot_worker(
            "sprypic-preview-after-detail",
            after_detail_slot.clone(),
            waker.clone(),
            tx.clone(),
            |path: PathBuf| {
                let res = load_detail(&path);
                MsgKind::AfterDetail(Some(path), res)
            },
        );
        spawn_slot_worker(
            "sprypic-preview-wm-detail",
            wm_detail_slot.clone(),
            waker.clone(),
            tx,
            |job: WmJob| MsgKind::WmDetail(make_wm_content(&job.base, &job.settings, &job.stem)),
        );

        Self {
            theme: Theme::light(),
            before_slot,
            after_slot,
            wm_slot,
            before_detail_slot,
            after_detail_slot,
            wm_detail_slot,
            rx,
            waker,
            waker_installed: false,
            next_serial: 0,
            before_serial: 0,
            after_serial: 0,
            wm_serial: 0,
            before_loading: false,
            after_loading: false,
            wm_loading: false,
            before: None,
            after: None,
            wm_layer: None,
            before_detail: None,
            after_detail: None,
            wm_detail_layer: None,
            before_detail_serial: 0,
            after_detail_serial: 0,
            wm_detail_serial: 0,
            before_detail_loading: false,
            after_detail_loading: false,
            wm_detail_loading: false,
            before_detail_err: None,
            after_detail_err: None,
            before_detail_gen: 0,
            wm_detail_target: None,
            detail_needed: false,
            detail_target_w: 0.0,
            detail_note: None,
            pixel_scale: 1.0,
            detail_suppressed: false,
            before_err: None,
            after_err: None,
            before_path: None,
            after_path: None,
            wm_cfg: None,
            wm_target: None,
            wm_key: None,
            cache: Cache::new(),
            wm_preview: false,
            single: false,
            mask: false,
            blocked: false,
            anim_time: 0.0,
            content_gen: 0,
            split: 0.5,
            zoom: 1.0,
            pan: (0.0, 0.0),
            area: None,
            pressing: false,
            dragging: false,
            drag_mode: None,
            press_pos: (0.0, 0.0),
            last_ptr: None,
            last_click: None,
            revision: 0,
            snap: None,
        }
    }

    /// 水印预览角标开关（水印开着且没有真实结果时显示「水印预览」）。
    pub fn set_wm_preview(&mut self, on: bool) {
        self.wm_preview = on;
    }

    /// 只加水印模式：单张显示，不做对比。
    pub fn set_single(&mut self, on: bool) {
        self.single = on;
    }

    /// 处理中遮罩（加载 / 等待结果）：盖住画面并禁止缩放拖动。
    pub fn set_mask(&mut self, on: bool) {
        self.mask = on;
    }

    /// 有模态弹窗时禁止预览交互（不显示缩放/分割光标）。
    pub fn set_blocked(&mut self, on: bool) {
        self.blocked = on;
    }

    /// 预览层是否还在解码（原图或结果）。
    pub fn is_loading(&self) -> bool {
        self.before_loading || self.after_loading
    }

    /// 暂停 / 停止时回收内存：清掉 LRU 解码缓存、取消排队中的水印重算与细节层
    ///（当前显示的基础图层保留，恢复后还能继续看，只是放大到 1:1 时重新加载细节）。
    pub fn trim_caches(&mut self) {
        self.cache.clear();
        if self.wm_loading {
            self.wm_slot.cancel();
        }
        self.clear_before_detail();
        self.clear_after_detail();
        self.clear_wm_detail();
        self.detail_suppressed = true;
    }

    fn clear_before_detail(&mut self) {
        self.before_detail_slot.cancel();
        self.before_detail_serial = 0;
        self.before_detail_loading = false;
        self.before_detail_err = None;
        if self.before_detail.take().is_some() {
            self.before_detail_gen = self.before_detail_gen.wrapping_add(1);
            self.content_gen = self.content_gen.wrapping_add(1);
        }
        self.clear_wm_detail();
    }

    fn clear_after_detail(&mut self) {
        self.after_detail_slot.cancel();
        self.after_detail_serial = 0;
        self.after_detail_loading = false;
        self.after_detail_err = None;
        if self.after_detail.take().is_some() {
            self.content_gen = self.content_gen.wrapping_add(1);
        }
    }

    fn clear_wm_detail(&mut self) {
        self.wm_detail_slot.cancel();
        self.wm_detail_serial = 0;
        self.wm_detail_loading = false;
        self.wm_detail_target = None;
        if self.wm_detail_layer.take().is_some() {
            self.content_gen = self.content_gen.wrapping_add(1);
        }
    }

    /// 是否已经有可显示的图层（旧图占位也算，用来避免切图时盖遮罩）。
    pub fn has_content(&self) -> bool {
        self.before.is_some()
    }

    /// 设置要显示的原图与压缩结果（`None` 表示清空）。
    ///
    /// 原图换了且未命中缓存时保留旧图层占位，等新图解码完再替换，避免中间闪整块「解码中」；
    /// 结果层换了立即让位给原图 / 水印预览，新结果回来再替换。
    pub fn set_paths(&mut self, before: Option<PathBuf>, after: Option<PathBuf>) {
        if before != self.before_path {
            self.before_path = before.clone();
            self.zoom = 1.0;
            self.pan = (0.0, 0.0);
            self.detail_suppressed = false;
            self.pressing = false;
            self.dragging = false;
            self.drag_mode = None;
            self.before_err = None;
            self.before_loading = false;
            self.before_serial = 0;
            self.cancel_wm(true);
            self.clear_before_detail();
            if let Some(path) = before {
                self.next_serial += 1;
                let serial = self.next_serial;
                if let Some(content) = self.cache.get(&path) {
                    self.before_slot.cancel();
                    self.before = Some(Layer::new(content));
                    self.content_gen = self.content_gen.wrapping_add(1);
                } else {
                    self.before_slot.cancel();
                    self.before_serial = serial;
                    self.before_loading = true;
                    // 旧图层留着当占位，直到新图解码完成
                    self.before_slot.submit(serial, path);
                }
            } else {
                self.before_slot.cancel();
                self.before = None;
                self.content_gen = self.content_gen.wrapping_add(1);
            }
        }

        if after != self.after_path {
            self.after_path = after.clone();
            self.after_err = None;
            self.after_loading = false;
            self.after_serial = 0;
            self.after = None;
            self.clear_after_detail();
            if after.is_some() {
                // 已有真实结果，水印预览（含细节层）不再需要，立刻释放
                self.clear_wm_detail();
            }
            if let Some(path) = after {
                self.next_serial += 1;
                let serial = self.next_serial;
                if let Some(content) = self.cache.get(&path) {
                    self.after_slot.cancel();
                    self.after = Some(Layer::new(content));
                } else {
                    self.after_slot.cancel();
                    self.after_serial = serial;
                    self.after_loading = true;
                    self.after_slot.submit(serial, path);
                }
            } else {
                self.after_slot.cancel();
            }
            self.content_gen = self.content_gen.wrapping_add(1);
        }

        self.maybe_schedule_wm();
    }

    /// 更新水印预览配置：`None` 表示不显示水印预览（水印关着 / 配置无效）。
    /// 只改水印参数时原图不重新读盘解码，直接用已解码的原图预览重算水印层。
    pub fn set_watermark(&mut self, wm: Option<&Settings>, stem: &str) {
        let key = wm.map(|s| (wm_hash(s, stem), stem.to_string()));
        if self.wm_key == key {
            return;
        }
        self.wm_key = key;
        match wm {
            Some(s) => {
                let hash = wm_hash(s, stem);
                self.wm_cfg = Some(WmCfg {
                    hash,
                    settings: s.clone(),
                    stem: stem.to_string(),
                });
                self.maybe_schedule_wm();
            }
            None => {
                self.wm_cfg = None;
                self.cancel_wm(true);
            }
        }
    }

    fn cancel_wm(&mut self, clear_layer: bool) {
        self.next_serial += 1;
        self.wm_serial = self.next_serial;
        self.wm_slot.cancel();
        self.wm_loading = false;
        self.wm_target = None;
        self.clear_wm_detail();
        if clear_layer {
            if self.wm_layer.take().is_some() {
                self.content_gen = self.content_gen.wrapping_add(1);
            }
        }
    }

    fn maybe_schedule_wm(&mut self) {
        // 真实结果层已经在显示，不用算水印预览
        if self.after.is_some() {
            return;
        }
        let Some(cfg) = self.wm_cfg.as_ref() else {
            return;
        };
        let Some(before) = self.before.as_ref() else {
            return;
        };
        // 原图还是上一张的占位（新图还没解码好）或路径对不上时不跑
        if self.before_path.as_deref() != Some(before.content.path.as_path()) {
            return;
        }
        let key = (cfg.hash, before.content.path.clone());
        if self.wm_target.as_ref() == Some(&key) && (self.wm_loading || self.wm_layer.is_some()) {
            return;
        }
        self.next_serial += 1;
        let serial = self.next_serial;
        self.wm_serial = serial;
        self.wm_loading = true;
        self.wm_target = Some(key);
        self.wm_slot.submit(
            serial,
            WmJob {
                base: before.content.clone(),
                settings: cfg.settings.clone(),
                stem: cfg.stem.clone(),
            },
        );
    }

    /// 当前显示的缩放百分比（相对原图真实像素；按屏幕物理像素算，100% = 1 图像像素对 1 物理像素）。
    pub fn zoom_percent(&self) -> Option<f32> {
        let area = self.area?;
        let before = self.before.as_ref()?;
        let full = before.content.full_dims;
        let lay = layout(area, full, self.zoom, self.pan);
        let w = full.0.max(1) as f32;
        Some((lay.img.w * self.pixel_scale / w * 100.0).round().max(1.0))
    }

    /// 当前是否已是 1:1（100% 原始像素）。
    pub fn is_actual_pixels(&self) -> bool {
        matches!(self.zoom_percent(), Some(z) if (z - 100.0).abs() < 1.5)
    }

    /// 切到 1:1 原始像素（100%）。
    pub fn show_actual_pixels(&mut self) {
        let Some(area) = self.area else { return };
        let Some(before) = self.before.as_ref() else {
            return;
        };
        let fit_phys = fit_scale(area, before.content.full_dims) * self.pixel_scale.max(0.1);
        if fit_phys > 0.0 {
            let max = self.max_zoom(area);
            self.zoom = (1.0 / fit_phys).clamp(1.0, max);
            self.pan = (0.0, 0.0);
            self.detail_suppressed = false;
        }
    }

    /// 回到适应窗口。
    pub fn fit_to_window(&mut self) {
        self.zoom = 1.0;
        self.pan = (0.0, 0.0);
        self.detail_suppressed = false;
    }

    /// 最大缩放倍数（相对适应窗口）：允许放大到 800% 原始像素，至少 2×。
    fn max_zoom(&self, area: Rect) -> f32 {
        let Some(before) = self.before.as_ref() else {
            return 8.0;
        };
        let fit_phys = fit_scale(area, before.content.full_dims) * self.pixel_scale.max(0.1);
        (8.0 / fit_phys.max(1e-4)).max(2.0)
    }

    /// 顶栏细节状态提示（加载中 / 失败 / 超大图封顶）；不需要细节时为 None。
    pub fn detail_note(&self) -> Option<String> {
        self.detail_note.clone()
    }

    /// 每帧按当前画面需求调度细节层：只有放大到基础层不够用时才后台解码。
    fn schedule_details(&mut self, area: Rect) {
        self.detail_needed = false;
        self.detail_target_w = 0.0;
        self.detail_note = None;
        let Some(before) = self.before.as_ref() else {
            return;
        };
        if self.detail_suppressed {
            return;
        }
        let full = before.content.full_dims;
        let lay = layout(area, full, self.zoom, self.pan);
        let target_w = lay.img.w * self.pixel_scale;
        let target_h = lay.img.h * self.pixel_scale;
        self.detail_target_w = target_w;

        // 原图占位（切图后旧图还在画面）时不按旧图下单
        let before_ready = self.before_path.as_deref() == Some(before.content.path.as_path());
        if !before_ready {
            return;
        }
        let need_before = wants_detail(&before.content, target_w, target_h);
        let need_after = self
            .after
            .as_ref()
            .filter(|a| self.after_path.as_deref() == Some(a.content.path.as_path()))
            .is_some_and(|a| wants_detail(&a.content, target_w, target_h));
        let wm_active = self.after.is_none() && self.wm_layer.is_some() && self.wm_cfg.is_some();
        self.detail_needed = need_before || need_after;

        if need_before
            && self.before_detail.is_none()
            && !self.before_detail_loading
            && self.before_detail_err.is_none()
        {
            self.next_serial += 1;
            self.before_detail_serial = self.next_serial;
            self.before_detail_loading = true;
            self.before_detail_slot
                .submit(self.before_detail_serial, before.content.path.clone());
        }
        if need_after
            && self.after_detail.is_none()
            && !self.after_detail_loading
            && self.after_detail_err.is_none()
        {
            if let Some(path) = self.after_path.clone() {
                self.next_serial += 1;
                self.after_detail_serial = self.next_serial;
                self.after_detail_loading = true;
                self.after_detail_slot.submit(self.after_detail_serial, path);
            }
        }
        // 水印预览：原图细节到位后按全分辨率重算水印层，保证放大时水印边缘也是真实结果
        if wm_active && need_before {
            if let (Some(cfg), Some(base)) = (self.wm_cfg.as_ref(), self.before_detail.as_ref()) {
                let key = (cfg.hash, self.before_detail_gen, base.content.path.clone());
                if self.wm_detail_target.as_ref() != Some(&key) {
                    if self.wm_detail_layer.take().is_some() {
                        self.content_gen = self.content_gen.wrapping_add(1);
                    }
                    self.next_serial += 1;
                    self.wm_detail_serial = self.next_serial;
                    self.wm_detail_loading = true;
                    self.wm_detail_target = Some(key);
                    self.wm_detail_slot.submit(
                        self.wm_detail_serial,
                        WmJob {
                            base: base.content.clone(),
                            settings: cfg.settings.clone(),
                            stem: cfg.stem.clone(),
                        },
                    );
                }
            }
        }

        // 状态提示：加载中 > 失败 > 超大图封顶
        let b_loading = need_before && self.before_detail.is_none() && self.before_detail_loading;
        let b_failed = need_before && self.before_detail.is_none() && self.before_detail_err.is_some();
        let a_loading = need_after && self.after_detail.is_none() && self.after_detail_loading;
        let a_failed = need_after && self.after_detail.is_none() && self.after_detail_err.is_some();
        let w_loading = wm_active
            && need_before
            && self.before_detail.is_some()
            && self.wm_detail_layer.is_none()
            && self.wm_detail_loading;
        if b_loading || a_loading || w_loading {
            self.detail_note = Some(t("正在加载 1:1 细节…").to_string());
        } else if b_failed || a_failed {
            self.detail_note = Some(t("细节加载失败，当前为快速预览").to_string());
        } else {
            // 超大图封顶提示：当前正在使用的细节层仍小于屏幕需求
            let active = if self.after.is_some() {
                self.after_detail.as_ref()
            } else if wm_active {
                self.wm_detail_layer.as_ref().or(self.before_detail.as_ref())
            } else {
                self.before_detail.as_ref()
            };
            if let Some(d) = active {
                if !d.content.is_full() && target_w > d.content.preview_dims.0 as f32 {
                    self.detail_note = Some(tf(
                        "超大图细节上限 {} px",
                        &[&d.content.preview_dims.0],
                    ));
                }
            }
        }
    }

    fn install_waker(&mut self, ui: &Ui<'_>) {
        if !self.waker_installed {
            if let Ok(mut g) = self.waker.lock() {
                *g = Some(ui.waker());
            }
            self.waker_installed = true;
        }
    }

    fn poll(&mut self) {
        loop {
            let msg = match self.rx.try_recv() {
                Ok(m) => m,
                Err(_) => break,
            };
            match msg.kind {
                MsgKind::Before(path, res) => {
                    if msg.serial == 0 || msg.serial != self.before_serial || !self.before_loading {
                        continue;
                    }
                    self.before_loading = false;
                    self.content_gen = self.content_gen.wrapping_add(1);
                    match res {
                        Ok(c) => {
                            if let Some(p) = path {
                                self.cache.put(p, c.clone());
                            }
                            self.before_err = None;
                            self.before = Some(Layer::new(c));
                            self.maybe_schedule_wm();
                        }
                        Err(e) => {
                            self.before_err = Some(e);
                            self.before = None;
                            self.cancel_wm(true);
                        }
                    }
                }
                MsgKind::After(path, res) => {
                    if msg.serial == 0 || msg.serial != self.after_serial || !self.after_loading {
                        continue;
                    }
                    self.after_loading = false;
                    self.content_gen = self.content_gen.wrapping_add(1);
                    match res {
                        Ok(c) => {
                            if let Some(p) = path {
                                self.cache.put(p, c.clone());
                            }
                            self.after_err = None;
                            self.after = Some(Layer::new(c));
                        }
                        Err(e) => {
                            self.after_err = Some(e);
                            self.after = None;
                            self.maybe_schedule_wm();
                        }
                    }
                }
                MsgKind::Wm(c) => {
                    if msg.serial == 0 || msg.serial != self.wm_serial || !self.wm_loading {
                        continue;
                    }
                    self.wm_loading = false;
                    if self.wm_cfg.is_some() && self.after.is_none() {
                        self.wm_layer = Some(Layer::new(c));
                        self.content_gen = self.content_gen.wrapping_add(1);
                    }
                }
                MsgKind::BeforeDetail(path, res) => {
                    if msg.serial == 0
                        || msg.serial != self.before_detail_serial
                        || !self.before_detail_loading
                    {
                        continue;
                    }
                    self.before_detail_loading = false;
                    self.content_gen = self.content_gen.wrapping_add(1);
                    match res {
                        Ok(c) => {
                            // 结果对不上当前原图（切图 / 清空后迟到）直接丢弃
                            let ok = path.as_deref() == self.before_path.as_deref()
                                && self.before_path.as_deref() == Some(c.path.as_path());
                            if ok {
                                self.before_detail_err = None;
                                self.before_detail = Some(Layer::new(c));
                                self.before_detail_gen = self.before_detail_gen.wrapping_add(1);
                            }
                        }
                        Err(e) => {
                            if self.before_path.is_some() {
                                self.before_detail_err = Some(e);
                            }
                        }
                    }
                }
                MsgKind::AfterDetail(path, res) => {
                    if msg.serial == 0
                        || msg.serial != self.after_detail_serial
                        || !self.after_detail_loading
                    {
                        continue;
                    }
                    self.after_detail_loading = false;
                    self.content_gen = self.content_gen.wrapping_add(1);
                    match res {
                        Ok(c) => {
                            let ok = path.as_deref() == self.after_path.as_deref()
                                && self.after_path.as_deref() == Some(c.path.as_path());
                            if ok {
                                self.after_detail_err = None;
                                self.after_detail = Some(Layer::new(c));
                            }
                        }
                        Err(e) => {
                            if self.after_path.is_some() {
                                self.after_detail_err = Some(e);
                            }
                        }
                    }
                }
                MsgKind::WmDetail(c) => {
                    if msg.serial == 0
                        || msg.serial != self.wm_detail_serial
                        || !self.wm_detail_loading
                    {
                        continue;
                    }
                    self.wm_detail_loading = false;
                    self.content_gen = self.content_gen.wrapping_add(1);
                    if self.wm_cfg.is_some() && self.after.is_none() {
                        self.wm_detail_layer = Some(Layer::new(c));
                    }
                }
            }
        }
    }

    pub fn ui(&mut self, ui: &mut Ui<'_>) {
        self.theme = ui.theme();
        self.pixel_scale = ui.scale_factor().max(0.1);
        self.install_waker(ui);
        self.poll();
        self.anim_time = ui.elapsed().as_secs_f32();

        // 交互按「上一帧的预览区矩形」来算：状态先更新，revision 后变化，同一帧即重绘
        if let Some(area) = self.area {
            if self.before.is_some() && !self.mask && !self.blocked {
                self.handle_input(ui, area);
            } else if self.mask || self.blocked {
                ui.set_cursor(CursorIcon::Default);
            }
            if self.mask || self.blocked {
                self.detail_needed = false;
                self.detail_note = None;
            } else {
                self.schedule_details(area);
            }
            self.prepare_scaled(area, self.pixel_scale);
            if self.need_refine() {
                // 缩放停手后的下一帧补做一次精确重采样（此时目标尺寸不再变化）
                ui.request_repaint();
            }
        }
        if self.mask {
            // 转圈动画：每帧都要重画
            self.revision = self.revision.wrapping_add(1);
            ui.request_repaint();
        } else {
            self.bump_revision();
        }

        let resp = ui
            .custom_area(TAG, Sizing::FILL, Sizing::FILL)
            .revision(self.revision)
            .rounded(RADIUS)
            .track_pointer()
            .response();
        let r = resp.rect();
        if r.w > 0.0 && r.h > 0.0 {
            self.area = Some(r);
        }
    }

    fn need_refine(&self) -> bool {
        self.before.as_ref().is_some_and(|l| l.need_refine)
            || self.after.as_ref().is_some_and(|l| l.need_refine)
            || self.wm_layer.as_ref().is_some_and(|l| l.need_refine)
            || self.before_detail.as_ref().is_some_and(|l| l.need_refine)
            || self.after_detail.as_ref().is_some_and(|l| l.need_refine)
            || self.wm_detail_layer.as_ref().is_some_and(|l| l.need_refine)
    }

    fn handle_input(&mut self, ui: &mut Ui<'_>, area: Rect) {
        let pointer = ui.input().pointer;
        let (pressed, down, scroll) = {
            let i = ui.input();
            (i.pressed, i.down, i.scroll)
        };
        let now = ui.elapsed();

        let dims = match &self.before {
            Some(b) => b.content.full_dims,
            None => return,
        };
        let zp_before = (self.zoom, self.pan);
        let max_z = self.max_zoom(area);
        let lay = layout(area, dims, self.zoom, self.pan);
        let inner = lay.inner;

        let hovered = pointer.is_some_and(|(x, y)| area.contains(x, y));
        // 可见画面矩形：放大 / 平移后图片会超出预览区，手柄和分割线都按可见区域算，
        // 这样始终贴在预览区里、不会随缩放跑到视口外
        let vis = lay.img.intersect(area);
        // 还没有对比层（没压缩结果，也没开实时水印预览）时不画分割线/手柄，也不响应拖动手柄
        let has_after = !self.single && (self.after.is_some() || self.wm_layer.is_some());
        // 中间手柄的圆心：水平按可见区域的分割位置，垂直固定在预览区正中
        let handle = if has_after {
            Some((vis.x + vis.w * self.split, area.y + area.h * 0.5))
        } else {
            None
        };
        let on_handle = |px: f32, py: f32| {
            handle.is_some_and(|(hx, hy)| {
                let dx = px - hx;
                let dy = py - hy;
                dx * dx + dy * dy <= HANDLE_HIT * HANDLE_HIT
            })
        };

        if self.pressing && !down {
            self.pressing = false;
            self.dragging = false;
            self.drag_mode = None;
            self.last_ptr = None;
        }

        // 滚轮缩放：以光标为锚点（CPUI 的 Input::scroll 向下为正，故取负号）
        if hovered && scroll.abs() > 0.01 {
            let old = self.zoom;
            let next = (old * (1.0 - scroll * WHEEL_K)).clamp(ZOOM_MIN, max_z);
            if (next - old).abs() > f32::EPSILON {
                if let Some((px, py)) = pointer {
                    let rel = (
                        px - (inner.x + inner.w * 0.5),
                        py - (inner.y + inner.h * 0.5),
                    );
                    let k = 1.0 - next / old;
                    self.pan.0 += rel.0 * k;
                    self.pan.1 += rel.1 * k;
                }
                self.zoom = next;
            }
        }

        // 按下：双击检测 + 记录起点
        if pressed {
            if let Some((px, py)) = pointer {
                if hovered {
                    let dbl = self.last_click.is_some_and(|(t0, (x0, y0))| {
                        now.saturating_sub(t0) <= Duration::from_millis(DOUBLE_CLICK_MS)
                            && (px - x0).abs() <= DOUBLE_CLICK_DIST
                            && (py - y0).abs() <= DOUBLE_CLICK_DIST
                    });
                    if dbl {
                        self.zoom = 1.0;
                        self.pan = (0.0, 0.0);
                        self.last_click = None;
                    } else {
                        self.last_click = Some((now, (px, py)));
                    }
                    self.pressing = true;
                    self.dragging = false;
                    // 只有按在中间手柄上才拖分割线；放大后按在别的区域才是平移
                    self.drag_mode = if on_handle(px, py) {
                        Some(DragMode::Split)
                    } else if self.zoom > 1.001 {
                        Some(DragMode::Pan)
                    } else {
                        None
                    };
                    self.press_pos = (px, py);
                    self.last_ptr = Some((px, py));
                }
            }
        }

        // 按住拖动：过了阈值才算拖拽；按在手柄上拖分割线，放大后在其它位置拖动平移
        if self.pressing && down {
            if let Some((px, py)) = pointer {
                if !self.dragging {
                    let dx = px - self.press_pos.0;
                    let dy = py - self.press_pos.1;
                    if dx * dx + dy * dy > DRAG_THRESHOLD * DRAG_THRESHOLD {
                        self.dragging = true;
                    }
                }
                if self.dragging {
                    match self.drag_mode {
                        Some(DragMode::Split) => {
                            let x = ((px - vis.x) / vis.w.max(1e-3)).clamp(0.0, 1.0);
                            self.split = x;
                        }
                        Some(DragMode::Pan) if self.zoom > 1.001 => {
                            if let Some((lx, ly)) = self.last_ptr {
                                let (dx, dy) = (px - lx, py - ly);
                                if dx != 0.0 || dy != 0.0 {
                                    self.pan.0 += dx;
                                    self.pan.1 += dy;
                                }
                            }
                        }
                        _ => {}
                    }
                }
                self.last_ptr = Some((px, py));
            }
        }

        // 平移范围钳制；未放大时 pan 归零
        if self.zoom <= 1.001 {
            self.zoom = 1.0;
            self.pan = (0.0, 0.0);
        } else {
            let l2 = layout(area, dims, self.zoom, (0.0, 0.0));
            let lim_x = ((l2.img.w - inner.w).max(0.0)) * 0.5 + inner.w * 0.4;
            let lim_y = ((l2.img.h - inner.h).max(0.0)) * 0.5 + inner.h * 0.4;
            self.pan.0 = self.pan.0.clamp(-lim_x, lim_x);
            self.pan.1 = self.pan.1.clamp(-lim_y, lim_y);
        }

        if hovered || self.pressing {
            let over_handle = pointer.is_some_and(|(px, py)| on_handle(px, py));
            if self.dragging {
                match self.drag_mode {
                    Some(DragMode::Split) => ui.set_cursor(CursorIcon::ResizeHorizontal),
                    Some(DragMode::Pan) => ui.set_cursor(CursorIcon::Grab),
                    None => ui.set_cursor(CursorIcon::Default),
                }
            } else if over_handle {
                ui.set_cursor(CursorIcon::ResizeHorizontal);
            } else if self.zoom > 1.001 {
                ui.set_cursor(CursorIcon::Grab);
            } else {
                ui.set_cursor(CursorIcon::Default);
            }
        }
        if self.zoom != zp_before.0 || self.pan != zp_before.1 {
            self.detail_suppressed = false;
        }
    }

    fn prepare_scaled(&mut self, area: Rect, scale: f32) {
        let Some(before) = &self.before else { return };
        let lay = layout(area, before.content.full_dims, self.zoom, self.pan);
        let img = lay.img;
        let tw = img.w * scale;
        let th = img.h * scale;
        let before_detail_on = self.before_detail.is_some()
            && wants_detail(&before.content, tw, th);
        if before_detail_on {
            if let Some(d) = self.before_detail.as_mut() {
                d.prepare(img, scale);
            }
        } else if let Some(b) = self.before.as_mut() {
            b.prepare(img, scale);
        }
        let after_detail_on = self.after_detail.is_some()
            && self
                .after
                .as_ref()
                .is_some_and(|a| wants_detail(&a.content, tw, th));
        if after_detail_on {
            if let Some(d) = self.after_detail.as_mut() {
                d.prepare(img, scale);
            }
        } else if let Some(a) = self.after.as_mut() {
            a.prepare(img, scale);
        }
        if self.after.is_none() {
            let wm_detail_on = self.wm_detail_layer.is_some()
                && self
                    .wm_layer
                    .as_ref()
                    .is_some_and(|w| wants_detail(&w.content, tw, th));
            if wm_detail_on {
                if let Some(d) = self.wm_detail_layer.as_mut() {
                    d.prepare(img, scale);
                }
            } else if let Some(w) = self.wm_layer.as_mut() {
                w.prepare(img, scale);
            }
        }
    }

    fn bump_revision(&mut self) {
        let snap = Snap {
            before_serial: self.before_serial,
            after_serial: self.after_serial,
            area: self.area.map_or([0; 4], |r| {
                [r.x.to_bits(), r.y.to_bits(), r.w.to_bits(), r.h.to_bits()]
            }),
            zoom: self.zoom.to_bits(),
            pan_x: self.pan.0.to_bits(),
            pan_y: self.pan.1.to_bits(),
            split: self.split.to_bits(),
            theme_bg: [
                self.theme.background.r.to_bits(),
                self.theme.background.g.to_bits(),
                self.theme.background.b.to_bits(),
            ],
            wm_preview: self.wm_preview,
            single: self.single,
            mask: self.mask,
            content_gen: self.content_gen,
        };
        if self.snap != Some(snap) {
            self.snap = Some(snap);
            self.revision = self.revision.wrapping_add(1);
        }
    }

    // ───────────────────────── paint ─────────────────────────

    pub fn paint(&mut self, frame: &mut Frame<'_>, area: Rect) {
        if area.w <= 1.0 || area.h <= 1.0 {
            return;
        }
        let theme = self.theme;
        // 深色下 muted 被抬亮（#40404a）用来让滑条轨道可见，预览底衬单独用更克制的深灰，
        // 免得整块预览区比周围卡片亮一截
        let backdrop = if theme.is_dark() {
            Color::hex(0x2a2a32)
        } else {
            theme.muted
        };
        frame.rounded(area, RADIUS, backdrop);

        let Some(before) = &self.before else {
            let (msg, color) = if let Some(err) = &self.before_err {
                (tf("无法解码：{}", &[err]), theme.danger)
            } else if self.before_path.is_some() {
                (String::from(t("解码中…")), theme.muted_foreground)
            } else {
                (String::from(t("选择一张图片预览")), theme.muted_foreground)
            };
            let font = Font::ui(13.0);
            let w = frame.measure(font, &msg);
            let m = frame.metrics(font);
            let x = area.x + (area.w - w) * 0.5;
            let baseline = area.y + (area.h - (m.ascent + m.descent)) * 0.5 + m.ascent;
            frame.text(font, (x, baseline), &msg, color, area);
            if self.mask {
                draw_mask(frame, area, self.anim_time);
            }
            return;
        };

        let full = before.content.full_dims;
        let lay = layout(area, full, self.zoom, self.pan);
        let img = lay.img;
        let clip = area;
        // 角标 / 分割线 / 手柄都锚定在「可见画面」上：适应窗口时就是图片矩形，
        // 放大后图片超出预览区时就是预览区本身，不受缩放 / 平移影响
        let vis = img.intersect(clip);
        let handle_y = clip.y + clip.h * 0.5;
        let split = self.split.clamp(0.0, 1.0);
        let px_w = img.w * self.pixel_scale;
        let px_h = img.h * self.pixel_scale;
        let before_draw = pick_layer(before, self.before_detail.as_ref(), px_w, px_h);
        let real_after = self
            .after
            .as_ref()
            .map(|a| pick_layer(a, self.after_detail.as_ref(), px_w, px_h));
        let wm_shown = self
            .wm_layer
            .as_ref()
            .map(|w| pick_layer(w, self.wm_detail_layer.as_ref(), px_w, px_h));
        let shown_after = real_after.or(wm_shown);
        let has_after = shown_after.is_some();
        let pct_s = format!(
            "{:.0}",
            (self.zoom * fit_scale(area, full) * self.pixel_scale * 100.0).max(1.0)
        );

        frame.within(area, |f| {
            let light = theme.background.r > 0.5;
            let (c1, c2) = if light {
                (Color::hex(0xECEEF2), Color::hex(0xDDE0E6))
            } else {
                (Color::hex(0x1A1E26), Color::hex(0x222731))
            };
            f.checker(img, 12.0, (c1, c2), clip);

            if self.single {
                // 只加水印：单张铺满，不画分割线
                let layer = shown_after.unwrap_or(before_draw);
                let whole = img.intersect(clip);
                if whole.w > 0.0 && whole.h > 0.0 {
                    draw_layer(f, layer, img, whole);
                }
                corner_tag(
                    f,
                    vis,
                    false,
                    t("原始"),
                    &human_size(before.content.bytes),
                    clip,
                    theme,
                    false,
                );
                match real_after {
                    Some(a) => corner_tag(
                        f,
                        vis,
                        true,
                        t("压缩后"),
                        &human_size(a.content.bytes),
                        clip,
                        theme,
                        true,
                    ),
                    None if self.wm_preview && self.wm_layer.is_some() => {
                        corner_tag(f, vis, true, t("水印预览"), "", clip, theme, false)
                    }
                    None => {}
                }
                let tip = if self.zoom > 1.001 {
                    tf(
                        "滚轮缩放 · 拖动平移 · {}%  ·  双击适应",
                        &[&pct_s],
                    )
                } else {
                    String::from(t("滚轮缩放查看细节"))
                };
                draw_hint(f, area, &tip, clip, theme);
                return;
            }

            if let Some(shown) = shown_after {
                // 有对比层（压缩结果或实时水印预览）才分割左右、画手柄与分割线
                let div_x = vis.x + vis.w * split;
                let left = Rect::new(vis.x, vis.y, (div_x - vis.x).max(0.0), vis.h).intersect(clip);
                let right =
                    Rect::new(div_x, vis.y, (vis.x + vis.w - div_x).max(0.0), vis.h).intersect(clip);
                if left.w > 0.0 && left.h > 0.0 {
                    draw_layer(f, before_draw, img, left);
                }
                if right.w > 0.0 && right.h > 0.0 {
                    draw_layer(f, shown, img, right);
                }
                draw_divider(f, div_x, vis.y, vis.h, handle_y, clip);
            } else {
                // 未压缩前：整张只显示原图，不需要分割线、手柄和「未处理」徽章
                if vis.w > 0.0 && vis.h > 0.0 {
                    draw_layer(f, before_draw, img, vis);
                }
            }

            // 角标：左侧「原始 <体积>」始终显示；右侧只在有对比层时出现
            corner_tag(
                f,
                vis,
                false,
                t("原始"),
                &human_size(before.content.bytes),
                clip,
                theme,
                false,
            );
            match real_after {
                Some(a) => corner_tag(
                    f,
                    vis,
                    true,
                    t("压缩后"),
                    &human_size(a.content.bytes),
                    clip,
                    theme,
                    true,
                ),
                None if shown_after.is_some() => {
                    corner_tag(f, vis, true, t("水印预览"), "", clip, theme, false)
                }
                None => {}
            }

            // 底部操作提示（居中胶囊）
            let tip = if self.zoom > 1.001 {
                tf(
                    "滚轮缩放 · 拖动平移 · 拖动圆形手柄对比 · {}%  ·  双击适应",
                    &[&pct_s],
                )
            } else if has_after {
                String::from(t("滚轮缩放 · 拖动圆形手柄对比"))
            } else {
                String::from(t("滚轮缩放查看细节"))
            };
            draw_hint(f, area, &tip, clip, theme);
        });
        if self.mask {
            draw_mask(frame, area, self.anim_time);
        }
    }
}

/// 处理中遮罩：半透明黑 + 白色转圈 + 「处理中…」
fn draw_mask(f: &mut Frame<'_>, area: Rect, time: f32) {
    let black = Color::hex(0x000000);
    f.rounded(area, RADIUS, black.alpha(0.42));
    let cx = area.x + area.w * 0.5;
    let cy = area.y + area.h * 0.5 - 14.0;
    let r = 20.0;
    let rot = time * 4.0;
    let n = 24usize;
    let mut strokes: Vec<Stroke> = Vec::with_capacity(n);
    for k in 0..n {
        let a0 = rot + (k as f32 / n as f32) * std::f32::consts::TAU * 0.74;
        let a1 = rot + ((k + 1) as f32 / n as f32) * std::f32::consts::TAU * 0.74;
        strokes.push(Stroke::Line(
            cx + r * a0.cos(),
            cy + r * a0.sin(),
            cx + r * a1.cos(),
            cy + r * a1.sin(),
        ));
    }
    f.stroke(&strokes, 3.0, Color::hex(0xffffff), area);
    let msg = t("处理中…");
    let font = Font::ui(13.0);
    let w = f.measure(font, msg);
    let m = f.metrics(font);
    let x = area.x + (area.w - w) * 0.5;
    let baseline = cy + r + 24.0 + m.ascent;
    f.text(font, (x, baseline), msg, Color::hex(0xffffff), area);
}

fn draw_layer(f: &mut Frame<'_>, layer: &Layer, img: Rect, clip: Rect) {
    let fs = f.scale();
    let tw = (img.w * fs).round().max(1.0) as u32;
    let th = (img.h * fs).round().max(1.0) as u32;
    if let Some(s) = layer.scaled.as_ref().filter(|s| s.w == tw && s.h == th) {
        f.within(clip, |f| f.pixels_scaled(img, s.w, s.h, &s.rgba, clip));
    } else {
        let (bw, bh) = layer.content.preview_dims;
        f.within(clip, |f| {
            f.pixels_scaled(img, bw, bh, layer.content.bitmap.rgba(), clip)
        });
    }
}

fn circle(f: &mut Frame<'_>, cx: f32, cy: f32, r: f32, color: Color) {
    f.rounded(Rect::new(cx - r, cy - r, r * 2.0, r * 2.0), r, color);
}

fn ring(f: &mut Frame<'_>, cx: f32, cy: f32, r: f32, width: f32, color: Color, clip: Rect) {
    let rect = Rect::new(cx - r, cy - r, r * 2.0, r * 2.0);
    f.stroke_rounded(rect, r, StrokeStyle::new(width), color, clip);
}

fn draw_divider(f: &mut Frame<'_>, x: f32, top: f32, h: f32, cy: f32, clip: Rect) {
    let black = Color::hex(0x000000);
    // 分割线：3px 浅影 + 1.6px 白线
    f.rect(Rect::new(x - 1.5, top, 3.0, h), black.alpha(24.0 / 255.0));
    f.rect(Rect::new(x - 0.8, top, 1.6, h), Color::hex(0xffffff));

    // 手柄：外发光 + 白盘 + 两圈描边 + 两个尖括号（垂直固定在预览区中间）
    let cx = x;
    for (r, a) in [(24.0f32, 10.0f32), (22.0, 16.0), (20.5, 26.0), (19.5, 40.0)] {
        circle(f, cx, cy, r, black.alpha(a / 255.0));
    }
    circle(f, cx, cy, 18.0, Color::hex(0xffffff));
    ring(f, cx, cy, 18.0, 1.4, black.alpha(70.0 / 255.0), clip);
    ring(f, cx, cy, 16.6, 0.8, black.alpha(30.0 / 255.0), clip);

    let arrow = Color::hex(0x475569);
    let mut shapes: Vec<Stroke> = Vec::with_capacity(4);
    for dir in [-1.0f32, 1.0] {
        let tip = (cx + 7.2 * dir, cy);
        let a1 = (cx + 2.9 * dir, cy - 5.4);
        let a2 = (cx + 2.9 * dir, cy + 5.4);
        shapes.push(Stroke::Line(a1.0, a1.1, tip.0, tip.1));
        shapes.push(Stroke::Line(tip.0, tip.1, a2.0, a2.1));
    }
    f.stroke(&shapes, 2.1, arrow, clip);
}

fn corner_tag(
    f: &mut Frame<'_>,
    img: Rect,
    right: bool,
    label: &str,
    value: &str,
    clip: Rect,
    t: Theme,
    good: bool,
) {
    let fl = Font::ui(12.0);
    let fv = Font::ui(12.0).weight(FontWeight::SEMIBOLD);
    let lw = f.measure(fl, label);
    let vw = if value.is_empty() { 0.0 } else { f.measure(fv, value) };
    let m = f.metrics(fl);
    let th = m.ascent + m.descent;
    let (pad_x, pad_y) = (10.0, 5.0);
    let gap = 5.0;
    let w = lw + if value.is_empty() { 0.0 } else { gap + vw } + pad_x * 2.0;
    let h = th + pad_y * 2.0;
    let x = if right { img.right() - 10.0 - w } else { img.x + 10.0 };
    let r = Rect::new(x, img.y + 10.0, w, h);

    // 角标底色固定：中性角标用近白底 + 固定深色墨（不能跟主题前景色走，深色下会白底浅字）；
    // 「压缩后」用成功色底，字色按对比度选黑/白
    let (bg, label_fg, value_fg) = if good {
        let ink = crate::ink_on(t.success);
        (t.success, ink.alpha(0.84), ink)
    } else {
        (
            Color::hex(0xf7f7f8).alpha(0.94),
            Color::hex(0x52525b),
            Color::hex(0x18181b),
        )
    };
    f.rounded(r, h * 0.5, bg);
    let baseline = r.y + pad_y + m.ascent;
    f.text(fl, (r.x + pad_x, baseline), label, label_fg, clip);
    if !value.is_empty() {
        f.text(fv, (r.x + pad_x + lw + gap, baseline), value, value_fg, clip);
    }
}

fn draw_hint(f: &mut Frame<'_>, area: Rect, tip: &str, clip: Rect, t: Theme) {
    let font = Font::ui(12.0);
    let tw = f.measure(font, tip);
    let m = f.metrics(font);
    let th = m.ascent + m.descent;
    let (pad_x, pad_y) = (12.0, 6.0);
    let w = tw + pad_x * 2.0;
    let h = th + pad_y * 2.0;
    let r = Rect::new(area.x + (area.w - w) * 0.5, area.bottom() - 26.0 - h * 0.5, w, h);
    f.rounded(r, 10.0, t.surface.alpha(0.92));
    f.stroke_rounded(r, 10.0, StrokeStyle::new(1.0), t.border, clip);
    let baseline = r.y + pad_y + m.ascent;
    f.text(font, (r.x + pad_x, baseline), tip, t.muted_foreground, clip);
}

/// 直通 alpha → 预乘 alpha（加载时一次）。
fn premultiply(rgba: &[u8]) -> Vec<u8> {
    let mut out = vec![0u8; rgba.len()];
    for (s, d) in rgba.chunks_exact(4).zip(out.chunks_exact_mut(4)) {
        let a = s[3] as u32;
        let half = a >> 1;
        d[0] = ((s[0] as u32 * a + half) / 255) as u8;
        d[1] = ((s[1] as u32 * a + half) / 255) as u8;
        d[2] = ((s[2] as u32 * a + half) / 255) as u8;
        d[3] = s[3];
    }
    out
}

/// 双线性重采样（定点整数权重）。不透明源直接写 RGB；带 alpha 的源传入预乘后的 RGBA，
/// 采样完再除回直通 alpha（避免透明边发黑，同时不用浮点）。
fn resample_bilinear(src: &[u8], sw: u32, sh: u32, tw: u32, th: u32, opaque: bool) -> Vec<u8> {
    let (sw, sh) = (sw as usize, sh as usize);
    let (dw, dh) = (tw as usize, th as usize);
    let mut out = vec![0u8; dw * dh * 4];
    if sw == 0 || sh == 0 || dw == 0 || dh == 0 {
        return out;
    }
    const ONE: u32 = 65536;
    let xs: Vec<(usize, usize, u32)> = (0..dw)
        .map(|x| {
            let fx = ((x as f32 + 0.5) * sw as f32 / dw as f32 - 0.5).clamp(0.0, (sw - 1) as f32);
            let x0 = fx.floor() as usize;
            let x1 = (x0 + 1).min(sw - 1);
            let wx = ((fx - x0 as f32) * ONE as f32) as u32;
            (x0 * 4, x1 * 4, wx.min(ONE))
        })
        .collect();
    let ys: Vec<(usize, usize, u32)> = (0..dh)
        .map(|y| {
            let fy = ((y as f32 + 0.5) * sh as f32 / dh as f32 - 0.5).clamp(0.0, (sh - 1) as f32);
            let y0 = fy.floor() as usize;
            let y1 = (y0 + 1).min(sh - 1);
            let wy = ((fy - y0 as f32) * ONE as f32) as u32;
            (y0 * sw * 4, y1 * sw * 4, wy.min(ONE))
        })
        .collect();

    if opaque {
        for (y, &(r0, r1, wy)) in ys.iter().enumerate() {
            let wy0 = ONE - wy;
            let dst = y * dw * 4;
            for (x, &(xa, xb, wx)) in xs.iter().enumerate() {
                let wx0 = ONE - wx;
                let w00 = (wx0 * wy0) >> 16;
                let w01 = (wx * wy0) >> 16;
                let w10 = (wx0 * wy) >> 16;
                let w11 = (ONE - w00 - w01 - w10) as u32;
                let (p00, p01, p10, p11) = (r0 + xa, r0 + xb, r1 + xa, r1 + xb);
                let q = dst + x * 4;
                for ch in 0..3 {
                    let v = src[p00 + ch] as u32 * w00
                        + src[p01 + ch] as u32 * w01
                        + src[p10 + ch] as u32 * w10
                        + src[p11 + ch] as u32 * w11;
                    out[q + ch] = ((v + 32768) >> 16) as u8;
                }
                out[q + 3] = 255;
            }
        }
    } else {
        let mut acc = [0u32; 4];
        let mut recip = [0u32; 256];
        for a in 1..256u32 {
            recip[a as usize] = (255u32 << 16) / a;
        }
        for (y, &(r0, r1, wy)) in ys.iter().enumerate() {
            let wy0 = ONE - wy;
            let dst = y * dw * 4;
            for (x, &(xa, xb, wx)) in xs.iter().enumerate() {
                let wx0 = ONE - wx;
                let w00 = (wx0 * wy0) >> 16;
                let w01 = (wx * wy0) >> 16;
                let w10 = (wx0 * wy) >> 16;
                let w11 = (ONE - w00 - w01 - w10) as u32;
                let (p00, p01, p10, p11) = (r0 + xa, r0 + xb, r1 + xa, r1 + xb);
                for c in 0..4 {
                    acc[c] = src[p00 + c] as u32 * w00
                        + src[p01 + c] as u32 * w01
                        + src[p10 + c] as u32 * w10
                        + src[p11 + c] as u32 * w11;
                }
                let a = (acc[3] + 32768) >> 16;
                if a == 0 {
                    continue;
                }
                let q = dst + x * 4;
                out[q + 3] = a.min(255) as u8;
                if a >= 255 {
                    out[q] = ((acc[0] + 32768) >> 16).min(255) as u8;
                    out[q + 1] = ((acc[1] + 32768) >> 16).min(255) as u8;
                    out[q + 2] = ((acc[2] + 32768) >> 16).min(255) as u8;
                } else {
                    let inv = recip[a as usize];
                    out[q] = ((((acc[0] + 32768) >> 16) * inv) >> 16).min(255) as u8;
                    out[q + 1] = ((((acc[1] + 32768) >> 16) * inv) >> 16).min(255) as u8;
                    out[q + 2] = ((((acc[2] + 32768) >> 16) * inv) >> 16).min(255) as u8;
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_path(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join("sprypic_preview_selftest");
        let _ = std::fs::create_dir_all(&dir);
        dir.join(format!(
            "sprypic_preview_{}_{}.jpg",
            std::process::id(),
            name
        ))
    }

    #[test]
    fn jpeg_preview_uses_reduced_decode() {
        let w = 2400u32;
        let h = 1350u32;
        let img = image::RgbImage::from_fn(w, h, |x, y| {
            image::Rgb([(x % 256) as u8, (y % 256) as u8, ((x + y) / 3 % 256) as u8])
        });
        let mut buf = Vec::new();
        jpeg_encoder::Encoder::new(&mut buf, 85)
            .encode(img.as_raw(), w as u16, h as u16, jpeg_encoder::ColorType::Rgb)
            .unwrap();
        let path = temp_path("scaled");
        std::fs::write(&path, &buf).unwrap();

        let c = load_preview(&path).expect("preview decode");
        let _ = std::fs::remove_file(&path);
        // 预览长边不超过 MAX_EDGE，且不是原尺寸（走降采样而非全量）；原始尺寸单独记录
        let (pw, ph) = c.preview_dims;
        assert!(pw.max(ph) <= MAX_EDGE, "preview too large: {pw}x{ph}");
        assert!(pw.max(ph) >= 1000, "preview too small: {pw}x{ph}");
        assert!(pw > ph, "aspect kept: {pw}x{ph}");
        assert_eq!(c.full_dims, (w, h));
        assert!(!c.is_full(), "大图基础层不是全分辨率");
        assert!(c.opaque);
        assert_eq!(c.bytes, buf.len() as u64);
        assert_eq!(c.path, path);
    }

    #[test]
    fn detail_layer_is_full_resolution_and_capped_for_huge() {
        // 2000×1200 超过 MAX_EDGE，但未超过全量细节上限 → 细节层应为 2000×1200 全分辨率
        let (w, h) = (2000u32, 1200u32);
        let img = image::RgbImage::from_fn(w, h, |x, y| {
            image::Rgb([(x % 256) as u8, (y % 256) as u8, 90])
        });
        let mut buf = Vec::new();
        jpeg_encoder::Encoder::new(&mut buf, 80)
            .encode(img.as_raw(), w as u16, h as u16, jpeg_encoder::ColorType::Rgb)
            .unwrap();
        let path = temp_path("detail");
        std::fs::write(&path, &buf).unwrap();
        let base = load_preview(&path).expect("base");
        let detail = load_detail(&path).expect("detail");
        let _ = std::fs::remove_file(&path);
        assert_eq!(base.full_dims, (w, h));
        assert!(!base.is_full());
        assert_eq!(detail.full_dims, (w, h));
        assert_eq!(detail.preview_dims, (w, h));
        assert!(detail.is_full());
        assert_eq!(detail.bytes, buf.len() as u64);

        // 超大图（> 36 MP）细节层封顶 4096，并保持纵横比
        assert_eq!(detail_target_dims(3840, 2160), (3840, 2160));
        assert_eq!(detail_target_dims(7680, 4320), (7680, 4320));
        let (cw, ch) = detail_target_dims(12000, 8000);
        assert_eq!(cw.max(ch), DETAIL_CAP_EDGE);
        assert!((cw as f32 / ch as f32 - 1.5).abs() < 0.01);
    }

    #[test]
    fn detail_trigger_and_pick_layer() {
        let mut base_px = vec![0u8; 100 * 100 * 4];
        for p in base_px.chunks_exact_mut(4) {
            p[3] = 255;
        }
        let base = Content {
            bitmap: Bitmap::from_rgba(100, 100, base_px).unwrap(),
            preview_dims: (100, 100),
            full_dims: (400, 400),
            bytes: 10,
            opaque: true,
            premul: None,
            path: PathBuf::from("a.png"),
        };
        // 100 * 0.92 = 92：低于阈值不要细节层，超过才要
        assert!(!wants_detail(&base, 90.0, 90.0));
        assert!(wants_detail(&base, 96.0, 80.0));
        assert!(wants_detail(&base, 80.0, 96.0));
        let base_layer = Layer::new(Arc::new(base));
        let det_px = vec![255u8; 400 * 400 * 4];
        let detail = Content {
            bitmap: Bitmap::from_rgba(400, 400, det_px).unwrap(),
            preview_dims: (400, 400),
            full_dims: (400, 400),
            bytes: 10,
            opaque: true,
            premul: None,
            path: PathBuf::from("a.png"),
        };
        let det_layer = Layer::new(Arc::new(detail));
        // 放大后才切到细节层；未放大时仍用基础层
        let picked = pick_layer(&base_layer, Some(&det_layer), 96.0, 96.0);
        assert_eq!(picked.content.preview_dims, (400, 400));
        let picked = pick_layer(&base_layer, Some(&det_layer), 60.0, 60.0);
        assert_eq!(picked.content.preview_dims, (100, 100));
    }

    #[test]
    fn layout_uses_original_dims_for_true_scale() {
        let area = Rect::new(0.0, 0.0, 1000.0, 700.0);
        let full = (3840u32, 2160u32);
        let fit = fit_scale(area, full);
        // 适应窗口时整幅图占满内框的一边
        let lay = layout(area, full, 1.0, (0.0, 0.0));
        let inner = area.inset(FIT_PAD, FIT_PAD);
        assert!((lay.img.w - inner.w).abs() < 0.01 || (lay.img.h - inner.h).abs() < 0.01);
        // 1:1（每个图像像素 1 逻辑像素，pixel_scale=1）时图宽应正好 3840
        let lay100 = layout(area, full, 1.0 / fit, (0.0, 0.0));
        assert!((lay100.img.w - 3840.0).abs() < 0.05, "1:1 width {}", lay100.img.w);
    }

    #[test]
    fn preview_icc_bad_profile_keeps_pixels() {
        // ICC 本体解析/变换的单测在 icc.rs；这里确认没有 profile 时原样输出
        let px = vec![200u8, 120, 60, 77];
        let out = apply_preview_icc(px.clone(), 1, None);
        assert_eq!(out, px);
        assert!(crate::icc::Icc::from_bytes(b"not an icc profile").is_none());
        assert!(crate::icc::Icc::from_bytes(&[0u8; 160]).is_none());
    }

    #[test]
    fn cache_checks_file_stamp() {
        let path = temp_path("cache");
        std::fs::write(&path, b"one").unwrap();
        let content = Arc::new(Content {
            bitmap: Bitmap::from_rgba(1, 1, vec![255, 0, 0, 255]).unwrap(),
            preview_dims: (1, 1),
            full_dims: (1, 1),
            bytes: 3,
            opaque: true,
            premul: None,
            path: path.clone(),
        });
        let mut cache = Cache::new();
        cache.put(path.clone(), content.clone());
        assert!(cache.get(&path).is_some());
        // 文件变了（大小不同）→ 缓存作废
        std::fs::write(&path, b"two-longer").unwrap();
        assert!(cache.get(&path).is_none());
        let _ = std::fs::remove_file(&path);
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn watermark_preview_layer_draws_on_base() {
        let (w, h) = (240u32, 160u32);
        let base_rgba = vec![40u8; (w * h * 4) as usize]
            .chunks_exact(4)
            .flat_map(|_| [40u8, 60, 90, 255])
            .collect::<Vec<u8>>();
        let base = Content {
            bitmap: Bitmap::from_rgba(w, h, base_rgba.clone()).unwrap(),
            preview_dims: (w, h),
            full_dims: (w, h),
            bytes: 123,
            opaque: true,
            premul: None,
            path: PathBuf::from("x.jpg"),
        };
        let mut s = Settings::default();
        s.wm_on = true;
        s.wm_text = String::from("SpryPic");
        s.wm_size = 20;
        s.wm_opacity = 80;
        s.wm_color = 0xFFFFFF;
        let out = make_wm_content(&base, &s, "x");
        assert_eq!(out.preview_dims, (w, h));
        assert!(out.opaque);
        assert_eq!(out.bytes, 123);
        assert_ne!(out.bitmap.rgba(), base_rgba.as_slice(), "watermark should change pixels");
    }

    #[test]
    fn watermark_hash_includes_font() {
        let mut a = Settings::default();
        a.wm_font = String::from("Arial");
        let mut b = a.clone();
        b.wm_font = String::from("SimSun");
        assert_ne!(wm_hash(&a, "x"), wm_hash(&b, "x"), "换水印字体应触发预览重算");
    }
}
