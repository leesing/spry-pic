//! 设置持久化与预设。
//!
//! 这里刻意守了三条规矩，都是被别的工具坑出来的：
//!
//! 1. **记住参数 ≠ 自动执行**。磁盘上只存参数，不存"上次有没有自动开始跑"。
//!    下次打开一定停在待处理，必须手动点「开始压缩」。
//! 2. **危险项不落盘**。`重名时 = 覆盖原图` 永远不会被写进文件；
//!    就算有人手动改成 `overwrite`，读回来也会被丢弃并降级为「加后缀」。
//! 3. **预设不带本机环境**。保存位置、并发数、重名策略属于这台机器，
//!    跟着预设走的话，把别人的预设导进来会连输出目录一起改掉。
//!
//! 文件格式是自己写的 `key=value`（不用 serde，省一个依赖），
//! 位置在 `%APPDATA%\SpryPic\settings.ini`，可以直接用记事本改。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::i18n::{t, tf, LangChoice};
use crate::model::*;

const APP_DIR: &str = "SpryPic";
const FILE_NAME: &str = "settings.ini";

// ---------------------------------------------------------------- 压缩画像

/// 一套压缩参数，预设就是「名字 + 画像」。
///
/// 只包含会影响输出结果的字段；保存位置、并发、重名策略不在其中。
#[derive(Clone, PartialEq, Debug)]
pub struct Profile {
    pub mode: CompressMode,
    pub target_kb: u32,
    pub format: OutFormat,
    pub quality: u8,
    pub resize_on: bool,
    pub resize_mode: ResizeMode,
    pub px_mode: PxMode,
    pub width: u32,
    pub height: u32,
    pub percent: u32,
    pub long_edge: u32,
    pub no_upscale: bool,
    pub sharpen: bool,
    pub jpeg_lossless: bool,
    pub png_effort: u8,
}

impl Profile {
    pub fn of(s: &Settings) -> Self {
        Self {
            mode: s.mode,
            target_kb: s.target_kb,
            format: s.format,
            quality: s.quality,
            resize_on: s.resize_on,
            resize_mode: s.resize_mode,
            px_mode: s.px_mode,
            width: s.width,
            height: s.height,
            percent: s.percent,
            long_edge: s.long_edge,
            no_upscale: s.no_upscale,
            sharpen: s.sharpen,
            jpeg_lossless: s.jpeg_lossless,
            png_effort: s.png_effort,
        }
    }

    /// 套用到当前设置。只改画像涉及的部分，保存位置等原样保留。
    pub fn apply_to(&self, s: &mut Settings) {
        s.mode = self.mode;
        s.target_kb = self.target_kb;
        s.format = self.format;
        s.quality = self.quality;
        s.resize_on = self.resize_on;
        s.resize_mode = self.resize_mode;
        s.px_mode = self.px_mode;
        s.width = self.width;
        s.height = self.height;
        s.percent = self.percent;
        s.long_edge = self.long_edge;
        s.no_upscale = self.no_upscale;
        s.sharpen = self.sharpen;
        s.jpeg_lossless = self.jpeg_lossless;
        s.png_effort = self.png_effort;
    }

    /// 一句话摘要，显示在预设下拉里，不用点进去就知道大概是什么参数
    pub fn summary(&self) -> String {
        let fmt = match self.format {
            OutFormat::Keep => t("原格式"),
            OutFormat::Jpeg => "JPEG",
            OutFormat::Png => "PNG",
            OutFormat::Webp => "WebP",
            OutFormat::Avif => "AVIF",
        };
        let comp = match self.mode {
            CompressMode::KeepDetail => String::from(t("保持清晰")),
            CompressMode::Smaller => tf("质量 {}", &[&self.quality]),
            CompressMode::TargetSize => format!("≤ {} KB", self.target_kb),
        };
        let size = if !self.resize_on {
            String::from(t("不改尺寸"))
        } else {
            match self.resize_mode {
                ResizeMode::Pixels => match self.px_mode {
                    PxMode::Contain => tf("{}×{} 以内", &[&self.width, &self.height]),
                    PxMode::Width => tf("宽 {}", &[&self.width]),
                    PxMode::Height => tf("高 {}", &[&self.height]),
                    PxMode::Exact => format!("{}×{}", self.width, self.height),
                },
                ResizeMode::Percent => format!("{}%", self.percent),
                ResizeMode::LongEdge => tf("长边 {}", &[&self.long_edge]),
            }
        };
        format!("{fmt} · {comp} · {size}")
    }

    fn kv(&self) -> [(&'static str, String); 15] {
        [
            ("mode", key_of_mode(self.mode)),
            ("target_kb", self.target_kb.to_string()),
            ("format", key_of_format(self.format)),
            ("quality", self.quality.to_string()),
            ("resize_on", self.resize_on.to_string()),
            ("resize_mode", key_of_resize(self.resize_mode)),
            ("px_mode", key_of_px(self.px_mode)),
            ("width", self.width.to_string()),
            ("height", self.height.to_string()),
            ("percent", self.percent.to_string()),
            ("long_edge", self.long_edge.to_string()),
            ("no_upscale", self.no_upscale.to_string()),
            ("sharpen", self.sharpen.to_string()),
            ("jpeg_lossless", self.jpeg_lossless.to_string()),
            ("png_effort", self.png_effort.to_string()),
        ]
    }
}

// ---------------------------------------------------------------- 存储

pub struct Preset {
    pub name: String,
    pub profile: Profile,
}

pub struct Store {
    /// 主题偏好（跟随系统 / 浅色 / 深色）
    pub theme: ThemeMode,
    /// 强调色（跟随系统 / 指定颜色）
    pub accent: Accent,
    /// 界面字体：空串 = 跟随系统（CPUI 内置字体），否则是系统字体族名
    pub font: String,
    /// 界面语言偏好：跟随系统 / 简体中文 / 繁體中文 / English
    pub lang: LangChoice,
    /// 上次关窗时的窗口位置（逻辑像素）
    pub win_pos: Option<(f32, f32)>,
    /// 上次关窗时的窗口大小（非最大化时）
    pub win_size: Option<(f32, f32)>,
    /// 上次关窗时是否最大化
    pub win_max: bool,
    /// 最近一次落盘的参数，同时也是「有没有未保存改动」的比较基准
    pub settings: Settings,
    /// 用户自己存的预设
    pub custom: Vec<Preset>,
}

impl Default for Store {
    fn default() -> Self {
        Self {
            theme: ThemeMode::System,
            accent: Accent::System,
            font: String::new(),
            lang: LangChoice::System,
            win_pos: None,
            win_size: None,
            win_max: false,
            settings: Settings::default(),
            custom: Vec::new(),
        }
    }
}

/// 队列会话文件：和配置放一起，记「上次退出时队列里有什么」。
///
/// 只记状态和路径，不记缩略图/预览——那些打开时重建。
pub fn session_path() -> PathBuf {
    config_path().with_file_name("session.txt")
}

/// 会话里的一条队列记录
#[derive(Clone, Debug)]
pub struct SessionItem {
    pub status: ItemStatus,
    pub src: PathBuf,
    pub out: Option<PathBuf>,
    pub out_size: Option<u64>,
}

fn status_key(s: ItemStatus) -> &'static str {
    match s {
        ItemStatus::Pending => "pending",
        ItemStatus::Working => "working",
        ItemStatus::Done => "done",
        ItemStatus::Skipped => "skipped",
        ItemStatus::Failed => "failed",
    }
}

fn status_of(key: &str) -> ItemStatus {
    match key {
        "done" => ItemStatus::Done,
        "skipped" => ItemStatus::Skipped,
        "failed" => ItemStatus::Failed,
        // 上次是「处理中」说明进程被中断了，恢复成待处理重压
        _ => ItemStatus::Pending,
    }
}

/// 写会话。只保留源文件还在的条目，避免恢复出一堆死项。
pub fn save_session(items: &[SessionItem]) -> Result<(), String> {
    let mut text = String::from("# SpryPic session v1\n");
    let mut kept = 0usize;
    for it in items {
        if !it.src.is_file() {
            continue;
        }
        text.push_str(&format!(
            "{}\t{}\t{}\t{}\n",
            status_key(it.status),
            it.src.display(),
            it.out
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_default(),
            it.out_size.map(|v| v.to_string()).unwrap_or_default(),
        ));
        kept += 1;
        if kept >= 500 {
            break;
        }
    }
    let path = session_path();
    if let Some(dir) = path.parent() {
        let _ = fs::create_dir_all(dir);
    }
    fs::write(&path, text).map_err(|e| tf("写入会话失败：{}", &[&e]))
}

/// 读会话。源文件已经不在了的条目直接丢掉。
pub fn load_session() -> Vec<SessionItem> {
    let Ok(text) = fs::read_to_string(session_path()) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.trim_end();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.split('\t');
        let (Some(status), Some(src)) = (parts.next(), parts.next()) else {
            continue;
        };
        let path = PathBuf::from(src);
        if !path.is_file() {
            continue;
        }
        let out_path = parts
            .next()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        let out_size = parts.next().and_then(|s| s.parse::<u64>().ok());
        out.push(SessionItem {
            status: status_of(status),
            src: path,
            out: out_path,
            out_size,
        });
    }
    out
}

/// 配置文件的候选位置，按优先级排。
///
/// 为什么要有备选：有人的 `%APPDATA%` 被组策略重定向到大网/OneDrive 之类的
/// 只读位置，也有杀软/受控文件夹访问拦着不让建文件。这时程序不该「设置永远存不上」，
/// 而应该退到下一个能写的地方——并在「关于」里把实际位置写出来。
pub fn config_candidates() -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(base) = std::env::var_os("APPDATA") {
        out.push(PathBuf::from(base).join(APP_DIR).join(FILE_NAME));
    }
    if let Some(base) = std::env::var_os("LOCALAPPDATA") {
        out.push(PathBuf::from(base).join(APP_DIR).join(FILE_NAME));
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            out.push(dir.join(FILE_NAME));
        }
    }
    out.push(std::env::temp_dir().join(APP_DIR).join(FILE_NAME));
    out
}

/// 实际在用的配置文件。第一次调用时挑第一个能写的候选，之后固定用它。
static ACTIVE: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);

fn remember(p: PathBuf) {
    if let Ok(mut g) = ACTIVE.lock() {
        *g = Some(p);
    }
}

pub fn config_path() -> PathBuf {
    if let Some(p) = ACTIVE.lock().ok().and_then(|g| g.clone()) {
        return p;
    }
    let cands = config_candidates();
    // 已经有旧配置的优先读它，别让升级之后"设置丢了"
    if let Some(p) = cands.iter().find(|p| p.is_file()) {
        if writable(p) {
            remember(p.clone());
            return p.clone();
        }
    }
    for p in &cands {
        if writable(p) {
            remember(p.clone());
            return p.clone();
        }
    }
    cands.into_iter().next().unwrap_or_else(|| PathBuf::from(FILE_NAME))
}

/// 这个文件能不能写：建目录 + 摘只读 + 真开一次写句柄试
pub fn writable(path: &Path) -> bool {
    if let Some(dir) = path.parent() {
        if !dir.as_os_str().is_empty() && fs::create_dir_all(dir).is_err() {
            return false;
        }
    }
    if let Ok(meta) = fs::metadata(path) {
        if meta.permissions().readonly() {
            let mut perm = meta.permissions();
            perm.set_readonly(false);
            let _ = fs::set_permissions(path, perm);
        }
    }
    fs::OpenOptions::new()
        .create(true)
        .write(true)
        .open(path)
        .is_ok()
}

/// 内置预设。都是批量处理里最常见的几种诉求。
pub fn builtin_presets() -> Vec<Preset> {
    let d = Settings::default();

    let mut web = d.clone();
    web.format = OutFormat::Webp;
    web.mode = CompressMode::Smaller;
    web.quality = 80;
    web.resize_on = true;
    web.resize_mode = ResizeMode::LongEdge;
    web.long_edge = 1600;

    let mut wechat = d.clone();
    wechat.format = OutFormat::Jpeg;
    wechat.mode = CompressMode::Smaller;
    wechat.quality = 86;
    wechat.resize_on = true;
    wechat.resize_mode = ResizeMode::LongEdge;
    wechat.long_edge = 1080;

    let mut mail = d.clone();
    mail.format = OutFormat::Jpeg;
    mail.mode = CompressMode::TargetSize;
    mail.target_kb = 500;
    mail.resize_on = true;
    mail.resize_mode = ResizeMode::LongEdge;
    mail.long_edge = 1920;

    // 只压体积：格式、尺寸都不动，只重编码
    let mut shrink = d.clone();
    shrink.mode = CompressMode::KeepDetail;
    shrink.resize_on = false;

    vec![
        Preset {
            name: String::from(t("网页发布")),
            profile: Profile::of(&web),
        },
        Preset {
            name: String::from(t("微信推送")),
            profile: Profile::of(&wechat),
        },
        Preset {
            name: String::from(t("邮件 ≤500KB")),
            profile: Profile::of(&mail),
        },
        Preset {
            name: String::from(t("只压体积")),
            profile: Profile::of(&shrink),
        },
    ]
}

// ---------------------------------------------------------------- 读取

pub fn load() -> Store {
    // 先读「以后会写进去的那个位置」——读写必须是同一份，否则会出现
    // 「改了设置、重启又变回去」（旧文件只读、新内容写到了别处）。
    let primary = config_path();
    if let Ok(text) = fs::read_to_string(&primary) {
        if !text.trim().is_empty() {
            return parse(&text);
        }
    }
    // 首选位置还空着（第一次落到新位置）：把旧位置的配置读过来，
    // 下一次保存就会写到首选位置，相当于自动搬家
    for p in config_candidates() {
        if p == primary {
            continue;
        }
        if let Ok(text) = fs::read_to_string(&p) {
            if !text.trim().is_empty() {
                return parse(&text);
            }
        }
    }
    Store::default()
}

/// 第一次运行、文件被删、没权限 —— 都当成全新开始，不打扰用户。
///
/// 正常路径走 [`load`]（会按候选位置挨个找），这个函数留给测试和工具用。
#[allow(dead_code)]
pub fn load_from(path: &Path) -> Store {
    match fs::read_to_string(path) {
        Ok(text) => parse(&text),
        Err(_) => Store::default(),
    }
}

fn parse(text: &str) -> Store {
    // 先切成 [section] -> 键值对
    let mut sections: Vec<(String, Vec<(String, String)>)> = Vec::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(name) = line.strip_prefix('[').and_then(|r| r.strip_suffix(']')) {
            sections.push((name.trim().to_string(), Vec::new()));
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        if sections.is_empty() {
            sections.push((String::from("last"), Vec::new()));
        }
        let last = sections.last_mut().expect("section was just pushed");
        last.1.push((k.trim().to_string(), v.trim().to_string()));
    }

    let mut store = Store::default();
    for (name, entries) in sections {
        if name == "last" {
            let mut s = Settings::default();
            let mut theme = ThemeMode::default();
            let mut accent = Accent::default();
            let mut win_x: Option<f32> = None;
            let mut win_y: Option<f32> = None;
            let mut win_w: Option<f32> = None;
            let mut win_h: Option<f32> = None;
            for (k, v) in &entries {
                match k.as_str() {
                    "win_x" => win_x = v.parse::<f32>().ok().filter(|x| x.is_finite()),
                    "win_y" => win_y = v.parse::<f32>().ok().filter(|x| x.is_finite()),
                    "win_w" => win_w = v.parse::<f32>().ok().filter(|x| x.is_finite() && *x >= 640.0),
                    "win_h" => win_h = v.parse::<f32>().ok().filter(|x| x.is_finite() && *x >= 480.0),
                    "win_max" => store.win_max = v == "true",
                    "theme" => theme = ThemeMode::of_key(v),
                    // 老版本只存了 dark=true/false，读到就转成固定主题
                    "dark" => {
                        theme = if v == "true" {
                            ThemeMode::Dark
                        } else {
                            ThemeMode::Light
                        }
                    }
                    "accent" => accent = Accent::of_key(v),
                    // 字体族名原样存（可能带空格和中文），不 trim 内部
                    "font" => store.font = v.trim().to_string(),
                    "lang" => store.lang = LangChoice::of_key(v),
                    _ => apply_env(&mut s, k, v),
                }
            }
            store.theme = theme;
            store.accent = accent;
            store.win_pos = match (win_x, win_y) {
                (Some(x), Some(y)) => Some((x, y)),
                _ => None,
            };
            store.win_size = match (win_w, win_h) {
                (Some(w), Some(h)) => Some((w, h)),
                _ => None,
            };
            store.settings = s;
        } else if let Some(raw_name) = name.strip_prefix("preset:") {
            let pname = raw_name.trim();
            if pname.is_empty() {
                continue;
            }
            let mut s = Settings::default();
            for (k, v) in &entries {
                apply_profile_kv(&mut s, k, v);
            }
            store.custom.push(Preset {
                name: pname.to_string(),
                profile: Profile::of(&s),
            });
        }
    }
    store
}

/// 环境项：保存位置、重名策略、并发、EXIF
fn apply_env(s: &mut Settings, k: &str, v: &str) {
    match k {
        "out_dir" => s.out_dir = v.to_string(),
        "conflict" => {
            // 危险项：磁盘上写的「覆盖原图」一律不认
            s.conflict = match v {
                "skip" => Conflict::Skip,
                _ => Conflict::Suffix,
            }
        }
        "naming" => s.naming = Naming::of_key(v),
        "suffix" => s.suffix = crate::model::clean_suffix(v),
        "name_template" => {
            if !v.is_empty() {
                s.name_template = v.to_string();
            }
        }
        "concurrency" => {
            if let Ok(n) = v.parse::<u32>() {
                s.concurrency = n.clamp(1, 16);
            }
        }
        "keep_exif" => s.keep_exif = v == "true",
        "wm_text" => s.wm_text = v.to_string(),
        "wm_font" => s.wm_font = v.trim().to_string(),
        "wm_size" => {
            if let Ok(n) = v.parse::<u32>() {
                s.wm_size = n.clamp(1, 40);
            }
        }
        "wm_opacity" => {
            if let Ok(n) = v.parse::<u32>() {
                s.wm_opacity = n.clamp(0, 100);
            }
        }
        "wm_pos" => {
            if let Ok(n) = v.parse::<u32>() {
                s.wm_pos = n.min(8);
            }
        }
        "wm_margin" => {
            if let Ok(n) = v.parse::<u32>() {
                s.wm_margin = n.clamp(0, 30);
            }
        }
        "wm_tile" => s.wm_tile = v == "true",
        "wm_kind" => {
            if let Ok(n) = v.parse::<u32>() {
                s.wm_kind = n.min(1);
            }
        }
        "wm_image" => s.wm_image = v.to_string(),
        "wm_img_scale" => {
            if let Ok(n) = v.parse::<u32>() {
                s.wm_img_scale = n.clamp(1, 300);
            }
        }
        "wm_color" => {
            if let Ok(n) = u32::from_str_radix(v.trim_start_matches("0x"), 16) {
                s.wm_color = n & 0xFFFFFF;
            }
        }
        "wm_angle" => {
            if let Ok(n) = v.parse::<u32>() {
                s.wm_angle = n % 360;
            }
        }
        "wm_gap" => {
            if let Ok(n) = v.parse::<u32>() {
                s.wm_gap = n.clamp(0, 400);
            }
        }
        _ => apply_profile_kv(s, k, v),
    }
}

fn apply_profile_kv(s: &mut Settings, k: &str, v: &str) {
    let num = |v: &str| v.parse::<u32>().ok();
    match k {
        "mode" => s.mode = mode_of_key(v),
        "target_kb" => {
            if let Some(n) = num(v) {
                s.target_kb = n.clamp(20, 5000);
            }
        }
        "format" => s.format = format_of_key(v),
        "quality" => {
            if let Some(n) = num(v) {
                s.quality = n.clamp(1, 100) as u8;
            }
        }
        "resize_on" => s.resize_on = v == "true",
        "resize_mode" => s.resize_mode = resize_of_key(v),
        "px_mode" => s.px_mode = px_of_key(v),
        "width" => {
            if let Some(n) = num(v) {
                s.width = n.clamp(16, 20000);
            }
        }
        "height" => {
            if let Some(n) = num(v) {
                s.height = n.clamp(16, 20000);
            }
        }
        "percent" => {
            if let Some(n) = num(v) {
                s.percent = n.clamp(5, 200);
            }
        }
        "long_edge" => {
            if let Some(n) = num(v) {
                s.long_edge = n.clamp(16, 20000);
            }
        }
        "no_upscale" => s.no_upscale = v == "true",
        "sharpen" => s.sharpen = v == "true",
        "jpeg_lossless" => s.jpeg_lossless = v == "true",
        "png_effort" => {
            if let Some(n) = num(v) {
                s.png_effort = n.min(2) as u8;
            }
        }
        _ => {}
    }
}

// ---------------------------------------------------------------- 写入

pub fn save(store: &Store) -> Result<(), String> {
    let first = config_path();
    let first_err = match save_to(&first, store) {
        Ok(()) => return Ok(()),
        Err(e) => e,
    };
    // 首选位置写不进去：换候选再试，成了就记住新位置（下次直接用它）
    for p in config_candidates() {
        if p == first {
            continue;
        }
        if save_to(&p, store).is_ok() {
            remember(p);
            return Ok(());
        }
    }
    Err(tf(
        "{} · 目标 {}（候选位置都试过了：{}）",
        &[
            &first_err,
            &first.display(),
            &config_candidates()
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join(t("、")),
        ],
    ))
}

pub fn save_to(path: &Path, store: &Store) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        if !dir.as_os_str().is_empty() {
            fs::create_dir_all(dir).map_err(|e| tf("创建配置目录失败：{}", &[&e]))?;
        }
    }

    // 目标带只读属性时改名会失败（ERROR_ACCESS_DENIED = os error 5），先摘掉
    if let Ok(meta) = fs::metadata(path) {
        if meta.permissions().readonly() {
            let mut perm = meta.permissions();
            perm.set_readonly(false);
            let _ = fs::set_permissions(path, perm);
        }
    }

    // 临时文件名带上进程号和序号：开两个实例同时存，也不会互相踩
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let name = path
        .file_name()
        .map(|x| x.to_string_lossy().to_string())
        .unwrap_or_else(|| String::from(FILE_NAME));
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = dir.join(format!(".{name}.{}.{seq}.tmp", std::process::id()));

    // 先写临时文件再改名，避免写到一半断电留下半个配置
    if let Err(e) = fs::write(&tmp, render(store).as_bytes()) {
        let _ = fs::remove_file(&tmp);
        return Err(tf("写入配置失败：{}", &[&e]));
    }

    // 杀软 / 索引服务会短暂占着刚写完的文件，重试几次再退回复制覆盖
    let mut last = None;
    for attempt in 0..5u64 {
        match fs::rename(&tmp, path) {
            Ok(()) => return Ok(()),
            Err(e) => {
                last = Some(e);
                std::thread::sleep(std::time::Duration::from_millis(30 * (attempt + 1)));
            }
        }
    }
    match fs::copy(&tmp, path) {
        Ok(_) => {
            let _ = fs::remove_file(&tmp);
            Ok(())
        }
        Err(e) => {
            let _ = fs::remove_file(&tmp);
            let _ = last;
            Err(tf("替换配置失败：{}", &[&e]))
        }
    }
}

/// 生成配置文件正文。和 `parse` 成对，测试里直接对它做往返验证。
fn render(store: &Store) -> String {
    let s = &store.settings;
    let mut out = String::new();
    out.push_str(t("# SpryPic 设置"));
    out.push('\n');
    out.push_str(t("# 这个文件由程序自动维护，也可以手动改；删掉它就恢复出厂设置。"));
    out.push('\n');
    out.push_str(t("# 「重名时 = 覆盖原图」属于危险操作，永远不会被写在这里。"));
    out.push_str("\n\n");

    out.push_str("[last]\n");
    out.push_str(&format!("theme={}\n", store.theme.key()));
    out.push_str(&format!("accent={}\n", store.accent.key()));
    out.push_str(&format!("font={}\n", store.font.trim()));
    out.push_str(&format!("lang={}\n", store.lang.key()));
    if let Some((x, y)) = store.win_pos {
        out.push_str(&format!("win_x={x:.0}\nwin_y={y:.0}\n"));
    }
    if let Some((w, h)) = store.win_size {
        out.push_str(&format!("win_w={w:.0}\nwin_h={h:.0}\n"));
    }
    out.push_str(&format!("win_max={}\n", store.win_max));
    for (k, v) in Profile::of(s).kv() {
        out.push_str(&format!("{k}={v}\n"));
    }
    out.push_str(&format!("out_dir={}\n", s.out_dir.trim()));
    out.push_str(&format!("conflict={}\n", key_of_conflict(s.conflict)));
    out.push_str(&format!("naming={}\n", s.naming.key()));
    out.push_str(&format!("suffix={}\n", s.suffix.trim()));
    out.push_str(&format!("name_template={}\n", s.name_template.trim()));
    out.push_str(&format!("concurrency={}\n", s.concurrency));
    out.push_str(&format!("keep_exif={}\n", s.keep_exif));
    // 水印开关不记住：每次启动默认关闭
    out.push_str("wm_on=false\n");
    out.push_str(&format!("wm_text={}\n", s.wm_text.trim()));
    out.push_str(&format!("wm_font={}\n", s.wm_font.trim()));
    out.push_str(&format!("wm_size={}\n", s.wm_size));
    out.push_str(&format!("wm_opacity={}\n", s.wm_opacity));
    out.push_str(&format!("wm_pos={}\n", s.wm_pos));
    out.push_str(&format!("wm_margin={}\n", s.wm_margin));
    out.push_str(&format!("wm_tile={}\n", s.wm_tile));
    out.push_str(&format!("wm_gap={}\n", s.wm_gap));
    out.push_str(&format!("wm_kind={}\n", s.wm_kind));
    out.push_str(&format!("wm_image={}\n", s.wm_image.trim()));
    out.push_str(&format!("wm_img_scale={}\n", s.wm_img_scale));
    out.push_str(&format!("wm_color={:06X}\n", s.wm_color));
    out.push_str(&format!("wm_angle={}\n", s.wm_angle));
    out.push_str("wm_only=false\n");

    for p in &store.custom {
        out.push_str(&format!("\n[preset:{}]\n", p.name.trim()));
        for (k, v) in p.profile.kv() {
            out.push_str(&format!("{k}={v}\n"));
        }
    }

    out
}

// ---------------------------------------------------------------- 枚举 <-> 文本

fn key_of_mode(m: CompressMode) -> String {
    String::from(match m {
        CompressMode::KeepDetail => "keep_detail",
        CompressMode::Smaller => "smaller",
        CompressMode::TargetSize => "target_size",
    })
}

fn mode_of_key(v: &str) -> CompressMode {
    match v {
        "smaller" => CompressMode::Smaller,
        "target_size" => CompressMode::TargetSize,
        _ => CompressMode::KeepDetail,
    }
}

fn key_of_format(f: OutFormat) -> String {
    String::from(match f {
        OutFormat::Keep => "keep",
        OutFormat::Jpeg => "jpeg",
        OutFormat::Png => "png",
        OutFormat::Webp => "webp",
        OutFormat::Avif => "avif",
    })
}

fn format_of_key(v: &str) -> OutFormat {
    match v {
        "jpeg" => OutFormat::Jpeg,
        "png" => OutFormat::Png,
        "webp" => OutFormat::Webp,
        "avif" => OutFormat::Avif,
        _ => OutFormat::Keep,
    }
}

fn key_of_resize(r: ResizeMode) -> String {
    String::from(match r {
        ResizeMode::Pixels => "pixels",
        ResizeMode::Percent => "percent",
        ResizeMode::LongEdge => "long_edge",
    })
}

fn resize_of_key(v: &str) -> ResizeMode {
    match v {
        "percent" => ResizeMode::Percent,
        "long_edge" => ResizeMode::LongEdge,
        _ => ResizeMode::Pixels,
    }
}

fn key_of_px(m: PxMode) -> String {
    String::from(match m {
        PxMode::Contain => "contain",
        PxMode::Width => "width",
        PxMode::Height => "height",
        PxMode::Exact => "exact",
    })
}

fn px_of_key(v: &str) -> PxMode {
    match v {
        "width" => PxMode::Width,
        "height" => PxMode::Height,
        "exact" => PxMode::Exact,
        _ => PxMode::Contain,
    }
}

/// 落盘用的重名策略：`overwrite` 永远降级成 `suffix`（危险项不记住）
fn key_of_conflict(c: Conflict) -> String {
    match c {
        Conflict::Overwrite | Conflict::Suffix => String::from("suffix"),
        Conflict::Skip => String::from("skip"),
    }
}

// ---------------------------------------------------------------- 测试

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Store {
        let mut store = Store::default();
        store.theme = ThemeMode::Light;
        store.accent = Accent::Rgb(0x5B8CFF);
        store.settings.format = OutFormat::Webp;
        store.settings.mode = CompressMode::Smaller;
        store.settings.quality = 73;
        store.settings.resize_on = true;
        store.settings.resize_mode = ResizeMode::Pixels;
        store.settings.px_mode = PxMode::Width;
        store.settings.width = 1440;
        store.settings.out_dir = String::from("D:/导出/图片");
        store.settings.naming = Naming::FolderSeq;
        store.settings.suffix = String::from("_small");
        store.settings.concurrency = 7;
        store.settings.png_effort = 2;
        store.settings.jpeg_lossless = true;
        store.lang = LangChoice::En;
        store.custom.push(Preset {
            name: String::from("我的常用"),
            profile: Profile::of(&store.settings),
        });
        store
    }

    #[test]
    fn round_trip_keeps_every_field() {
        let store = sample();
        let text = render(&store);
        let back = parse(&text);

        assert_eq!(back.theme, ThemeMode::Light);
        assert_eq!(back.accent, Accent::Rgb(0x5B8CFF));
        assert_eq!(back.settings.format, OutFormat::Webp);
        assert_eq!(back.settings.mode, CompressMode::Smaller);
        assert_eq!(back.settings.quality, 73);
        assert!(back.settings.resize_on);
        assert_eq!(back.settings.px_mode, PxMode::Width);
        assert_eq!(back.settings.width, 1440);
        assert_eq!(back.settings.out_dir, "D:/导出/图片");
        assert_eq!(back.settings.naming, Naming::FolderSeq);
        assert_eq!(back.settings.suffix, "_small");
        assert_eq!(back.settings.png_effort, 2, "PNG 压缩强度应随配置落盘/读回");
        assert!(back.settings.jpeg_lossless);
        assert_eq!(back.settings.concurrency, 7);
        assert_eq!(back.lang, LangChoice::En);
        assert_eq!(back.custom.len(), 1);
        assert_eq!(back.custom[0].name, "我的常用");
        assert_eq!(back.custom[0].profile, Profile::of(&store.settings));
    }

    /// 文字水印字体要能落盘并读回（空串 = 默认字体）
    #[test]
    fn watermark_font_round_trip() {
        let mut store = Store::default();
        store.settings.wm_font = String::from("SimSun");
        let back = parse(&render(&store));
        assert_eq!(back.settings.wm_font, "SimSun");
        store.settings.wm_font.clear();
        let back = parse(&render(&store));
        assert_eq!(back.settings.wm_font, "");
    }

    /// 命名方式与自定义后缀要能往返，且后缀自动带分隔符
    #[test]
    fn naming_and_suffix_round_trip() {
        let mut store = Store::default();
        store.settings.naming = Naming::FolderSeq;
        store.settings.suffix = String::from("web");
        let back = parse(&render(&store));
        assert_eq!(back.settings.naming, Naming::FolderSeq);
        assert_eq!(back.settings.suffix, "_web", "后缀缺分隔符时应自动补上");

        // 乱填的后缀要能被清洗，空值回落默认
        store.settings.suffix = String::from("a/b:c");
        assert_eq!(
            crate::model::clean_suffix(&store.settings.suffix),
            "_a_b_c"
        );
        assert_eq!(crate::model::clean_suffix("   "), "_min");
    }

    /// 覆盖原图绝不能从磁盘恢复回来，哪怕有人手动改文件
    #[test]
    fn overwrite_is_never_remembered() {
        let store = sample();
        let text = render(&store).replace("conflict=suffix", "conflict=overwrite");
        let back = parse(&text);
        assert_eq!(
            back.settings.conflict,
            Conflict::Suffix,
            "读到 overwrite 必须降级成加后缀"
        );

        let mut danger = sample();
        danger.settings.conflict = Conflict::Overwrite;
        assert!(
            !render(&danger).contains("overwrite"),
            "写入时就不能出现 overwrite"
        );
    }

    #[test]
    fn preset_does_not_touch_output_dir_or_concurrency() {
        let mut s = Settings::default();
        s.out_dir = String::from("E:/我的导出");
        s.concurrency = 12;
        s.conflict = Conflict::Skip;
        s.format = OutFormat::Png;

        let web = &builtin_presets()[0];
        web.profile.apply_to(&mut s);

        assert_eq!(s.format, OutFormat::Webp, "预设应改掉格式");
        assert_eq!(s.out_dir, "E:/我的导出", "输出目录必须保留");
        assert_eq!(s.concurrency, 12, "并发数必须保留");
        assert_eq!(s.conflict, Conflict::Skip, "重名策略必须保留");
    }

    #[test]
    fn builtin_matches_its_own_profile() {
        for p in builtin_presets() {
            let mut s = Settings::default();
            p.profile.apply_to(&mut s);
            assert_eq!(
                Profile::of(&s),
                p.profile,
                "预设「{}」套用后应能原样匹配回来",
                p.name
            );
        }
    }

    #[test]
    fn preset_names_are_parse_safe() {
        // 名字里带空格、等号、方括号也不能把格式搞坏
        let mut store = sample();
        store.custom.push(Preset {
            name: String::from("公众号 [封面] = 大图"),
            profile: Profile::of(&store.settings),
        });
        let back = parse(&render(&store));
        assert!(
            back.custom.iter().any(|p| p.name.contains("封面")),
            "名字里的特殊字符不该丢掉整条预设"
        );
    }

    #[test]
    fn garbage_values_fall_back_to_defaults() {
        let text = "[last]\nmode=???\nformat=avif\nwidth=abc\nconcurrency=999\n";
        let back = parse(text);
        assert_eq!(back.settings.mode, CompressMode::KeepDetail);
        assert_eq!(back.settings.format, OutFormat::Avif, "AVIF 输出格式应能读回");
        assert_eq!(back.settings.width, Settings::default().width);
        assert!(back.settings.concurrency <= 16);
    }

    #[test]
    fn empty_or_missing_file_is_fine() {
        let back = parse("");
        assert_eq!(back.settings.mode, Settings::default().mode);
        assert!(back.custom.is_empty());
        assert_eq!(back.theme, ThemeMode::System, "没有配置文件就跟随系统");
        assert_eq!(back.accent, Accent::System);
    }

    /// 真的走一遍磁盘：写文件 → 读回来 → 逐项对比
    #[test]
    fn survives_a_real_disk_round_trip() {
        let dir = std::env::temp_dir().join("sprypic_persist_test");
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("settings.ini");

        // 文件还不存在时应该是默认值，不能报错
        let fresh = load_from(&path);
        assert_eq!(fresh.settings.mode, Settings::default().mode);

        let store = sample();
        save_to(&path, &store).expect("应当能写入");
        assert!(path.exists(), "配置文件应落盘");
        assert!(
            !dir.join("settings.ini.tmp").exists(),
            "临时文件不该留在磁盘上"
        );

        let back = load_from(&path);
        assert_eq!(back.settings, store.settings, "所有参数都应原样回来");
        assert_eq!(back.theme, store.theme);
        assert_eq!(back.accent, store.accent);
        assert_eq!(back.custom.len(), 1);

        // 再写一次（模拟改完参数后再保存），不能因为目标已存在就失败
        let mut again = store;
        again.settings.quality = 55;
        save_to(&path, &again).expect("覆盖写应成功");
        assert_eq!(load_from(&path).settings.quality, 55);
    }

    /// 老版本只认 dark=true/false，读到不能当成「跟随系统」把用户的选择丢掉
    #[test]
    fn legacy_dark_key_still_works() {
        let back = parse("[last]\ndark=false\nquality=70\n");
        assert_eq!(back.theme, ThemeMode::Light);
        assert_eq!(back.settings.quality, 70);

        let back = parse("[last]\ndark=true\n");
        assert_eq!(back.theme, ThemeMode::Dark);
    }

    /// 主题和强调色的文本表示要能原样往返，坏值不能崩
    #[test]
    fn appearance_keys_round_trip() {
        assert_eq!(ThemeMode::of_key("dark"), ThemeMode::Dark);
        assert_eq!(ThemeMode::of_key(" LIGHT "), ThemeMode::Light);
        assert_eq!(ThemeMode::of_key("随便写的"), ThemeMode::System);

        assert_eq!(Accent::of_key("follow"), Accent::System);
        assert_eq!(Accent::of_key("#1a9a70"), Accent::Rgb(0x1A9A70));
        assert_eq!(Accent::of_key("zzz"), Accent::System);
        assert_eq!(Accent::Rgb(0x2F6BFF).key(), "2F6BFF");
        assert_eq!(Accent::System.key(), "follow");
    }
}
