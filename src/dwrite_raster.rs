//! 用 DirectWrite 栅格化字形，替换 egui 默认的 skrifa + vello 路径。
//!
//! # 为什么要有这个
//!
//! egui 自己栅格化字形：skrifa 取轮廓 → harfrust 整形 → vello_cpu 光栅化。
//! 整条链路**不经过 GDI / DirectWrite**，所以：
//!
//! - 只有灰度抗锯齿，没有 ClearType 的子像素渲染，到不了系统原生 UI 那种锐度；
//! - hinting 走 skrifa 的轻量实现，竖笔画的网格吸附不如 DirectWrite 完整。
//!
//! epaint 0.38 开了 [`GlyphRasterizer`] 扩展点，`FontPriority::Highest` 的栅格化器
//! 会在字体解析之前被问话，命中后该字符簇单独成一条 run（**不再走 harfrust 整形**）。
//! 本模块就是那个栅格化器。
//!
//! # 代价：失去整形
//!
//! `Highest` 优先级的 run 是逐簇（grapheme cluster）切分的，绕过 harfrust，
//! 所以 **kerning 与连字会消失**。DirectWrite 侧的 advance 由我们自己算，
//! 必须和字体的度量一致，否则行宽和换行会漂。
//!
//! 对本项目来说这个代价可以接受：界面上以汉字和数字为主，本来就没有拉丁连字，
//! 而 DirectWrite 带来的 hinting 锐度收益是实打实的。
//!
//! # 边界
//!
//! - epaint 的字形图集是单通道覆盖度（alpha），存不下 ClearType 的 RGB 子像素。
//!   所以这里取 ClearType 纹理后**降采样成灰度**：把每个像素的 R/G/B 三个子像素
//!   覆盖度按人眼感知权重加权平均。这是"人眼看到的平均亮度"，比灰度抗锯齿更贴近
//!   系统 UI 的观感，同时仍能跟随主题染色。
//! - 图集是 `is_color = false`，字形会被文字颜色染色，所以 RGB 信息必须丢掉。
//! - DirectWrite 不可用、字体缺失、字形找不到时，一律返回 `None`，
//!   让 egui 原路径接管。

use std::os::windows::ffi::OsStrExt;
use std::sync::Mutex;

use eframe::egui::{
    Color32, ColorImage, FontFamily, FontPriority, GlyphBitmap, GlyphRasterizer,
    GlyphRasterizerRequest, RasterizedGlyph,
};

use windows::core::{ComInterface, PCWSTR};
use windows::Win32::Foundation::BOOL;
use windows::Win32::Graphics::DirectWrite::*;

/// 栅格化器的幂等标识。`Context::add_glyph_rasterizer` 靠它去重，
/// 所以每帧调用都是安全的。
const RASTERIZER_KEY: &str = "picpress::directwrite";

/// 汉字簇的渲染补偿（由 `theme::install_fonts` 设置）。
///
/// - **跟随系统默认**（拉丁 Segoe UI + 汉字雅黑 UI）：雅黑字面比 Segoe 大 22%、
///   基线还沉 1px，所以要缩到 0.91 倍字号、上移 1px 才和拉丁坐齐（实测标定）。
/// - **选了单一系统字体**：中英出自同一份字形表，`em = 字号` 直接渲染就对齐，
///   系数是 1.0 / 0。
static METRIC_SCALE: std::sync::atomic::AtomicU32 =
    std::sync::atomic::AtomicU32::new(0x3f800000); // 1.0f32
static METRIC_Y: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// 设置汉字簇的缩放与基线偏移（物理像素，正值往下）
pub fn set_metrics(scale: f32, y_offset_px: f32) {
    use std::sync::atomic::Ordering;
    METRIC_SCALE.store(scale.max(0.1).to_bits(), Ordering::Relaxed);
    METRIC_Y.store(y_offset_px.to_bits(), Ordering::Relaxed);
}

fn metric_scale() -> f32 {
    f32::from_bits(METRIC_SCALE.load(std::sync::atomic::Ordering::Relaxed))
}

fn metric_y() -> f32 {
    f32::from_bits(METRIC_Y.load(std::sync::atomic::Ordering::Relaxed))
}

/// DirectWrite 侧没有 shaping，kerning 与连字会消失。
/// 汉字和数字本来就没有这些，代价可接受。
///
/// 但拉丁文会退步——比如 "AV" 的字偶间距没了。所以**只接管汉字**，
/// 拉丁文和符号仍走 egui 原路径（保留 harfrust 整形 + kerning）。
///
/// 这也顺带避开了另一个坑：`Highest` 优先级的 run 逐簇切分，
/// 逐簇排版会让 "fi" 这样的连字被拆开。
fn is_cjk(ch: char) -> bool {
    matches!(ch as u32,
        0x2E80..=0x2FFF    // 康熙部首、中日韩符号
        | 0x3000..=0x303F  // 中日韩符号标点
        | 0x3040..=0x30FF  // 平假名、片假名
        | 0x3100..=0x312F  // 注音符号
        | 0x3130..=0x318F  // 谚文兼容字母
        | 0x31C0..=0x31EF  // 中日韩笔画
        | 0x3200..=0x32FF  // 带圈中日韩字母及月份
        | 0x3400..=0x4DBF  // 扩展 A
        | 0x4E00..=0x9FFF  // 基本汉字
        | 0xA000..=0xA4CF  // 彝文
        | 0xAC00..=0xD7AF  // 谚文音节
        | 0xF900..=0xFAFF  // 兼容汉字
        | 0xFF00..=0xFF60  // 全角 ASCII
        | 0xFFE0..=0xFFE6  // 全角符号
        | 0x20000..=0x2A6DF // 扩展 B
        | 0x2A700..=0x2EBEF // 扩展 C-F
        | 0x2F800..=0x2FA1F // 兼容补充
    )
}

/// 一个字体面（DirectWrite 的 `IDWriteFontFace`）及其度量。
struct Face {
    face: IDWriteFontFace,
    /// 每个字形的 advance（设计单位）。
    face1: IDWriteFontFace1,
    /// 字体设计单位每 em。
    upem: u16,
}

impl Face {
    /// 字形 id。返回 `None` 表示这个面没有该字符。
    fn glyph_index(&self, ch: char) -> Option<u16> {
        let cp = ch as u32;
        let mut gi = 0u16;
        unsafe { self.face.GetGlyphIndices(&cp, 1, &mut gi).ok()? };
        // 0 是 .notdef，说明没有这个字形。
        (gi != 0).then_some(gi)
    }

    /// 字形的 advance，单位是物理像素。
    fn advance_px(&self, gi: u16, em_size: f32) -> Option<f32> {
        let mut adv = 0i32;
        unsafe {
            self.face1
                .GetGdiCompatibleGlyphAdvances(em_size, 1.0, None, false, false, 1, &gi, &mut adv)
                .ok()?;
        }
        // GetGdiCompatibleGlyphAdvances 返回的是设计单位，不是像素，自己换算。
        Some(adv as f32 * em_size / self.upem as f32)
    }
}

/// 一条字体回退链，按优先级排列。
struct Chain {
    faces: Vec<Face>,
}

impl Chain {
    /// 找第一个有这个字符的面。
    fn face_for(&self, ch: char) -> Option<(&Face, u16)> {
        for f in &self.faces {
            if let Some(gi) = f.glyph_index(ch) {
                return Some((f, gi));
            }
        }
        None
    }
}

/// DirectWrite 的全局状态。
///
/// COM 对象本身是线程安全的，但 `IDWriteFactory` 的创建和字体集合的枚举
/// 走同一套内部缓存，这里用一把大锁统一保护，省去细粒度同步的复杂度。
/// 栅格化本身每帧只发生一次（之后走 epaint 的图集缓存），锁竞争可以忽略。
struct DWrite {
    factory: IDWriteFactory,
    /// 系统字体集合，用来按族名查字面。
    collection: IDWriteFontCollection,
    /// 按「文件#面序号」或「族名@字重」缓存的字面。
    faces: std::collections::HashMap<String, Face>,
}

/// 交给 DirectWrite 栅格化的字体文件（由 `theme::install_fonts` 设置）。
///
/// 用文件而不是族名：设置页里用户可能选任何系统字体，内置字体又没有族名可查。
/// 按文件建面能保证 DirectWrite 和 egui 用的是**同一份字形、同一个面序号**。
#[derive(Clone, Debug)]
pub struct FontFile {
    pub path: std::path::PathBuf,
    /// 字体集（.ttc）里的面序号
    pub index: u32,
}

#[derive(Default)]
struct Sources {
    regular: Option<FontFile>,
    bold: Option<FontFile>,
    /// 族名提示：文件拿不到时（比如内置字体落盘失败）按名字找
    family: Option<String>,
}

static SOURCES: Mutex<Sources> = Mutex::new(Sources {
    regular: None,
    bold: None,
    family: None,
});

/// 设置栅格化用的字体。每次换字体都会调一次。
pub fn set_fonts(regular: Option<FontFile>, bold: Option<FontFile>, family: Option<String>) {
    if let Ok(mut s) = SOURCES.lock() {
        s.regular = regular;
        s.bold = bold;
        s.family = family;
    }
}

/// 回退链上的一个候选：具体文件，或系统字体族名 + 字重
#[derive(Clone)]
enum Source {
    File(FontFile),
    Family(String, u32),
}

/// 拼回退链：主字体 → 汉字兜底（雅黑 UI）→ 符号兜底。
///
/// 和 `theme::install_fonts` 装进 egui 的家族一一对应：主字体缺字时，
/// egui 那边落到 cjk/symbol，这边也必须落到同一个字体，不然同一个字
/// 在两条路径上长得不一样。
fn fallback_chain(bold: bool) -> Vec<Source> {
    let (regular, bold_file, family) = {
        let Ok(s) = SOURCES.lock() else {
            return Vec::new();
        };
        (s.regular.clone(), s.bold.clone(), s.family.clone())
    };

    let mut out: Vec<Source> = Vec::new();
    let primary = if bold {
        bold_file.clone().or_else(|| regular.clone())
    } else {
        regular.clone()
    };
    match (&primary, &family) {
        (Some(f), _) => out.push(Source::File(f.clone())),
        (None, Some(fam)) => {
            out.push(Source::Family(fam.clone(), if bold { 700 } else { 400 }))
        }
        _ => {}
    }

    // 汉字兜底：主字体没有这个字时落到雅黑 UI
    out.push(Source::Family(
        String::from("Microsoft YaHei UI"),
        if bold { 700 } else { 400 },
    ));
    if bold {
        // 粗体缺字退回常规体，和 egui 那边的家族顺序一致
        if let Some(f) = regular.clone() {
            out.push(Source::File(f));
        }
        out.push(Source::Family(String::from("Microsoft YaHei UI"), 400));
    }
    // 符号兜底（⚠ ⓘ 这类）
    out.push(Source::Family(String::from("Segoe UI Symbol"), 400));
    out
}

impl DWrite {
    fn new() -> Option<Self> {
        unsafe {
            let factory: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED).ok()?;
            let mut collection = None;
            factory
                .GetSystemFontCollection(&mut collection, false)
                .ok()?;
            let collection = collection?;
            Some(Self {
                factory,
                faces: Default::default(),
                collection,
            })
        }
    }

    /// 取一个字体面（按回退链上的候选，命中后缓存）
    fn face(&mut self, src: &Source) -> Option<&Face> {
        let key = match src {
            Source::File(f) => format!("f:{}#{}", f.path.display(), f.index),
            Source::Family(n, w) => format!("n:{n}@{w}"),
        };
        if !self.faces.contains_key(&key) {
            let loaded = match src {
                Source::File(f) => load_file_face(&self.factory, f),
                Source::Family(n, w) => self.load_family_face(n, *w),
            };
            let face = loaded?;
            self.faces.insert(key.clone(), face);
        }
        self.faces.get(&key)
    }

    /// 按「系统族名 + 字重」从系统字体集合里取面（兜底用）
    fn load_family_face(&self, family: &str, weight: u32) -> Option<Face> {
        unsafe {
            let mut index = 0u32;
            let mut exists = BOOL(0);
            let name: Vec<u16> = family.encode_utf16().chain(std::iter::once(0)).collect();
            self.collection
                .FindFamilyName(PCWSTR(name.as_ptr()), &mut index, &mut exists)
                .ok()?;
            if exists.0 == 0 {
                return None;
            }
            let fam = self.collection.GetFontFamily(index).ok()?;
            // 族里按字重/字形排了多个 face，挑字重和字形都匹配的那个。
            for i in 0..fam.GetFontCount() {
                let font = fam.GetFont(i).ok()?;
                if font.GetWeight().0 as u32 == weight
                    && font.GetStyle() == DWRITE_FONT_STYLE_NORMAL
                {
                    let face = font.CreateFontFace().ok()?;
                    let face1: IDWriteFontFace1 = face.cast().ok()?;
                    let mut metrics = DWRITE_FONT_METRICS::default();
                    face.GetMetrics(&mut metrics);
                    return Some(Face {
                        face,
                        face1,
                        upem: metrics.designUnitsPerEm,
                    });
                }
            }
            None
        }
    }
}

/// 按「字体文件 + 面序号」建字形面。
///
/// 这条路是主路径：设置页里选的任何系统字体、或者落到磁盘的内置字体，
/// 都由它直接按文件打开，不经过系统字体集合——用户装了但没重启、
/// 或者字体在用户目录（不在系统注册表里）时也能用。
fn load_file_face(factory: &IDWriteFactory, f: &FontFile) -> Option<Face> {
    unsafe {
        let wide: Vec<u16> = f
            .path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let file = factory
            .CreateFontFileReference(PCWSTR(wide.as_ptr()), None)
            .ok()?;
        let face = factory
            .CreateFontFace(
                DWRITE_FONT_FACE_TYPE_TRUETYPE,
                &[Some(file)],
                f.index,
                DWRITE_FONT_SIMULATIONS_NONE,
            )
            .ok()?;
        let face1: IDWriteFontFace1 = face.cast().ok()?;
        let mut metrics = DWRITE_FONT_METRICS::default();
        face.GetMetrics(&mut metrics);
        if metrics.designUnitsPerEm == 0 {
            return None;
        }
        Some(Face {
            face,
            face1,
            upem: metrics.designUnitsPerEm,
        })
    }
}

/// 全局单例。`OnceLock` 保证只初始化一次。
static DWRITE: std::sync::OnceLock<Option<Mutex<DWrite>>> = std::sync::OnceLock::new();

fn with_dwrite<T>(f: impl FnOnce(&mut DWrite) -> T) -> Option<T> {
    let cell = DWRITE.get_or_init(|| DWrite::new().map(Mutex::new));
    let mut guard = cell.as_ref()?.lock().ok()?;
    Some(f(&mut guard))
}

/// 把 DirectWrite 的 ClearType 子像素纹理降采样成单通道覆盖度。
///
/// ClearType 每物理像素有 R/G/B 三个子像素，各自是一个覆盖度。
/// 直接取某一个通道会让字形偏色；取平均又会糊掉细节。
/// 这里按人眼对三原色的相对敏感度加权（近似 CIE 的 L/M/S 响应），
/// 得到的就是人眼看到的平均亮度。
///
/// 另外，`to_atlas_color` 之后还会做 `2c - c²` 的锐化，
/// 所以这里保持线性，不额外做锐化。
fn downsample_cleartype(buf: &[u8], width: usize, height: usize) -> Vec<u8> {
    // 人眼亮度感知权重（R=0.30, G=0.59, B=0.11）。
    const W: [f32; 3] = [0.30, 0.59, 0.11];
    let mut out = vec![0u8; width * height];
    for y in 0..height {
        for x in 0..width {
            let base = (y * width + x) * 3;
            let r = buf[base] as f32;
            let g = buf[base + 1] as f32;
            let b = buf[base + 2] as f32;
            let lum = (r * W[0] + g * W[1] + b * W[2]) / 255.0;
            out[y * width + x] = (lum.clamp(0.0, 1.0) * 255.0).round() as u8;
        }
    }
    out
}

/// 栅格化一个字符簇。
fn rasterize(request: &GlyphRasterizerRequest<'_>) -> Option<RasterizedGlyph> {
    // 只接管汉字。拉丁文走 egui 原路径，保留 harfrust 的 kerning 与连字。
    let ch = request.cluster.chars().next()?;
    if !is_cjk(ch) {
        return None;
    }
    // 多字符簇（带组合符号）交给 egui 处理。
    if request.cluster.chars().count() != 1 {
        return None;
    }

    let font_size_px = request.font_size_px;
    if font_size_px <= 0.0 || !font_size_px.is_finite() {
        return None;
    }

    // DirectWrite 路径绕过了 epaint 的 FontTweak，缩放和基线偏移得自己来。
    //
    // em 取整到整数物理像素：hinting 在非整数 em 上会把墨迹盒收缩一截，
    // 墨迹高度就跟 egui 原路径对不上了（见 [`DW_CJK_SCALE`] 的实测表）。
    let em_size = (font_size_px * metric_scale()).round().max(1.0);

    // 字体族 → 回退链。粗体族是 egui 里的自定义族。
    let is_bold = matches!(&request.family, FontFamily::Name(n) if &**n == "bold");
    let specs = fallback_chain(is_bold);

    with_dwrite(|dw| {
        // 构造回退链：第一个有这个字符的面胜出。
        let mut chain = Chain { faces: Vec::new() };
        for spec in &specs {
            if let Some(face) = dw.face(spec) {
                chain.faces.push(Face {
                    face: face.face.clone(),
                    face1: face.face1.clone(),
                    upem: face.upem,
                });
            }
        }
        if chain.faces.is_empty() {
            return None;
        }
        let (face, gi) = chain.face_for(ch)?;

        let advance_px = face.advance_px(gi, em_size)?;

        // 渲染。baseline origin 放在 (0,0)，稍后按 bounds 换算偏移。
        let glyph_indices = [gi];
        let glyph_advances = [0.0f32];
        let run = DWRITE_GLYPH_RUN {
            fontFace: std::mem::ManuallyDrop::new(Some(face.face.clone())),
            fontEmSize: em_size,
            glyphCount: 1,
            glyphIndices: glyph_indices.as_ptr(),
            glyphAdvances: glyph_advances.as_ptr(),
            glyphOffsets: std::ptr::null(),
            isSideways: BOOL(0),
            bidiLevel: 0,
        };

        unsafe {
            let analysis = dw
                .factory
                .CreateGlyphRunAnalysis(
                    &run,
                    1.0,
                    None,
                    DWRITE_RENDERING_MODE_NATURAL,
                    DWRITE_MEASURING_MODE_NATURAL,
                    0.0,
                    0.0,
                )
                .ok()?;

            // ClearType 纹理带 RGB 子像素，抗锯齿模式下这是唯一有内容的纹理类型。
            let bounds = analysis.GetAlphaTextureBounds(DWRITE_TEXTURE_CLEARTYPE_3x1).ok()?;
            let width = (bounds.right - bounds.left) as usize;
            let height = (bounds.bottom - bounds.top) as usize;
            if width == 0 || height == 0 || width > 512 || height > 512 {
                return None;
            }

            let mut buf = vec![0u8; width * height * 3];
            analysis
                .CreateAlphaTexture(DWRITE_TEXTURE_CLEARTYPE_3x1, &bounds, &mut buf)
                .ok()?;

            let coverage = downsample_cleartype(&buf, width, height);

            // bounds 是相对 baseline origin 的。转成"字形原点 → 图像左上角"的偏移：
            // x 取 bounds.left（字形左侧边距），y 取 bounds.top（基线之上的高度）。
            let offset_px = eframe::egui::vec2(bounds.left as f32, bounds.top as f32);

            // 基线偏移。汉字比拉丁沉，这里上提一点跟数字坐齐。
            // 数值是实测标定的（见 [`DW_CJK_Y_OFFSET_PX`]）。
            let offset_px = eframe::egui::vec2(offset_px.x, offset_px.y + metric_y());

            // 覆盖度放在 alpha：epaint 的 `to_atlas_color` 只看 alpha 通道。
            let pixels: Vec<Color32> = coverage
                .iter()
                .map(|&c| Color32::from_white_alpha(c))
                .collect();
            let image = ColorImage::new([width, height], pixels);

            Some(RasterizedGlyph {
                bitmap: GlyphBitmap {
                    image,
                    offset_px,
                    is_color: false,
                },
                advance_px,
            })
        }
    })?
}

/// 装上 DirectWrite 栅格化器。
///
/// 幂等：同一个 key 重复安装是空操作，所以每帧调用都行。
///
/// 设环境变量 `PICPRESS_NO_DWRITE=1` 可以不装——留着做 A/B 对照，
/// 同一份 exe 就能截出「走 DirectWrite」和「走 egui 原路径」两张图。
pub fn install(ctx: &eframe::egui::Context) {
    if std::env::var_os("PICPRESS_NO_DWRITE").is_some() {
        return;
    }
    let rasterizer = GlyphRasterizer::new(RASTERIZER_KEY, rasterize)
        .with_priority(FontPriority::Highest);
    ctx.add_glyph_rasterizer(rasterizer);
}
