//! 数据模型：队列条目、压缩参数、状态机。

// 枚举上的 label/ALL 是给 UI 预留的完整对照表，暂未全部用到
#![allow(dead_code)]

use std::path::PathBuf;

use crate::i18n::t;

/// 「保存到原图同目录」的哨兵值。它是写进配置文件的协议值，不能随界面语言变；
/// 显示给人看时用 `t(OUT_SAME_DIR)`。
pub const OUT_SAME_DIR: &str = "与原图同目录";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ItemStatus {
    Pending,
    Working,
    Done,
    Skipped,
    Failed,
}

impl ItemStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::Pending => t("待处理"),
            Self::Working => t("处理中"),
            Self::Done => t("完成"),
            Self::Skipped => t("已跳过"),
            Self::Failed => t("失败"),
        }
    }
}

pub struct QueueItem {
    pub name: String,
    pub path: Option<PathBuf>,
    /// 原始体积（字节）
    pub src_size: u64,
    /// 结果体积，未处理时为 None
    pub out_size: Option<u64>,
    /// 输出文件路径，处理完才有
    pub out_path: Option<PathBuf>,
    /// 输出像素尺寸
    pub out_dims: Option<(u32, u32)>,
    /// 这份结果是用哪一版参数（`settings_rev`）跑出来的；改过参数后旧结果不再当预览右层
    pub run_rev: Option<u64>,
    /// 处理耗时（毫秒）
    pub ms: Option<u128>,
    /// 实际使用的质量档（PNG 无损档为 100）
    pub quality: Option<u8>,
    /// PNG 调色板量化的实际色数；无损或非 PNG 为 None
    pub colors: Option<u16>,
    /// 处理过程中的说明或错误信息
    pub note: Option<String>,
    pub checked: bool,
    pub status: ItemStatus,
    /// 原图像素尺寸，解码成功才有
    pub dims: Option<(u32, u32)>,
    /// 缩略图纹理
    pub thumb: Option<cpui::Bitmap>,
    /// 已经向后台要过缩略图，别每帧重复发
    pub thumb_req: bool,
    /// 缩略图解码失败（文件损坏 / 不是图片）：不再重试，界面显示占位图标
    pub thumb_failed: bool,
}

impl QueueItem {
    pub fn new(name: String, path: Option<PathBuf>, src_size: u64) -> Self {
        Self {
            name,
            path,
            src_size,
            out_size: None,
            out_path: None,
            out_dims: None,
            run_rev: None,
            ms: None,
            quality: None,
            colors: None,
            note: None,
            checked: true,
            status: ItemStatus::Pending,
            dims: None,
            thumb: None,
            thumb_req: false,
            thumb_failed: false,
        }
    }

    /// 节省比例，0.0 表示还没结果
    pub fn saved_ratio(&self) -> f32 {
        match self.out_size {
            Some(out) if self.src_size > 0 => 1.0 - out as f32 / self.src_size as f32,
            _ => 0.0,
        }
    }

    pub fn reset(&mut self) {
        self.status = ItemStatus::Pending;
        self.out_size = None;
        self.out_path = None;
        self.out_dims = None;
        self.run_rev = None;
        self.ms = None;
        self.quality = None;
        self.colors = None;
        self.note = None;
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CompressMode {
    /// 优先保细节（默认）
    KeepDetail,
    /// 优先小体积
    Smaller,
    /// 指定目标体积
    TargetSize,
}

impl CompressMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::KeepDetail => t("保持清晰"),
            Self::Smaller => t("文件更小"),
            Self::TargetSize => t("指定大小"),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum OutFormat {
    Keep,
    Jpeg,
    Png,
    Webp,
    /// AVIF（ravif 编码，预览用 avif-decode 解码）
    Avif,
}

impl OutFormat {
    pub fn label(self) -> &'static str {
        match self {
            Self::Keep => t("保持原格式"),
            Self::Jpeg => "JPEG",
            Self::Png => "PNG",
            Self::Webp => "WebP",
            Self::Avif => "AVIF",
        }
    }

    pub const ALL: [OutFormat; 5] = [
        OutFormat::Keep,
        OutFormat::Jpeg,
        OutFormat::Png,
        OutFormat::Webp,
        OutFormat::Avif,
    ];
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ResizeMode {
    Pixels,
    Percent,
    LongEdge,
}

impl ResizeMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Pixels => t("按像素"),
            Self::Percent => t("按百分比"),
            Self::LongEdge => t("按长边"),
        }
    }

    pub const ALL: [ResizeMode; 3] = [ResizeMode::Pixels, ResizeMode::Percent, ResizeMode::LongEdge];
}

/// 「按像素」下宽高怎么用。
///
/// 这四种是批量处理里真正会遇到的四种诉求，之前只有「框内适配」一种，
/// 想统一到同一宽度就只能靠猜着填高度。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PxMode {
    /// 装进 宽×高 的框里，比例不变，整张都在框内
    Contain,
    /// 所有图统一到同一个宽度，高度按各自比例算
    Width,
    /// 所有图统一到同一个高度
    Height,
    /// 宽高都按设定值，比例不同会拉伸
    Exact,
}

impl PxMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Contain => t("框内适配"),
            Self::Width => t("统一宽度"),
            Self::Height => t("统一高度"),
            Self::Exact => t("精确宽高"),
        }
    }

    pub fn hint(self) -> &'static str {
        match self {
            Self::Contain => t("缩进 宽×高 的框内，比例不变，整张都能放下"),
            Self::Width => t("宽度统一为设定值，高度按每张各自比例算"),
            Self::Height => t("高度统一为设定值，宽度按每张各自比例算"),
            Self::Exact => t("宽高都按设定值，比例不同的图会被拉伸"),
        }
    }

    /// 该模式下需要用户填哪一边
    pub fn uses_width(self) -> bool {
        matches!(self, Self::Contain | Self::Width | Self::Exact)
    }

    pub fn uses_height(self) -> bool {
        matches!(self, Self::Contain | Self::Height | Self::Exact)
    }

    pub const ALL: [PxMode; 4] = [Self::Contain, Self::Width, Self::Height, Self::Exact];
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Conflict {
    Suffix,
    Overwrite,
    Skip,
}

impl Conflict {
    pub fn label(self) -> &'static str {
        match self {
            Self::Suffix => t("加后缀另存"),
            Self::Overwrite => t("覆盖原图"),
            Self::Skip => t("跳过同名"),
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Self::Suffix => "suffix",
            Self::Overwrite => "overwrite",
            Self::Skip => "skip",
        }
    }

    pub fn of_key(k: &str) -> Self {
        match k.trim().to_ascii_lowercase().as_str() {
            "overwrite" => Self::Overwrite,
            "skip" => Self::Skip,
            _ => Self::Suffix,
        }
    }

    pub const ALL: [Conflict; 3] = [Conflict::Suffix, Conflict::Overwrite, Conflict::Skip];
}

/// 输出文件名怎么起。
///
/// `Keep` 保留原文件名（重名时按 `Conflict` 处理）；`FolderSeq` 一律改成
/// 「文件夹名-001」，批量导出照片时最常用——相机文件名 IMG_1234 混在一起根本认不出
/// 是哪批的，按文件夹名编号反而清楚，也不会覆盖别的批次的图。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Naming {
    Keep,
    FolderSeq,
}

impl Naming {
    pub fn label(self) -> &'static str {
        match self {
            Self::Keep => t("原文件名"),
            Self::FolderSeq => t("文件夹名+序号"),
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Self::Keep => "keep",
            Self::FolderSeq => "folder_seq",
        }
    }

    pub fn of_key(k: &str) -> Self {
        match k.trim().to_ascii_lowercase().as_str() {
            "folder_seq" => Self::FolderSeq,
            _ => Self::Keep,
        }
    }

    pub const ALL: [Naming; 2] = [Naming::Keep, Naming::FolderSeq];
}

/// 自定义后缀清洗：去掉文件名里不能出现的字符，空串回落默认 `_min`
pub fn clean_suffix(raw: &str) -> String {
    let s: String = raw
        .trim()
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    let s = s.trim_matches('_').trim().to_string();
    if s.is_empty() {
        String::from("_min")
    } else if s.starts_with('_') || s.starts_with('-') {
        // 用户可能填 "web" 也可能填 "_web"，统一成带分隔符的样子
        s
    } else {
        format!("_{s}")
    }
}

/// 全部压缩参数。`PartialEq` 是给「有没有未保存改动」用的。
#[derive(Clone, PartialEq, Debug)]
pub struct Settings {
    pub mode: CompressMode,
    pub target_kb: u32,
    pub format: OutFormat,
    pub quality: u8,
    pub resize_on: bool,
    pub resize_mode: ResizeMode,
    /// 仅「按像素」模式有效
    pub px_mode: PxMode,
    pub width: u32,
    pub height: u32,
    pub percent: u32,
    pub long_edge: u32,
    pub no_upscale: bool,
    /// 缩小后做一次轻锐化，抵消重采样带来的发虚
    pub sharpen: bool,
    pub out_dir: String,
    pub conflict: Conflict,
    /// 输出文件名规则：保留原名 / 文件夹名+序号
    pub naming: Naming,
    /// 「原文件名」时的后缀，用户可改
    pub suffix: String,
    /// 文件名模板，支持 {name} {suffix} {index} {date} {width} {height} {foldername}
    pub name_template: String,
    /// {index} 的位数：随队列规模自动算，不写进配置
    pub index_width: usize,

    // ---- 水印 ----
    pub wm_on: bool,
    pub wm_text: String,
    /// 文字水印字体族名（空 = 默认 Microsoft YaHei UI）
    pub wm_font: String,
    /// 字号：图片宽度的百分比
    pub wm_size: u32,
    /// 不透明度 0~100
    pub wm_opacity: u32,
    /// 九宫格位置：0-2 上中下 × 0-2 左中右
    pub wm_pos: u32,
    /// 边距：短边的百分比
    pub wm_margin: u32,
    /// 平铺
    pub wm_tile: bool,
    /// 平铺间距：文字高度的百分比
    pub wm_gap: u32,
    /// 0 = 文字，1 = 图片
    pub wm_kind: u32,
    /// 水印图片路径
    pub wm_image: String,
    /// 图片水印宽度占原图宽度的百分比
    pub wm_img_scale: u32,
    /// 颜色 0xRRGGBB
    pub wm_color: u32,
    /// 旋转角度（度）
    pub wm_angle: u32,
    /// 只加水印、不压缩（忽略压缩参数，按原格式最高质量重编码）
    pub wm_only: bool,
    pub keep_exif: bool,
    /// JPEG 无损重压：系数级重编霍夫曼/扫描，不改像素（仅对未缩放/未加水印、输出仍为 JPEG 时生效）
    pub jpeg_lossless: bool,
    /// PNG 压缩强度：0 = 快速（oxipng preset 1）、1 = 标准（preset 3）、2 = 极致（preset 5）
    pub png_effort: u8,
    pub concurrency: u32,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            mode: CompressMode::KeepDetail,
            target_kb: 200,
            format: OutFormat::Keep,
            quality: 82,
            resize_on: false,
            resize_mode: ResizeMode::Pixels,
            px_mode: PxMode::Contain,
            width: 1920,
            height: 1080,
            percent: 50,
            long_edge: 1920,
            no_upscale: true,
            sharpen: true,
            out_dir: String::from(OUT_SAME_DIR),
            conflict: Conflict::Suffix,
            naming: Naming::Keep,
            suffix: String::from("_min"),
            name_template: String::from("{name}{suffix}"),
            index_width: 2,
            wm_on: false,
            wm_text: String::from("SpryPic"),
            wm_font: String::new(),
            wm_size: 5,
            wm_opacity: 35,
            wm_pos: 8,
            wm_margin: 3,
            wm_tile: false,
            wm_gap: 60,
            wm_kind: 0,
            wm_image: String::new(),
            wm_img_scale: 100,
            wm_color: 0xFFFFFF,
            wm_angle: 0,
            wm_only: false,
            keep_exif: true,
            jpeg_lossless: false,
            png_effort: 1,
            concurrency: 4,
        }
    }
}

/// 缩放后的目标尺寸。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Dims {
    pub w: u32,
    pub h: u32,
    /// 目标比原图大，因「不放大」整张保持原样
    pub kept_original: bool,
}

impl Dims {
    /// 和原图相比有没有真的改变
    pub fn changed_from(&self, w: u32, h: u32) -> bool {
        (self.w, self.h) != (w, h)
    }

    /// 输出像素占原图的百分比
    pub fn pixel_ratio(&self, w: u32, h: u32) -> f32 {
        let src = (w as f64) * (h as f64);
        if src <= 0.0 {
            return 100.0;
        }
        ((self.w as f64) * (self.h as f64) / src * 100.0) as f32
    }
}

/// 尺寸推算的唯一实现。
///
/// 面板里的「原尺寸 → 目标尺寸」和真正编码时的缩放都调这一个函数，
/// 两边各写一份是最容易出现「显示的尺寸和实际输出不一致」的地方。
///
/// 返回 `None` 表示不需要缩放。
pub fn target_dims(s: &Settings, w: u32, h: u32) -> Option<Dims> {
    if !s.resize_on || w == 0 || h == 0 {
        return None;
    }
    let (wf, hf) = (w as f64, h as f64);

    let (mut nw, mut nh) = match s.resize_mode {
        ResizeMode::Pixels => match s.px_mode {
            PxMode::Contain => {
                let k = (s.width as f64 / wf).min(s.height as f64 / hf);
                (wf * k, hf * k)
            }
            PxMode::Width => {
                let k = s.width as f64 / wf;
                (s.width as f64, hf * k)
            }
            PxMode::Height => {
                let k = s.height as f64 / hf;
                (wf * k, s.height as f64)
            }
            PxMode::Exact => (s.width as f64, s.height as f64),
        },
        ResizeMode::Percent => {
            let k = s.percent as f64 / 100.0;
            (wf * k, hf * k)
        }
        ResizeMode::LongEdge => {
            let k = s.long_edge as f64 / wf.max(hf).max(1.0);
            (wf * k, hf * k)
        }
    };

    // 「不放大」按整张判断，不能逐边钳制——只钳一边会把宽高比改掉
    let mut kept_original = false;
    if s.no_upscale && (nw > wf + 0.5 || nh > hf + 0.5) {
        nw = wf;
        nh = hf;
        kept_original = true;
    }

    Some(Dims {
        w: (nw.round() as u32).clamp(1, 65500),
        h: (nh.round() as u32).clamp(1, 65500),
        kept_original,
    })
}

/// 人类可读的体积
pub fn human_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    let b = bytes as f64;
    if b >= MB {
        format!("{:.2} MB", b / MB)
    } else if b >= KB {
        format!("{:.0} KB", b / KB)
    } else {
        format!("{} B", bytes)
    }
}

// ---------------------------------------------------------------- 外观

/// 界面主题偏好。`System` 交给框架跟随系统，浅色/深色是强制覆盖。
///
/// 注意存的是**偏好**不是当前结果：跟随系统时用户从浅色切到深色，
/// 偏好仍然是 System，下次系统换主题界面要跟着换。
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum ThemeMode {
    #[default]
    System,
    Light,
    Dark,
}

impl ThemeMode {
    pub fn key(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }

    /// 认不出的值一律回落「跟随系统」——顺着系统走最不容易让用户觉得界面坏了
    pub fn of_key(k: &str) -> Self {
        match k.trim().to_ascii_lowercase().as_str() {
            "light" => Self::Light,
            "dark" => Self::Dark,
            _ => Self::System,
        }
    }
}

/// 强调色：跟随系统，或用户指定的 `0xRRGGBB`
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Accent {
    #[default]
    System,
    Rgb(u32),
}

impl Accent {
    pub fn key(self) -> String {
        match self {
            Self::System => String::from("follow"),
            Self::Rgb(v) => format!("{v:06X}"),
        }
    }

    pub fn of_key(k: &str) -> Self {
        let k = k.trim();
        if k.eq_ignore_ascii_case("follow") || k.is_empty() {
            return Self::System;
        }
        let hex = k.trim_start_matches('#');
        if hex.len() == 6 {
            if let Ok(v) = u32::from_str_radix(hex, 16) {
                return Self::Rgb(v);
            }
        }
        Self::System
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn on(mode: PxMode) -> Settings {
        Settings {
            resize_on: true,
            resize_mode: ResizeMode::Pixels,
            px_mode: mode,
            ..Settings::default()
        }
    }

    #[test]
    fn contain_fits_inside_box() {
        let mut s = on(PxMode::Contain);
        s.width = 1000;
        s.height = 1000;
        let d = target_dims(&s, 3000, 2000).unwrap();
        assert_eq!((d.w, d.h), (1000, 667));
    }

    #[test]
    fn width_mode_keeps_ratio_per_image() {
        let mut s = on(PxMode::Width);
        s.width = 1200;
        s.no_upscale = false;

        // 同为 1200 宽，横图与竖图各自按比例出高度
        let d = target_dims(&s, 4000, 3000).unwrap();
        assert_eq!((d.w, d.h), (1200, 900));

        let d = target_dims(&s, 800, 1600).unwrap();
        assert_eq!((d.w, d.h), (1200, 2400));
    }

    #[test]
    fn no_upscale_never_distorts() {
        // 800×1600 的竖图设成 1200 宽：整张都不动，绝不能变成 1200×1600
        let mut s = on(PxMode::Width);
        s.width = 1200;
        let d = target_dims(&s, 800, 1600).unwrap();
        assert_eq!((d.w, d.h), (800, 1600));
        assert!(d.kept_original);
    }

    #[test]
    fn exact_mode_may_stretch() {
        let mut s = on(PxMode::Exact);
        s.width = 800;
        s.height = 800;
        let d = target_dims(&s, 1600, 1600).unwrap();
        assert_eq!((d.w, d.h), (800, 800));
    }

    #[test]
    fn long_edge_and_percent() {
        let mut s = Settings {
            resize_on: true,
            resize_mode: ResizeMode::LongEdge,
            long_edge: 1080,
            ..Settings::default()
        };
        let d = target_dims(&s, 4000, 3000).unwrap();
        assert_eq!((d.w, d.h), (1080, 810));

        s.resize_mode = ResizeMode::Percent;
        s.percent = 25;
        let d = target_dims(&s, 4000, 3000).unwrap();
        assert_eq!((d.w, d.h), (1000, 750));
    }

    #[test]
    fn resize_off_returns_none() {
        let mut s = on(PxMode::Contain);
        s.resize_on = false;
        assert!(target_dims(&s, 100, 100).is_none());
    }
}
