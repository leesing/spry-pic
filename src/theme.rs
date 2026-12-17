//! 主题：配色、字体、全局样式。
//!
//! 两个要点：
//!
//! 1. **深色/浅色两套样式同时写好**。egui 0.38 把 Style 按主题分开存，
//!    用 `style_mut_of(Theme, ...)` 各写各的——这样切换主题只是换一个指针，
//!    不需要重建样式，也不会出现"两套样式被写成同一套"的错乱。
//! 2. **中文字体从系统读**，不打包进二进制（雅黑/等线动辄十几 MB 到几十 MB）。
//!
//! 关于字体渲染：egui 用 skrifa 自己把字形栅格化成一张纹理再贴出来，
//! 全程不经过 GDI / DirectWrite，所以 MacType 那类挂钩渲染引擎的工具有效不了——
//! 这不是配置问题，是渲染路径不同。能做的是把 egui 自己的参数调对：
//! 关掉 subpixel binning（每个字形按 1/4 像素偏移各渲染一份，边界更糊），
//! 保留 hinting（把字形边缘对齐像素），并优先用雅黑这种为屏幕小字号设计的字体。
//!
//! 文字发虚的真正机制（查 epaint 源码后确认）：
//! egui 把灰度抗锯齿做好的字形放进一张图集，**用双线性采样贴出来**。
//! 只要字形落在半像素上，采样就会在相邻 texel 之间插值——抗锯齿已经做过的边缘
//! 被再糊一次。所以锐利的前提是「字形最终落在整数物理像素上」，有三个条件：
//!
//! 1. **字号是整数物理像素**：字形高度正比于字号 × 物理像素比，见 [`quantize_size`]。
//! 2. **横向位置是整数**：关掉 subpixel binning，字形按整数像素横坐标落位。
//! 3. **hinting 要真的吸附网格**：默认的 `preserve_linear_metrics: true` 会保留
//!    原始度量，竖笔画被摊在两个像素之间，笔画边缘就糊。见 [`face_tweak`]。
//!
//! 另有一条 egui 做不到的事：它只有灰度抗锯齿，没有 ClearType 的 RGB 子像素渲染，
//! 所以再怎么调也到不了系统原生 UI 那种锐度。要突破只能自己写 DirectWrite 栅格化器。

use eframe::egui::{self, Color32, CornerRadius, Stroke, Vec2};
use std::sync::atomic::{AtomicU32, Ordering};

#[derive(Clone, Copy)]
pub struct Palette {
    pub bg: Color32,
    pub panel: Color32,
    pub panel_alt: Color32,
    pub stroke: Color32,
    pub text: Color32,
    pub text_dim: Color32,
    pub accent: Color32,
    pub good: Color32,
    pub bad: Color32,
    pub warn: Color32,
    pub input_bg: Color32,
    pub hover: Color32,
    pub active: Color32,
    pub selection: Color32,
}

/// 默认强调色（用户选"跟随系统"但读不到系统色时也用它）
pub const DEFAULT_ACCENT_DARK: Color32 = Color32::from_rgb(0x5B, 0x8C, 0xFF);
pub const DEFAULT_ACCENT_LIGHT: Color32 = Color32::from_rgb(0x2F, 0x6B, 0xFF);

/// 强调色候选，给界面上的色板用
pub const ACCENT_SWATCHES: [Color32; 6] = [
    Color32::from_rgb(0x2F, 0x6B, 0xFF), // 蓝
    Color32::from_rgb(0x7A, 0x5A, 0xF8), // 紫
    Color32::from_rgb(0x18, 0x9A, 0x70), // 绿
    Color32::from_rgb(0xE0, 0x7A, 0x1F), // 橙
    Color32::from_rgb(0xD3, 0x3A, 0x40), // 红
    Color32::from_rgb(0x0E, 0x8F, 0xB5), // 青
];

impl Palette {
    const DARK_BASE: Palette = Palette {
        bg: Color32::from_rgb(0x0E, 0x10, 0x14),
        panel: Color32::from_rgb(0x14, 0x17, 0x1D),
        panel_alt: Color32::from_rgb(0x1A, 0x1E, 0x26),
        stroke: Color32::from_rgb(0x26, 0x2B, 0x35),
        text: Color32::from_rgb(0xE7, 0xEA, 0xF0),
        text_dim: Color32::from_rgb(0xA9, 0xB2, 0xC2),
        accent: DEFAULT_ACCENT_DARK,
        good: Color32::from_rgb(0x35, 0xC2, 0x8E),
        bad: Color32::from_rgb(0xE5, 0x48, 0x4D),
        warn: Color32::from_rgb(0xE5, 0xA8, 0x3B),
        input_bg: Color32::from_rgb(0x1E, 0x22, 0x2B),
        hover: Color32::from_rgb(0x24, 0x29, 0x34),
        active: Color32::from_rgb(0x2C, 0x32, 0x40),
        selection: Color32::from_rgb(0x1F, 0x2A, 0x45),
    };

    const LIGHT_BASE: Palette = Palette {
        bg: Color32::from_rgb(0xF4, 0xF5, 0xF8),
        panel: Color32::from_rgb(0xFF, 0xFF, 0xFF),
        panel_alt: Color32::from_rgb(0xF7, 0xF8, 0xFA),
        stroke: Color32::from_rgb(0xE2, 0xE5, 0xEB),
        text: Color32::from_rgb(0x19, 0x1C, 0x23),
        text_dim: Color32::from_rgb(0x4B, 0x53, 0x62),
        accent: DEFAULT_ACCENT_LIGHT,
        good: Color32::from_rgb(0x18, 0x9A, 0x70),
        bad: Color32::from_rgb(0xD3, 0x3A, 0x40),
        warn: Color32::from_rgb(0xB8, 0x7A, 0x12),
        input_bg: Color32::from_rgb(0xF2, 0xF3, 0xF6),
        hover: Color32::from_rgb(0xEC, 0xEE, 0xF3),
        active: Color32::from_rgb(0xE0, 0xE4, 0xEC),
        selection: Color32::from_rgb(0xE4, 0xEC, 0xFF),
    };

    /// `accent` 为 None 时用该主题的默认强调色；
    /// 选中行的底色跟着强调色调出来，不然蓝配紫会很脏。
    pub fn of(dark: bool, accent: Option<Color32>) -> Self {
        let mut p = if dark { Self::DARK_BASE } else { Self::LIGHT_BASE };
        if let Some(a) = accent {
            p.accent = a;
        }
        p.selection = mix(p.panel_alt, p.accent, if dark { 0.22 } else { 0.14 });
        p
    }
}

fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let f = |x: u8, y: u8| (x as f32 * (1.0 - t) + y as f32 * t).round() as u8;
    Color32::from_rgb(
        f(a.r(), b.r()),
        f(a.g(), b.g()),
        f(a.b(), b.b()),
    )
}

/// 当前物理像素比（1 个 point 换多少物理像素）。
///
/// Windows 上是系统缩放比例（100% → 1.0，150% → 1.5）。字号量化要用它，
/// 每帧同步一次。
static PIXELS_PER_POINT: AtomicU32 = AtomicU32::new(1.0f32.to_bits());

/// 同步当前物理像素比。字号量化依赖它，ppp 变了要重新写一次样式。
pub fn set_pixels_per_point(p: f32) {
    PIXELS_PER_POINT.store(p.to_bits(), Ordering::Relaxed);
}

fn pixels_per_point() -> f32 {
    f32::from_bits(PIXELS_PER_POINT.load(Ordering::Relaxed))
}

/// 把字号吸附到整数物理像素。
///
/// 字形高度正比于「字号 × 物理像素比」。比值不是整数时，字形本身就是半像素高的，
/// 而 egui 的字体图集用双线性采样贴出来 —— 半像素的边缘被再插值一次，就是发虚。
/// 这里先把字号落到整数物理像素上，字形才可能是整数高的。
///
/// 注意：返回的是 point 数（egui 的字号单位），只是它乘上 ppp 之后正好是整数。
pub fn quantize_size(size_pt: f32) -> f32 {
    let ppp = pixels_per_point();
    if ppp <= 0.0 || !ppp.is_finite() {
        return size_pt;
    }
    let px = (size_pt * ppp).round();
    if px < 1.0 {
        return size_pt;
    }
    px / ppp
}

/// 界面的字号阶梯（point）。
///
/// 从小到大每档差 1 point，界面上只用这六档，不写零散数字。
/// 差一级在屏幕上看得出来，而逐处微调会让层级感散掉——
/// 所以调字号一律改这里，整档往上移，界面才保持一致。
///
/// | 档位 | 用途 |
/// |---|---|
/// | [`HINT`] | 提示性说明、状态描述，最小的一档 |
/// | [`LABEL`] | 字段名、参数分组标签 |
/// | [`BODY`] | 正文 |
/// | [`BUTTON`] | 按钮文字、文件名 |
/// | [`TITLE`] | 区域标题（队列 / 压缩设置 / 设置） |
/// | [`HERO`] | 对比区空状态的主提示 |
///
/// 另有 [`ADD_BTN`]：「添加图片 / 添加文件夹」比普通按钮再大一号，
/// 是队列区唯一的主动作，值得多抢一点注意力。
///
/// 这份阶梯是给后面「统一调一档」用的尺子：现在界面上的字号还散在各处写着
/// 具体数字，等哪天要整体放大/缩小，把它们换成本模块的常量就行。
#[allow(dead_code)]
pub mod size {
    /// 最小的非装饰文字（次要说明、摘要）——12 起步，不再用 11
    pub const HINT: f32 = 12.0;
    /// 字段名、参数分组标签
    pub const LABEL: f32 = 13.0;
    /// 正文
    pub const BODY: f32 = 13.0;
    /// 按钮文字、文件名
    pub const BUTTON: f32 = 13.0;
    /// 卡片标题 / 区域标题
    pub const TITLE: f32 = 14.0;
    /// 区域大标题（队列 / 参数方案）
    pub const HEADING: f32 = 16.0;
    /// 空状态主提示（预览大拖放区）
    pub const HERO: f32 = 19.0;
    /// 「添加图片 / 添加文件夹」按钮
    pub const ADD_BTN: f32 = 14.0;
}

/// 正文/次要文字用它取字号（自动量化到整数物理像素）
pub fn font(size_pt: f32) -> egui::FontId {
    egui::FontId::new(quantize_size(size_pt), egui::FontFamily::Proportional)
}

/// 每个字面的栅格化微调。
///
/// - `subpixel_binning: false`：开了之后同一个字形会按 1/4 像素的横向偏移各存一份，
///   排版时按小数位置取用 → 采样落在 texel 之间 → 边缘发虚。关掉后横坐标取整。
/// - `preserve_linear_metrics: false`：让 hinting 连竖笔画的宽度也一起吸附到像素网格。
///   默认是保留原始度量，笔画被摊在两个像素之间，小字号下就糊成一团。
/// - `symmetric_rendering: false`：允许字形按落点做非对称微调，横竖笔画都能贴合网格。
/// - `hinting: true`：显式写死，不依赖全局设置。
fn face_tweak() -> egui::FontTweak {
    egui::FontTweak {
        hinting: Some(true),
        hinting_target: epaint::text::HintingTarget::Smooth(epaint::text::SmoothHinting {
            light: false,
            symmetric_rendering: false,
            preserve_linear_metrics: false,
        }),
        subpixel_binning: Some(false),
        ..Default::default()
    }
}

/// 汉字字面的缩放比例。
///
/// DirectWrite 栅格化路径（`dwrite_raster.rs`）绕过了 epaint 的 `FontTweak`，
/// 所以那份路径也得知道这个值 —— 两边共用同一个常量，改一处两处都跟着变。
///
/// 中英混排时汉字「偏高」有两个来源：字面本身比拉丁高，以及回退字体与主字体的
/// 度量不一致。0.88 把汉字墨迹高度收到和拉丁基本一致，基线由 `cjk_tweak()` 的
/// `y_offset_factor` 与 `DW_CJK_Y_DEFAULT` 对齐（FontTweak 的思路）。
pub const CJK_SCALE: f32 = 0.88;

/// 汉字字面的基线偏移因子（负值 = 上移，正值 = 下移）。
///
/// 配合 [`CJK_SCALE`] 让汉字墨迹底边和拉丁基线坐齐、顶边不明显冒头。
/// 同 [`CJK_SCALE`]：DirectWrite 路径要自己应用。
pub const CJK_Y_OFFSET_FACTOR: f32 = -0.07;

/// 汉字字面的微调。
///
/// 依据是量出来的（FreeType 的字形盒，跟 egui 用的 skrifa 是同一套度量），
/// 12px 下：
///
/// | 字形 | 字面高度 | 底边相对基线 |
/// |---|---|---|
/// | Segoe UI `H` / `0` | 9px | 0（正好坐基线） |
/// | 微软雅黑 `永` / `张` | **11px** | **+1px（沉下去）** |
///
/// 也就是**汉字比拉丁字母大 22%，还比基线低一像素**。一行里「38 张」「7.36 MB」
/// 这种数字夹汉字，就会一边大一边小、底边还错开——正是"大小不一致、基线不一致"。
/// 各字号实测字面比在 1.22~1.44 之间，平均 1.30；粗体比值 1.18，规律一致。
///
/// - `scale: 0.88`：把汉字收到和拉丁基本等高（顶边齐平），略大一点点更自然。
/// - `y_offset_factor: -0.07`：配合缩放微调，让底边坐齐基线、顶边不冒头。
///   负值 = 上移（epaint 的约定：正值往下）。
fn cjk_tweak() -> egui::FontTweak {
    egui::FontTweak {
        scale: CJK_SCALE,
        y_offset_factor: CJK_Y_OFFSET_FACTOR,
        ..face_tweak()
    }
}



/// 一个字体面：字节、字体集里的面序号、以及给 DirectWrite 用的文件路径。
pub struct FaceData {
    pub bytes: Vec<u8>,
    pub index: u32,
    pub path: Option<std::path::PathBuf>,
}

struct Chosen {
    regular: FaceData,
    bold: FaceData,
    family: String,
}

/// 安装字体。
///
/// `choice` 为空 = **跟随系统默认**：拉丁 Segoe UI，汉字微软雅黑 UI（Windows 自己的配法）；
/// 否则是设置页里选中的系统字体族名，中英都用它一个。
///
/// 默认为什么是两套字体：汉字比拉丁大 22%，`cjk_tweak()` 把汉字收到 0.88
/// 并上移 0.07 em 之后两者才齐。选了单一系统字体时不需要这套补偿——中英出自同一份
/// 字形表，天然等高。
///
/// 两种情况都要装一份雅黑：默认时它是**汉字主字体**，选系统字体时它是**生僻字兜底**。
pub fn install_fonts(ctx: &egui::Context, choice: &str) {
    use egui::FontFamily;

    let mut fonts = egui::FontDefinitions::default();
    let choice = choice.trim();
    let custom = if choice.is_empty() {
        None
    } else {
        choose_faces(choice)
    };

    // ---- 主字体（拉丁；或者用户选的整套字体）----
    match &custom {
        Some(c) => {
            let mut r = egui::FontData::from_owned(c.regular.bytes.clone());
            r.index = c.regular.index;
            r.tweak = face_tweak();
            fonts
                .font_data
                .insert("main".to_owned(), std::sync::Arc::new(r));

            let mut b = egui::FontData::from_owned(c.bold.bytes.clone());
            b.index = c.bold.index;
            b.tweak = face_tweak();
            fonts
                .font_data
                .insert("main-bold".to_owned(), std::sync::Arc::new(b));
        }
        None => {
            load_system(
                &mut fonts,
                "main",
                &[
                    "C:/Windows/Fonts/segoeui.ttf",
                    "C:/Windows/Fonts/arial.ttf",
                ],
                0,
                face_tweak(),
            );
            load_system(
                &mut fonts,
                "main-bold",
                &[
                    "C:/Windows/Fonts/segoeuib.ttf",
                    "C:/Windows/Fonts/seguisb.ttf",
                    "C:/Windows/Fonts/arialbd.ttf",
                ],
                0,
                face_tweak(),
            );
        }
    }

    // ---- 汉字面（默认时是主汉字字体，选了系统字体时是兜底）----
    let cjk = load_system(
        &mut fonts,
        "cjk",
        &[
            "C:/Windows/Fonts/msyh.ttc",
            "C:/Windows/Fonts/Deng.ttf",
            "C:/Windows/Fonts/simhei.ttf",
            "C:/Windows/Fonts/simsun.ttc",
        ],
        1,
        cjk_tweak(),
    );
    let cjk_bold = load_system(
        &mut fonts,
        "cjk-bold",
        &["C:/Windows/Fonts/msyhbd.ttc", "C:/Windows/Fonts/msyhbd.ttf"],
        1,
        cjk_tweak(),
    );
    let symbol = load_system(
        &mut fonts,
        "symbol",
        &["C:/Windows/Fonts/seguisym.ttf"],
        0,
        face_tweak(),
    );

    // ---- 格式徽标专用：内嵌 Bookman Old Style Bold ----
    // 和界面字体解耦：用户在设置里换字体，徽标也不变
    {
        let mut b = egui::FontData::from_static(include_bytes!(
            "../assets/fonts/BookmanOldStyle-Bold.ttf"
        ));
        b.tweak = face_tweak();
        fonts
            .font_data
            .insert("bookman".to_owned(), std::sync::Arc::new(b));
        fonts.families.insert(
            egui::FontFamily::Name("bookman".into()),
            vec!["bookman".to_owned()],
        );
    }

    // ---- 家族顺序 ----
    let mut proportional: Vec<String> = vec!["main".to_owned()];
    if cjk {
        proportional.push("cjk".to_owned());
    }
    if symbol {
        proportional.push("symbol".to_owned());
    }
    proportional.push("egui-icons".to_owned());
    fonts
        .families
        .insert(FontFamily::Proportional, proportional.clone());

    // 纯拉丁家族：只含主字体（西文），给数字/尺寸这类内容用。
    // 中文家族带了字形缩放和基线微调，混排数字时会显得偏大偏下。
    fonts.families.insert(
        FontFamily::Name("latin".into()),
        vec!["main".to_owned()],
    );

    let mut mono: Vec<String> = vec!["Hack".to_owned(), "main".to_owned()];
    if cjk {
        mono.push("cjk".to_owned());
    }
    if symbol {
        mono.push("symbol".to_owned());
    }
    fonts.families.insert(FontFamily::Monospace, mono);

    let mut bold_list: Vec<String> = vec!["main-bold".to_owned()];
    if cjk_bold {
        bold_list.push("cjk-bold".to_owned());
    }
    bold_list.extend(proportional);
    fonts.families.insert(bold_family(), bold_list);

    // ---- DirectWrite：按字体文件给字形面 ----
    //
    // 它只接管汉字簇，所以"主面"要用汉字那一份：
// 跟随系统时是雅黑 UI（带 0.88 / −0.9px 补偿），选了系统字体时是用户那份（不补偿）。
    #[cfg(target_os = "windows")]
    {
        let (dw_regular, dw_bold, dw_family, scale, offset) = match &custom {
            Some(c) => (
                c.regular.path.clone(),
                c.bold.path.clone(),
                Some(c.family.clone()),
                1.0f32,
                0.0f32,
            ),
            None => {
                let list = crate::fontlist::system();
                let resolved = crate::fontlist::resolve(list, "Microsoft YaHei UI")
                    .or_else(|| crate::fontlist::resolve(list, "Microsoft YaHei"));
                match resolved {
                    Some((reg, bold)) => (
                        Some(reg.path.clone()),
                        Some(bold.map(|b| b.path.clone()).unwrap_or_else(|| reg.path.clone())),
                        Some(reg.family.clone()),
                        DW_CJK_SCALE_DEFAULT,
                        DW_CJK_Y_DEFAULT,
                    ),
                    None => (
                        None,
                        None,
                        Some(String::from("Microsoft YaHei UI")),
                        DW_CJK_SCALE_DEFAULT,
                        DW_CJK_Y_DEFAULT,
                    ),
                }
            }
        };
        crate::dwrite_raster::set_fonts(
            dw_regular.map(|path| crate::dwrite_raster::FontFile { path, index: 0 }),
            dw_bold.map(|path| crate::dwrite_raster::FontFile { path, index: 0 }),
            dw_family,
        );
        crate::dwrite_raster::set_metrics(scale, offset);
    }

    ctx.set_fonts(fonts);
}

/// 汉字面的 DirectWrite 补偿（雅黑 UI 实测：0.88 倍字号、上移 0.9px，和 FontTweak 对齐）
const DW_CJK_SCALE_DEFAULT: f32 = 0.88;
const DW_CJK_Y_DEFAULT: f32 = -0.9;

/// 读系统字体；文件不存在就跳过（不算错误，接着找下一个）
///
/// `index` 用于 .ttc 字体集：0 是常规版，1 通常是 **UI 版**——微软雅黑 UI 的
/// 字面比标准雅黑紧凑一号、横竖笔画更匀，是 Windows 为小字号清晰度专门做的版本。
fn load_system(
    fonts: &mut egui::FontDefinitions,
    key: &str,
    paths: &[&str],
    index: u32,
    tweak: egui::FontTweak,
) -> bool {
    for path in paths {
        if let Ok(bytes) = std::fs::read(path) {
            let mut d = egui::FontData::from_owned(bytes);
            d.index = index;
            d.tweak = tweak;
            fonts
                .font_data
                .insert(key.to_owned(), std::sync::Arc::new(d));
            return true;
        }
    }
    false
}

/// 按用户选择挑字体面；找不到就返回 None，调用方退回系统默认
fn choose_faces(choice: &str) -> Option<Chosen> {
    let list = crate::fontlist::system();
    let (reg, bold) = crate::fontlist::resolve(list, choice)?;
    let regular = read_face(&reg)?;
    let bold_src = bold.unwrap_or_else(|| reg.clone());
    let bold = read_face(&bold_src).unwrap_or_else(|| FaceData {
        bytes: regular.bytes.clone(),
        index: regular.index,
        path: regular.path.clone(),
    });
    Some(Chosen {
        regular,
        bold,
        family: reg.family.clone(),
    })
}

fn read_face(info: &crate::fontlist::FaceInfo) -> Option<FaceData> {
    let bytes = std::fs::read(&info.path).ok()?;
    if bytes.len() < 1024 {
        return None;
    }
    Some(FaceData {
        bytes,
        index: info.index,
        path: Some(info.path.clone()),
    })
}

/// 「粗体」字体族。没装到粗体文件时这个族里只有常规体，效果等同普通文字。
pub fn bold_family() -> egui::FontFamily {
    egui::FontFamily::Name(std::sync::Arc::from("bold"))
}

/// 重点信息用：真·加粗（换字形，不是只提亮颜色）
pub fn bold_font(size: f32) -> egui::FontId {
    egui::FontId::new(quantize_size(size), bold_family())
}

/// HSV → RGB，三个分量都是 0..1。取色面板和彩虹圈都用它。
pub fn hsv(h: f32, s: f32, v: f32) -> egui::Color32 {
    let h = h.rem_euclid(1.0) * 6.0;
    let s = s.clamp(0.0, 1.0);
    let v = v.clamp(0.0, 1.0);
    let i = h.floor() as i32;
    let f = h - i as f32;
    let p = v * (1.0 - s);
    let q = v * (1.0 - s * f);
    let t = v * (1.0 - s * (1.0 - f));
    let (r, g, b) = match i % 6 {
        0 => (v, t, p),
        1 => (q, v, p),
        2 => (p, v, t),
        3 => (p, q, v),
        4 => (t, p, v),
        _ => (v, p, q),
    };
    let to = |x: f32| (x * 255.0).round().clamp(0.0, 255.0) as u8;
    egui::Color32::from_rgb(to(r), to(g), to(b))
}

/// 纯色相（最饱和最亮的那一圈）
pub fn hue_color(h: f32) -> egui::Color32 {
    hsv(h, 1.0, 1.0)
}

/// RGB → HSV，同样是 0..1
pub fn rgb_hsv(c: egui::Color32) -> (f32, f32, f32) {
    let (r, g, b) = (
        c.r() as f32 / 255.0,
        c.g() as f32 / 255.0,
        c.b() as f32 / 255.0,
    );
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let d = max - min;
    let h = if d == 0.0 {
        0.0
    } else if max == r {
        ((g - b) / d).rem_euclid(6.0) / 6.0
    } else if max == g {
        ((b - r) / d + 2.0) / 6.0
    } else {
        ((r - g) / d + 4.0) / 6.0
    };
    let s = if max == 0.0 { 0.0 } else { d / max };
    (h, s, max)
}

/// "#2F6BFF" / "2F6BFF" / "#F6F" 都能认
pub fn parse_hex(s: &str) -> Option<egui::Color32> {
    let t = s.trim().trim_start_matches('#');
    if t.len() != 6 || !t.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let v = u32::from_str_radix(t, 16).ok()?;
    Some(egui::Color32::from_rgb(
        (v >> 16) as u8,
        (v >> 8) as u8,
        v as u8,
    ))
}

/// 把坐标对齐到设备像素。
///
/// 字形是按整像素栅格化的，画的时候如果落在半个像素上，采样一插值就糊了。
/// 字号也用整数，别写 12.5——12.5px 的字形本身就是半像素的，怎么摆都不清。
pub fn snap(ctx: &egui::Context, pos: egui::Pos2) -> egui::Pos2 {
    let s = ctx.pixels_per_point();
    egui::Pos2::new((pos.x * s).round() / s, (pos.y * s).round() / s)
}

/// 一行里混排多段文字（不同字重/字号/颜色）。
///
/// 为什么不用几个 `ui.label` 拼：`Ui::horizontal` 是按**盒子**居中对齐的，不认基线，
/// 一行里 15 号字和 12 号字会一高一低。拼成一个 `LayoutJob` 就只有一条基线，
/// 顺带省掉每个小标签之间的间距。
#[allow(dead_code)]
pub fn mixed_line(
    ui: &egui::Ui,
    runs: &[(&str, egui::FontId, egui::Color32)],
) -> std::sync::Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::default();
    for (text, font, color) in runs {
        job.append(
            text,
            0.0,
            egui::TextFormat {
                font_id: font.clone(),
                color: *color,
                ..Default::default()
            },
        );
    }
    ui.painter().layout_job(job)
}

/// 把主题和强调色写进两套 Style。
///
/// `accent` 传 None 表示深浅各用自己的默认强调色。
pub fn apply_style(ctx: &egui::Context, accent: Option<Color32>) {
    for dark in [true, false] {
        let p = Palette::of(dark, accent);
        let theme = if dark { egui::Theme::Dark } else { egui::Theme::Light };

        ctx.style_mut_of(theme, |style| {
            style.visuals = if dark {
                egui::Visuals::dark()
            } else {
                egui::Visuals::light()
            };

            // 字形栅格化参数：关掉亚像素分箱，字边不再被 1/4 像素的抖动糊开
            style.visuals.text_options.subpixel_binning = false;
            style.visuals.text_options.font_hinting = true;

            {
                let v = &mut style.visuals;
                v.panel_fill = p.panel;
                v.window_fill = p.panel;
                v.extreme_bg_color = p.input_bg;
                v.faint_bg_color = p.panel_alt;
                v.override_text_color = Some(p.text);
                v.selection.bg_fill = p.selection;
                v.selection.stroke = Stroke::new(1.0, p.accent);
                v.window_stroke = Stroke::new(1.0, p.stroke);

                v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, p.stroke);
                v.widgets.noninteractive.fg_stroke = Stroke::new(1.0, p.text);
                // 弹窗（设置页、存预设）的标题条底色，默认是系统灰，和面板不搭
                v.widgets.noninteractive.bg_fill = p.panel_alt;
                v.widgets.noninteractive.weak_bg_fill = p.panel_alt;

                v.widgets.inactive.bg_fill = p.input_bg;
                v.widgets.inactive.weak_bg_fill = p.input_bg;
                v.widgets.inactive.bg_stroke = Stroke::new(1.0, p.stroke);
                v.widgets.inactive.fg_stroke = Stroke::new(1.0, p.text);
                v.widgets.inactive.corner_radius = CornerRadius::same(8);

                v.widgets.hovered.bg_fill = p.hover;
                v.widgets.hovered.weak_bg_fill = p.hover;
                v.widgets.hovered.bg_stroke = Stroke::new(1.0, p.stroke);
                v.widgets.hovered.fg_stroke = Stroke::new(1.0, p.text);
                v.widgets.hovered.corner_radius = CornerRadius::same(8);

                v.widgets.active.bg_fill = p.active;
                v.widgets.active.weak_bg_fill = p.active;
                v.widgets.active.bg_stroke = Stroke::new(1.0, p.accent);
                v.widgets.active.fg_stroke = Stroke::new(1.0, p.text);
                v.widgets.active.corner_radius = CornerRadius::same(8);

                // 下拉展开时的按钮：底色/边框和分段胶囊保持同一套
                v.widgets.open.bg_fill = p.input_bg;
                v.widgets.open.weak_bg_fill = p.input_bg;
                v.widgets.open.bg_stroke = Stroke::new(1.0, p.stroke);
                v.widgets.open.fg_stroke = Stroke::new(1.0, p.text);
                v.widgets.open.corner_radius = CornerRadius::same(8);
            }

            style.spacing.item_spacing = Vec2::new(8.0, 8.0);
            // 下拉框/输入框统一 32 高，和分段胶囊（32）同高；竖向内边距让内容不超过 32
            style.spacing.interact_size.y = 32.0;
            style.spacing.button_padding = Vec2::new(10.0, 4.0);
            style.spacing.scroll.bar_width = 8.0;
            style.text_styles.insert(egui::TextStyle::Body, font(13.0));
            style.text_styles.insert(egui::TextStyle::Button, font(13.0));
            style.text_styles.insert(egui::TextStyle::Small, font(11.0));
        });
    }
}
