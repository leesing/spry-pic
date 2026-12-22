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
const FIT_PAD: f32 = 24.0;
const RADIUS: f32 = 12.0;
const ZOOM_MIN: f32 = 1.0;
const ZOOM_MAX: f32 = 8.0;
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
    preview_dims: (u32, u32),
    bytes: u64,
    opaque: bool,
    /// 非不透明源：预乘 alpha 的 RGBA，供重采样走整数快路径
    premul: Option<Vec<u8>>,
    /// 来源文件路径（水印预览沿用原图路径）
    path: PathBuf,
}

impl Content {
    fn estimated_bytes(&self) -> usize {
        let (w, h) = self.preview_dims;
        let base = (w as usize).saturating_mul(h as usize).saturating_mul(4);
        if self.premul.is_some() { base * 2 } else { base }
    }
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
    // AVIF（压缩输出结果）：image crate 不带 AV1 解码器，走 avif-decode（rav1d）
    if crate::avif::is_avif(&bytes) {
        let (w, h, rgba) = crate::avif::decode_rgba(&bytes)?;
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
        return Ok(Arc::new(content_from_rgba(raw, pw, ph, nbytes, path.clone(), None)?));
    }
    let (fmt, _dims, orientation) = probe_image(&bytes)?;

    // JPEG 走降采样 IDCT：只解预览需要的大小；失败再退回通用路径
    if fmt == image::ImageFormat::Jpeg {
        if let Ok(c) = decode_jpeg_preview(&bytes, path, nbytes, orientation) {
            return Ok(Arc::new(c));
        }
    }
    let _ = orientation;
    let c = decode_generic(&bytes, path, nbytes)?;
    Ok(Arc::new(c))
}

/// JPEG 预览：zune-jpeg 的 DCT 降采样（1/8 ~ 7/8）直接解到目标尺寸附近。
fn decode_jpeg_preview(
    bytes: &[u8],
    path: &PathBuf,
    nbytes: u64,
    orientation: image::metadata::Orientation,
) -> Result<Content, String> {
    use zune_jpeg::zune_core::bytestream::ZCursor;
    use zune_jpeg::zune_core::colorspace::ColorSpace;
    use zune_jpeg::zune_core::options::DecoderOptions;
    use zune_jpeg::{JpegDecoder, JpegScale};

    let opts = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::RGBA);
    let mut dec = JpegDecoder::new_with_options(ZCursor::new(bytes), opts);
    dec.decode_headers()
        .map_err(|e| format!("jpeg header: {e:?}"))?;
    let info = dec.info().ok_or_else(|| String::from("jpeg info"))?;
    let (w, h) = (info.width as u32, info.height as u32);
    if w == 0 || h == 0 {
        return Err(String::from("jpeg empty"));
    }
    let maxe = w.max(h);
    let target = MAX_EDGE.min(maxe);

    let candidates: [(JpegScale, u32); 7] = [
        (JpegScale::Eighth, 1),
        (JpegScale::Quarter, 2),
        (JpegScale::ThreeEighths, 3),
        (JpegScale::Half, 4),
        (JpegScale::FiveEighths, 5),
        (JpegScale::ThreeQuarters, 6),
        (JpegScale::SevenEighths, 7),
    ];
    let scale = if maxe <= MAX_EDGE {
        None
    } else {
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
    content_from_rgba(raw, pw, ph, nbytes, path.clone(), Some(true))
}

/// 通用解码路径（PNG / WebP / GIF / BMP / TIFF / ICO，以及 JPEG 兜底）。
fn decode_generic(bytes: &[u8], path: &PathBuf, nbytes: u64) -> Result<Content, String> {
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
    let maxe = w.max(h);
    let rgba = if maxe > MAX_EDGE {
        img.thumbnail(MAX_EDGE, MAX_EDGE).to_rgba8()
    } else {
        img.to_rgba8()
    };
    let (pw, ph) = rgba.dimensions();
    content_from_rgba(rgba.into_raw(), pw, ph, nbytes, path.clone(), None)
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
    bytes: u64,
    path: PathBuf,
    opaque_hint: Option<bool>,
) -> Result<Content, String> {
    let opaque = opaque_hint
        .unwrap_or_else(|| raw.chunks_exact(4).all(|p| p[3] == 255));
    let premul = if opaque { None } else { Some(premultiply(&raw)) };
    let bitmap = Bitmap::from_rgba(w, h, raw).ok_or_else(|| String::from(t("解码失败")))?;
    Ok(Content {
        bitmap,
        preview_dims: (w, h),
        bytes,
        opaque,
        premul,
        path,
    })
}

/// 预览水印层：在已解码的原图预览上应用当前水印设置。
fn make_wm_content(base: &Content, settings: &Settings, stem: &str) -> Arc<Content> {
    let (w, h) = base.preview_dims;
    let raw = base.bitmap.rgba().to_vec();
    let Some(img) = image::RgbaImage::from_raw(w, h, raw) else {
        return Arc::new(Content {
            bitmap: base.bitmap.clone(),
            preview_dims: base.preview_dims,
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
        bytes: base.bytes,
        opaque,
        premul,
        path: base.path.clone(),
    })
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
            tx,
            |job: WmJob| MsgKind::Wm(make_wm_content(&job.base, &job.settings, &job.stem)),
        );

        Self {
            theme: Theme::light(),
            before_slot,
            after_slot,
            wm_slot,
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

    /// 暂停 / 停止时回收内存：清掉 LRU 解码缓存、取消排队中的水印重算
    ///（当前显示的两个图层保留，恢复后还能继续看，只是切回旧图需要重新解码）。
    pub fn trim_caches(&mut self) {
        self.cache.clear();
        if self.wm_loading {
            self.wm_slot.cancel();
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
            self.pressing = false;
            self.dragging = false;
            self.drag_mode = None;
            self.before_err = None;
            self.before_loading = false;
            self.before_serial = 0;
            self.cancel_wm(true);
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

    /// 当前显示的缩放百分比（相对原图像素）；还没解码完成时为 None。
    pub fn zoom_percent(&self) -> Option<f32> {
        let area = self.area?;
        let before = self.before.as_ref()?;
        let lay = layout(area, before.content.preview_dims, self.zoom, self.pan);
        let w = before.content.preview_dims.0.max(1) as f32;
        Some((lay.img.w / w * 100.0).round().max(1.0))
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
            }
        }
    }

    pub fn ui(&mut self, ui: &mut Ui<'_>) {
        self.theme = ui.theme();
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
            self.prepare_scaled(area, ui.scale_factor());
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
    }

    fn handle_input(&mut self, ui: &mut Ui<'_>, area: Rect) {
        let pointer = ui.input().pointer;
        let (pressed, down, scroll) = {
            let i = ui.input();
            (i.pressed, i.down, i.scroll)
        };
        let now = ui.elapsed();

        let Some(before) = &self.before else { return };
        let dims = before.content.preview_dims;
        let lay = layout(area, dims, self.zoom, self.pan);
        let inner = lay.inner;

        let hovered = pointer.is_some_and(|(x, y)| area.contains(x, y));
        // 还没有对比层（没压缩结果，也没开实时水印预览）时不画分割线/手柄，也不响应拖动手柄
        let has_after = !self.single && (self.after.is_some() || self.wm_layer.is_some());
        // 中间手柄的圆心（随缩放 / 平移走）；只加水印模式没有手柄
        let handle = if has_after {
            Some((lay.img.x + lay.img.w * self.split, lay.img.y + lay.img.h * 0.5))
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
            let next = (old * (1.0 - scroll * WHEEL_K)).clamp(ZOOM_MIN, ZOOM_MAX);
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
                            let x = ((px - lay.img.x) / lay.img.w.max(1e-3)).clamp(0.0, 1.0);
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
    }

    fn prepare_scaled(&mut self, area: Rect, scale: f32) {
        let Some(before) = &self.before else { return };
        let lay = layout(area, before.content.preview_dims, self.zoom, self.pan);
        let img = lay.img;
        if let Some(before) = self.before.as_mut() {
            before.prepare(img, scale);
        }
        if let Some(after) = self.after.as_mut() {
            after.prepare(img, scale);
        }
        if let Some(wm) = self.wm_layer.as_mut() {
            wm.prepare(img, scale);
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

        let lay = layout(area, before.content.preview_dims, self.zoom, self.pan);
        let img = lay.img;
        let clip = area;
        let split = self.split.clamp(0.0, 1.0);
        let real_after = self.after.as_ref();
        let shown_after = real_after.or(self.wm_layer.as_ref());
        let has_after = shown_after.is_some();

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
                let layer = shown_after.unwrap_or(before);
                let whole = img.intersect(clip);
                if whole.w > 0.0 && whole.h > 0.0 {
                    draw_layer(f, layer, img, whole);
                }
                corner_tag(
                    f,
                    img,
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
                        img,
                        true,
                        t("压缩后"),
                        &human_size(a.content.bytes),
                        clip,
                        theme,
                        true,
                    ),
                    None if self.wm_preview && self.wm_layer.is_some() => {
                        corner_tag(f, img, true, t("水印预览"), "", clip, theme, false)
                    }
                    None => {}
                }
                let tip = if self.zoom > 1.001 {
                    tf("滚轮缩放 · 拖动平移 · {}×  ·  双击复位", &[&format!("{:.1}", self.zoom)])
                } else {
                    String::from(t("滚轮缩放查看细节"))
                };
                draw_hint(f, area, &tip, clip, theme);
                return;
            }

            if let Some(shown) = shown_after {
                // 有对比层（压缩结果或实时水印预览）才分割左右、画手柄与分割线
                let div_x = img.x + img.w * split;
                let left = Rect::new(img.x, img.y, (div_x - img.x).max(0.0), img.h).intersect(clip);
                let right = Rect::new(div_x, img.y, (img.x + img.w - div_x).max(0.0), img.h)
                    .intersect(clip);
                if left.w > 0.0 && left.h > 0.0 {
                    draw_layer(f, before, img, left);
                }
                if right.w > 0.0 && right.h > 0.0 {
                    draw_layer(f, shown, img, right);
                }
                draw_divider(f, div_x, img, clip);
            } else {
                // 未压缩前：整张只显示原图，不需要分割线、手柄和「未处理」徽章
                let whole = img.intersect(clip);
                if whole.w > 0.0 && whole.h > 0.0 {
                    draw_layer(f, before, img, whole);
                }
            }

            // 角标：左侧「原始 <体积>」始终显示；右侧只在有对比层时出现
            corner_tag(
                f,
                img,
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
                    img,
                    true,
                    t("压缩后"),
                    &human_size(a.content.bytes),
                    clip,
                    theme,
                    true,
                ),
                None if shown_after.is_some() => {
                    corner_tag(f, img, true, t("水印预览"), "", clip, theme, false)
                }
                None => {}
            }

            // 底部操作提示（居中胶囊）
            let tip = if self.zoom > 1.001 {
                tf(
                    "滚轮缩放 · 拖动平移 · 拖动圆形手柄对比 · {}×  ·  双击复位",
                    &[&format!("{:.1}", self.zoom)],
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

fn draw_divider(f: &mut Frame<'_>, x: f32, img: Rect, clip: Rect) {
    let top = img.y;
    let h = img.h;
    let black = Color::hex(0x000000);
    // 分割线：3px 浅影 + 1.6px 白线
    f.rect(Rect::new(x - 1.5, top, 3.0, h), black.alpha(24.0 / 255.0));
    f.rect(Rect::new(x - 0.8, top, 1.6, h), Color::hex(0xffffff));

    // 手柄：外发光 + 白盘 + 两圈描边 + 两个尖括号
    let cx = x;
    let cy = img.y + img.h * 0.5;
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
        // 预览长边不超过 MAX_EDGE，且不是原尺寸（走降采样而非全量）
        let (pw, ph) = c.preview_dims;
        assert!(pw.max(ph) <= MAX_EDGE, "preview too large: {pw}x{ph}");
        assert!(pw.max(ph) >= 1000, "preview too small: {pw}x{ph}");
        assert!(pw > ph, "aspect kept: {pw}x{ph}");
        assert!(c.opaque);
        assert_eq!(c.bytes, buf.len() as u64);
        assert_eq!(c.path, path);
    }

    #[test]
    fn cache_checks_file_stamp() {
        let path = temp_path("cache");
        std::fs::write(&path, b"one").unwrap();
        let content = Arc::new(Content {
            bitmap: Bitmap::from_rgba(1, 1, vec![255, 0, 0, 255]).unwrap(),
            preview_dims: (1, 1),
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
