// release 版走 Windows 的 GUI 子系统：不加这一行，双击 exe 会先弹一个黑色控制台窗口，
// 关掉它程序也跟着退出。debug 版保留控制台，方便看 eprintln / panic。
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! SpryPic — 本地批量图片压缩工具
//!
//! 真实编码管线已接入（见 `encode.rs`）：
//!   - 后台线程池并行处理，UI 不卡
//!   - JPEG / PNG / WebP 真实编码，体积为落盘后的实际字节数
//!   - 目标体积模式：质量二分，装不下才缩长宽
//!   - 拖放 / 文件对话框导入，队列虚拟滚动
//!   - 前后对比视图：左侧原图，右侧解码回来的压缩结果

mod encode;
mod exif;
mod fontlist;
mod i18n;
mod icon_svg;
mod icons;
mod model;
mod persist;
mod png;
mod quant;
mod theme;
mod thumbs;
mod watermark;
mod widgets;
#[cfg(target_os = "windows")]
mod dwrite_raster;
#[cfg(target_os = "windows")]
mod win;

use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use eframe::egui::{
    self, Align, Color32, Layout, Pos2, Rect, RichText, ScrollArea, Sense, Stroke, StrokeKind,
    Vec2,
};

use encode::{Job, Msg, Pool};
use i18n::{t, tf, LangChoice};
use icons::Icon;
use thumbs::{Kind, PreviewJob, PreviewMsg, Worker};
use model::*;
use persist::{Profile, Store};
use theme::Palette;
use widgets::*;

/// 规范：行高 72（48 缩略图 + 两行文字）
const ROW_HEIGHT: f32 = 84.0;

/// 是否启用 DirectWrite 字形栅格化（见 `dwrite_raster.rs` 顶部说明）。
///
/// 默认开：它按字体文件建字形面，和 egui 用的是同一份字，不会串字体。
/// 想对比"纯 skrifa"的效果，设环境变量 `SPRYPIC_NO_DWRITE=1` 即可。
#[allow(dead_code)]
const USE_DWRITE: bool = true;

/// 改完参数等这么久再写盘：拖滑块时不会每帧都去碰磁盘
const AUTOSAVE_DEBOUNCE: Duration = Duration::from_millis(600);

/// 单实例：已经在跑就把已有窗口拉到前面，然后退出本次启动
#[cfg(target_os = "windows")]
fn focus_existing_instance() -> bool {
    use windows_sys::Win32::Foundation::GetLastError;
    use windows_sys::Win32::System::Threading::CreateMutexW;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        FindWindowW, SetForegroundWindow, ShowWindow, SW_RESTORE,
    };
    const ERROR_ALREADY_EXISTS: u32 = 183;
    let name: Vec<u16> = "SpryPic_SingleInstance_v1\0".encode_utf16().collect();
    unsafe {
        let _handle = CreateMutexW(std::ptr::null(), 0, name.as_ptr());
        if GetLastError() != ERROR_ALREADY_EXISTS {
            return true; // 第一个实例，继续启动
        }
        let title: Vec<u16> = "SpryPic\0".encode_utf16().collect();
        let hwnd = FindWindowW(std::ptr::null(), title.as_ptr());
        if !hwnd.is_null() {
            ShowWindow(hwnd, SW_RESTORE);
            SetForegroundWindow(hwnd);
        }
        false
    }
}

#[cfg(not(target_os = "windows"))]
fn focus_existing_instance() -> bool {
    true
}

/// 主屏尺寸（用于把窗口摆到正中）
#[cfg(target_os = "windows")]
fn screen_size() -> (f32, f32) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN};
    unsafe {
        (
            GetSystemMetrics(SM_CXSCREEN) as f32,
            GetSystemMetrics(SM_CYSCREEN) as f32,
        )
    }
}

#[cfg(not(target_os = "windows"))]
fn screen_size() -> (f32, f32) {
    (1920.0, 1080.0)
}

fn main() -> eframe::Result<()> {
    if !focus_existing_instance() {
        return Ok(());
    }

    // 窗口居中：默认 1320x820，按主屏尺寸算左上角
    let (sw, sh) = screen_size();
    let (ww, wh) = (1320.0f32.min(sw - 80.0), 820.0f32.min(sh - 80.0));
    let pos = egui::Pos2::new((sw - ww) * 0.5, (sh - wh) * 0.5);

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([ww, wh])
            .with_position(pos)
            .with_min_inner_size([1040.0, 640.0])
            // 无系统边框：标题栏自己画，边缘缩放与拖动交给 win.rs 里的命中测试
            .with_decorations(false)
            .with_icon(window_icon())
            .with_title("SpryPic"),
        ..Default::default()
    };

    eframe::run_native(
        "SpryPic",
        options,
        Box::new(|cc| {
            // 字体在 App::new 里按「上次记住的字体」装（系统默认或指定字体），
            // 这里先不装，免得装两遍
            //
            // DirectWrite 栅格化器：现在默认开启。
            //
            // 它按字体**文件**建字形面（见 `theme::install_fonts` 里把内置字体重到
            // 磁盘那一步），和 egui 用同一份字节，所以汉字走 ClearType、拉丁走
            // skrifa 也不会串字体。设环境变量 SPRYPIC_NO_DWRITE=1 可以关掉做对照。
            #[cfg(target_os = "windows")]
            if USE_DWRITE {
                dwrite_raster::install(&cc.egui_ctx);
            }
            Ok(Box::new(App::new(&cc.egui_ctx)) as Box<dyn eframe::App>)
        }),
    )
}

/// 任务栏/Alt-Tab 用的图标。
///
/// 源文件是 `assets/icon.png`（由 `docs/logo.svg` 的同一份几何导出，彩色，
/// 不是系统那种黑白线条图标）；尺寸在 16–256 之间都有，缩到 32 也不糊。
fn window_icon() -> egui::IconData {
    const PNG: &[u8] = include_bytes!("../assets/icon.png");
    match image::load_from_memory(PNG) {
        Ok(img) => {
            let rgba = img.to_rgba8();
            let (w, h) = (rgba.width(), rgba.height());
            egui::IconData {
                rgba: rgba.into_raw(),
                width: w,
                height: h,
            }
        }
        Err(_) => egui::IconData {
            rgba: vec![0; 4],
            width: 1,
            height: 1,
        },
    }
}

#[derive(PartialEq, Clone, Copy)]
enum Phase {
    Idle,
    Running,
    Paused,
    Done,
}

/// 队列排序方式
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum SortKey {
    Modified,
    Size,
    Name,
}

impl SortKey {
    fn label(self) -> &'static str {
        match self {
            Self::Modified => t("修改日期"),
            Self::Size => t("文件大小"),
            Self::Name => t("名称"),
        }
    }
    const ALL: [SortKey; 3] = [SortKey::Modified, SortKey::Size, SortKey::Name];
}

struct App {
    items: Vec<QueueItem>,
    selected: usize,
    settings: Settings,
    phase: Phase,
    progress: f32,
    /// 状态栏实际画出来的进度：每帧朝 `progress` 追一点，进度条不会一格一格跳
    shown_progress: f32,
    /// 「关于」窗口开着没
    about_open: bool,

    /// 主题偏好（跟随系统 / 浅色 / 深色）
    theme: ThemeMode,
    /// 强调色偏好（跟随系统 / 指定色）
    accent: Accent,
    /// 界面字体：空串 = 跟随系统（Segoe UI + 微软雅黑），否则是系统字体族名
    font: String,
    /// 界面语言偏好（跟随系统 / 简体中文 / English），生效语言由 `i18n` 全局持有
    lang: LangChoice,
    /// 上一次真正装进 egui 的字体，变了才重新装（装一次要读几 MB 字体）
    applied_font: Option<String>,
    /// 字体选择弹层里的搜索词
    font_filter: String,
    /// 读到过的系统强调色
    sys_accent: Option<Color32>,
    /// 上次读系统强调色的时刻，用来限流（注册表别每帧读）
    sys_accent_at: Option<Instant>,
    /// 当前解析出来的深色状态（跟随系统时会随系统变）
    dark: bool,
    /// 上一次真正写进样式的 (深色, 强调色)，变了才重建
    applied: Option<(bool, Option<Color32>, f32)>,
    /// 无边框钩子装上了没；没装上就退回 egui 自己拖动
    win_hooked: bool,

    split: f32,

    /// 预览大图缓存
    preview_tex: Option<egui::TextureHandle>,
    /// 压缩结果的预览纹理
    out_tex: Option<egui::TextureHandle>,
    preview_dims: Option<(u32, u32)>,
    /// (选中索引, 当时是否已有输出)，用来判断缓存是否过期
    preview_for: Option<(usize, bool, u64)>,

    pool: Option<Pool>,
    started_at: Option<Instant>,
    last_elapsed: Duration,

    toast: String,
    /// 输出目录可写性缓存：(探测过的目录, 是否可写, 上次探测时刻)
    ///
    /// 每帧都拿探针文件试写一次不合适（60fps 就是每秒 60 次文件创建），
    /// 按「目录变了 / 超过 2 秒」才重新探。
    out_probe: Option<(PathBuf, bool, Instant)>,

    /// 提示文案最近一次变化的时刻：变了就弹一条浮层，几秒后自己淡出
    toast_at: Option<Instant>,
    /// 上一次显示过的文案，用来判断「变了没」
    toast_seen: String,
    /// 命令行传入的图片，首帧加入队列
    pending_args: Vec<PathBuf>,
    /// 带 `--auto` 启动时，加载完图片直接开压（便于批处理/自测）
    auto_start: bool,
    /// 命令行扫描文件夹时撞到上限的说明（加入队列后弹一次）
    pending_notice: Option<String>,

    /// 磁盘上的配置快照：既是恢复来源，也是「有没有未保存改动」的比较基准
    store: Store,
    /// 参数改动后开始计时的时刻，用来做防抖
    dirty_at: Option<Instant>,
    /// 批处理/脚本运行时关掉持久化，别把一次性的参数写进用户配置
    persist_ok: bool,
    /// 正在命名新预设时的输入缓冲
    save_dialog: Option<String>,
    dialog_focus: bool,

    /// 设置窗口开着没
    settings_open: bool,
    /// 「恢复初始设置」按了第一次，等第二次确认
    reset_armed: bool,
    /// 设置页正文的自然高度（上一帧量出来的，用来定对话框高度）
    settings_h: f32,
    /// 自定义取色面板开着没（浮在设置页上的一层 Area）
    picker_open: bool,
    /// 取色面板里的十六进制输入缓冲
    hex_buf: String,

    // ---- 后台预处理（读尺寸 / 缩略图 / 预览解码）----
    /// 缩略图与元数据的工作线程
    thumbs: Worker,
    thumb_rx: Receiver<thumbs::Msg>,
    preview_worker: thumbs::PreviewWorker,
    preview_rx: Receiver<PreviewMsg>,
    /// 参数面板的滚动位置：开关展开/收起时钉住，可见区域不跟着跳
    panel_scroll: f32,
    /// 右栏选项卡：0 压缩 / 1 水印
    right_tab: u8,
    /// 右栏底部「输出」区是否展开（默认收起成一行摘要）
    out_open: bool,
    /// 切换选项卡的时间，用来做淡入
    tab_fade_at: Option<Instant>,
    /// 用户手动改过后缀（否则后缀跟随模式自动变）
    suffix_auto: bool,
    /// 用户调节过图片水印的宽度占比（没调过时标签后面带「（原始大小）」）
    wm_img_touched: bool,
    /// 批量处理时自动跟随进度切换选中项（用户手动点队列就关掉）
    auto_follow: bool,
    // ---- 队列排序 / 格式筛选 / 弹层 ----
    queue_sort: SortKey,
    queue_filter: Option<String>,
    queue_menu_open: bool,
    queue_menu_anchor: Pos2,
    /// 刚打开弹层的这一帧，不要被「点外面关闭」立刻关掉
    queue_menu_guard: bool,
    /// 预览全屏（只保留标题栏 + 预览）
    preview_full: bool,
    /// 右侧区块图标（SVG 光栅化贴图）
    card_icons: Option<icon_svg::CardIcons>,
    /// 右侧各卡片上次展开时量到的高度（压缩/尺寸/水印/输出/其他），用于折叠动画
    card_heights: [f32; 5],
    /// 关闭确认：处理中关闭窗口时先暂停并确认
    close_confirm: bool,
    close_was_running: bool,
    allow_close: bool,
    // ---- 右侧参数区卡片的展开状态 ----
    compress_open: bool,
    resize_open: bool,
    wm_open: bool,
    other_open: bool,
    /// 切到「图片」水印后延迟一点再弹选择框（先让胶囊滑过去）
    wm_pick_at: Option<Instant>,
    /// 保存位置切到「指定文件夹」后延迟一点再弹文件夹选择框
    out_pick_at: Option<Instant>,
    /// 「恢复初始设置」确认弹窗
    reset_dialog_open: bool,
    /// 预览缩放（1.0 = 适应窗口）
    zoom: f32,
    /// 预览平移
    pan: egui::Vec2,
    /// 队列换代号：清空/重导时加一，之前排队的任务回来就对不上了
    epoch: u64,
}

impl App {
    fn new(ctx: &egui::Context) -> Self {
        let store = persist::load();
        let mut settings = store.settings.clone();
        // 记住的水印图片如果已经不在了，启动就清掉并提示（否则压完才发现没水印）
        let mut startup_toast: Option<String> = None;
        let wm_path = settings.wm_image.trim().to_string();
        if !wm_path.is_empty()
            && image::image_dimensions(Path::new(&wm_path)).is_err()
        {
            settings.wm_image.clear();
            startup_toast = Some(String::from(t(
                "上次使用的水印图片找不到了，已清空，请在水印页重新选择",
            )));
        }

        let mut auto_start = false;
        let mut pending_args = Vec::new();
        let mut cli_override = false;
        let mut scan_cut = ScanCut::default();

        let mut args = std::env::args_os().skip(1);
        while let Some(arg) = args.next() {
            let text = arg.to_string_lossy().to_string();
            match text.as_str() {
                "--auto" => {
                    auto_start = true;
                    continue;
                }
                // 命令行预设尺寸，方便脚本化调用与快速验证
                "--resize-width" => {
                    if let Some(v) = args.next().and_then(|v| v.to_string_lossy().parse().ok()) {
                        settings.resize_on = true;
                        settings.resize_mode = ResizeMode::Pixels;
                        settings.px_mode = PxMode::Width;
                        settings.width = v;
                        cli_override = true;
                    }
                    continue;
                }
                "--resize-long-edge" => {
                    if let Some(v) = args.next().and_then(|v| v.to_string_lossy().parse().ok()) {
                        settings.resize_on = true;
                        settings.resize_mode = ResizeMode::LongEdge;
                        settings.long_edge = v;
                        cli_override = true;
                    }
                    continue;
                }
                // 批处理时输出目录显式指定，免得跟着界面上记住的那份走
                "--out" => {
                    if let Some(v) = args.next() {
                        settings.out_dir = v.to_string_lossy().to_string();
                        cli_override = true;
                    }
                    continue;
                }
                _ => {}
            }
            // 目录要展开成文件列表（之前只认单个文件，所以 \SpryPic.exe <目录>\ 没反应）
            let path = PathBuf::from(arg);
            if path.is_dir() {
                scan_cut.merge(collect_images(&path, &mut pending_args, 0));
            } else if is_supported(&path) {
                pending_args.push(path);
            }
        }
        let scan_notice = scan_cut.notice();

        // 先把主题偏好告诉 egui；具体用哪套配色等第一帧读到系统主题再定
        ctx.set_theme(pref_of(store.theme));
        let sys_accent = system_accent();

        // 无边框：给窗口补回缩放样式并接管命中测试。
        // 窗口可能还没建好，没装上就在帧循环里接着重试。
        #[cfg(target_os = "windows")]
        let win_hooked = win::attach("SpryPic");
        #[cfg(not(target_os = "windows"))]
        let win_hooked = false;

        // 后台线程要在结构体初始化前建好：解码全在这些线程上跑，主线程只发任务收结果
        let (thumbs, thumb_rx) = Worker::new(ctx);
        let (preview_worker, preview_rx) = thumbs::PreviewWorker::new(ctx);

        let mut app = Self {
            items: Vec::new(),
            selected: 0,
            settings,
            phase: Phase::Idle,
            progress: 0.0,
            shown_progress: 0.0,
            about_open: false,
            theme: store.theme,
            accent: store.accent,
            font: store.font.clone(),
            lang: store.lang,
            applied_font: None,
            font_filter: String::new(),
            sys_accent,
            sys_accent_at: Some(Instant::now()),
            dark: store.theme != ThemeMode::Light,
            applied: None,
            win_hooked,
            split: 0.5,
            preview_tex: None,
            out_tex: None,
            preview_dims: None,
            preview_for: None,
            pool: None,
            started_at: None,
            last_elapsed: Duration::ZERO,
            // 启动时不留欢迎语：状态栏那行删掉之后，这句只在第一帧弹一次浮层，
            // 反而像"出错了"，空着更干净
            toast: String::new(),
            out_probe: None,
            toast_at: None,
            toast_seen: String::new(),
            pending_args,
            auto_start,
            pending_notice: scan_notice,
            // 批处理与脚本化运行不写配置：一次性的命令行参数不该改掉用户记住的设置
            persist_ok: !(auto_start || cli_override),
            store,
            dirty_at: None,
            save_dialog: None,
            dialog_focus: false,
            settings_open: false,
            reset_armed: false,
            settings_h: 560.0,
            picker_open: false,
            hex_buf: String::new(),
            thumbs,
            thumb_rx,
            preview_worker,
            preview_rx,
            panel_scroll: 0.0,
            right_tab: 0,
            out_open: false,
            tab_fade_at: None,
            suffix_auto: true,
            wm_img_touched: false,
            auto_follow: false,
            queue_sort: SortKey::Name,
            queue_filter: None,
            queue_menu_open: false,
            queue_menu_anchor: Pos2::ZERO,
            queue_menu_guard: false,
            preview_full: false,
            card_icons: None,
            card_heights: [360.0, 360.0, 460.0, 420.0, 160.0],
            close_confirm: false,
            close_was_running: false,
            allow_close: false,
            compress_open: true,
            resize_open: false,
            wm_open: true,
            other_open: false,
            wm_pick_at: None,
            out_pick_at: None,
            reset_dialog_open: false,
            zoom: 1.0,
            pan: egui::Vec2::ZERO,
            epoch: 0,
        };
        i18n::set_lang(app.lang.resolve(i18n::system_lang()));
        app.sync_theme(ctx);
        if let Some(t) = startup_toast {
            app.toast = t;
        }
        // 第一帧之前把字体装好（sync_theme 只负责配色和字号，字体单独装）
        theme::install_fonts(ctx, &app.font);
        app.applied_font = Some(app.font.clone());

        // 启动默认清空队列：不恢复上次会话（只保留会话文件给「未保存就崩溃」的兜底逻辑用）
        let _ = persist::load_session();

        app
    }

    /// 解析主题 + 强调色，变了就重建样式
    ///
    /// 每帧都调，但只有 (深色, 强调色) 真的变了才会付出重建代价。
    fn sync_theme(&mut self, ctx: &egui::Context) {
        // 跟随系统强调色时隔一会儿重读一次：用户在设置里换色能跟上
        if self.accent == Accent::System {
            let stale = self
                .sys_accent_at
                .map(|t| t.elapsed() >= Duration::from_secs(2))
                .unwrap_or(true);
            if stale {
                self.sys_accent_at = Some(Instant::now());
                if let Some(c) = system_accent() {
                    self.sys_accent = Some(c);
                }
            }
        }

        ctx.set_theme(pref_of(self.theme));
        self.dark = ctx.theme() == egui::Theme::Dark;

        // 字号要量化到整数物理像素，量化结果依赖物理像素比。物理像素比变了
        // （拖到别的显示器、或者系统缩放改了）就得重新写一遍样式。
        let ppp = ctx.pixels_per_point();
        theme::set_pixels_per_point(ppp);

        let accent = self.accent_color();
        if self.applied != Some((self.dark, accent, ppp)) {
            theme::apply_style(ctx, accent);
            self.applied = Some((self.dark, accent, ppp));
        }

        // 字体只在真的换了才重装：装一次要读几 MB 字体、重建整张字形图集
        if self.applied_font.as_deref() != Some(self.font.as_str()) {
            theme::install_fonts(ctx, &self.font);
            self.applied_font = Some(self.font.clone());
        }
    }

    /// 当前实际使用的强调色；None 表示用该主题的默认色
    fn accent_color(&self) -> Option<Color32> {
        match self.accent {
            Accent::System => self.sys_accent,
            Accent::Rgb(v) => Some(rgb_of(v)),
        }
    }

    fn palette(&self) -> Palette {
        Palette::of(self.dark, self.accent_color())
    }

    /// 参数有没有还没写盘的改动
    fn settings_dirty(&self, s: &Settings) -> bool {
        s != &self.store.settings
            || self.theme != self.store.theme
            || self.accent != self.store.accent
            || self.font != self.store.font
            || self.lang != self.store.lang
    }

    /// 改完等 600ms 再落盘
    fn autosave_tick(&mut self) {
        if !self.persist_ok && self.toast.is_empty() {
            return;
        }
        if !self.settings_dirty(&self.settings) {
            self.dirty_at = None;
            return;
        }
        let now = Instant::now();
        match self.dirty_at {
            None => self.dirty_at = Some(now),
            Some(t) if now.duration_since(t) >= AUTOSAVE_DEBOUNCE => self.flush_settings(),
            Some(_) => {}
        }
    }

    fn flush_settings(&mut self) {
        if !self.persist_ok {
            return;
        }
        self.store.settings = self.settings.clone();
        self.store.theme = self.theme;
        self.store.accent = self.accent;
        self.store.font = self.font.clone();
        self.store.lang = self.lang;
        match persist::save(&self.store) {
            Ok(()) => self.dirty_at = None,
            Err(e) => {
                self.dirty_at = None;
                self.toast = tf("设置没能保存：{}", &[&e]);
            }
        }
    }

    fn save_preset(&mut self, name: String) {
        let name = name.trim().to_string();
        if name.is_empty() {
            return;
        }
        let profile = Profile::of(&self.settings);
        if let Some(p) = self.store.custom.iter_mut().find(|p| p.name == name) {
            p.profile = profile;
            self.toast = tf("预设「{}」已更新", &[&name]);
        } else {
            self.store.custom.push(persist::Preset {
                name: name.clone(),
                profile,
            });
            self.toast = tf("已保存预设「{}」", &[&name]);
        }
        self.flush_settings();
    }

    fn delete_preset(&mut self, name: &str) {
        self.store.custom.retain(|p| p.name != name);
        self.toast = tf("已删除预设「{}」", &[&name]);
        self.flush_settings();
    }

    fn checked_count(&self) -> usize {
        self.items.iter().filter(|i| i.checked).count()
    }

    fn done_count(&self) -> usize {
        self.items
            .iter()
            .filter(|i| i.checked && matches!(i.status, ItemStatus::Done | ItemStatus::Skipped))
            .count()
    }

    fn total_src(&self) -> u64 {
        self.items.iter().filter(|i| i.checked).map(|i| i.src_size).sum()
    }

    fn total_out(&self) -> u64 {
        self.items
            .iter()
            .filter(|i| i.checked && i.status == ItemStatus::Done)
            .filter_map(|i| i.out_size)
            .sum()
    }

    /// 统计队列在给定尺寸设置下的结果：会缩放的、已经是目标尺寸的、因不放大而保持的
    fn resize_stats(&self, s: &Settings) -> (usize, usize, usize) {
        let (mut scaled, mut same, mut kept) = (0, 0, 0);
        for item in self.items.iter().filter(|i| i.checked) {
            let Some((w, h)) = item.dims else { continue };
            let Some(d) = target_dims(s, w, h) else {
                continue;
            };
            if d.changed_from(w, h) {
                scaled += 1;
            } else {
                same += 1;
                if d.kept_original {
                    kept += 1;
                }
            }
        }
        (scaled, same, kept)
    }

    /// 导入。**只做廉价操作**：统计体积、入队、给后台排一条「读尺寸」任务。
    ///
    /// 之前这里对每张图同步 `image::open()` 生成缩略图，91 张 6–10 MB 的相机照片
    /// 等于在 UI 线程上连解 90 多张 24 MP 大图，窗口直接未响应。
    /// 返回这次真正加进队列的张数（调用方用来拼「已加入 N 张」的提示）
    fn add_files(&mut self, ctx: &egui::Context, paths: Vec<PathBuf>) -> usize {
        let before = self.items.len();

        // 拖进来 / 传进来的可能是文件夹：按和「添加文件夹」同一套规则展开
        // （最多 500 张、4 层，撞上限会写进提示）
        let mut cut = ScanCut::default();
        let mut flat = Vec::with_capacity(paths.len());
        for path in paths {
            if path.is_dir() {
                cut.merge(collect_images(&path, &mut flat, 0));
            } else {
                flat.push(path);
            }
        }

        let mut queued = Vec::new();
        let mut gif_added = 0usize;

        for path in flat {
            if !is_supported(&path) {
                continue;
            }
            let Ok(meta) = std::fs::metadata(&path) else {
                continue;
            };
            if !meta.is_file() || meta.len() == 0 {
                continue;
            }
            if is_gif(&path) {
                gif_added += 1;
            }
            let name = path
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| String::from(t("未命名")));
            let idx = self.items.len();
            self.items.push(QueueItem::new(name, Some(path.clone()), meta.len()));
            queued.push((idx, path));
        }

        for (idx, path) in &queued {
            self.thumbs.push(self.epoch, *idx, path, Kind::Meta);
        }

        let added = self.items.len() - before;
        if added > 0 {
            // 之前跑完过一批、现在又重新加了图：状态回到初始
            if before == 0 {
                self.phase = Phase::Idle;
                self.progress = 0.0;
                self.shown_progress = 0.0;
                self.started_at = None;
            }
            let start_name = if self.settings.wm_only {
                t("开始加水印")
            } else if self.settings.wm_on {
                t("开始压缩+水印")
            } else {
                t("开始压缩")
            };
            let mut msg = tf("已加入 {} 张图片，点「{}」处理", &[&added, &start_name]);
            // 动图只会被解成首帧：加进来时就说清楚，别等压完才发现动画没了
            if gif_added > 0 {
                msg.push_str(&tf("；其中 {} 张 GIF 动图只输出首帧", &[&gif_added]));
            }
            // 文件夹扫描撞到 500 张 / 4 层上限时也要说明，不能悄悄少收
            if let Some(why) = cut.notice() {
                msg.push_str(&format!("；{why}"));
            }
            self.toast = msg;
            if self.items.len() == added {
                // 队列原本是空的：默认选中第一张，并且强制重算预览
                // （空队列时 preview_for 可能已经记成 (0,false)，不重置就不会解码）
                self.selected = 0;
                self.preview_for = None;
            }
            ctx.request_repaint();
        } else {
            self.toast = String::from(t("没有识别到支持的图片格式"));
        }
        // 队列变了就记一笔，崩溃/关窗之后还能恢复
        self.save_session();
        added
    }

    fn add_folder(&mut self, ctx: &egui::Context) {
        let Some(dir) = rfd::FileDialog::new().pick_folder() else {
            return;
        };
        // 展开、上限与提示统一在 add_files 里处理（拖放文件夹也走同一条路）
        self.add_files(ctx, vec![dir]);
    }

    fn start(&mut self, ctx: &egui::Context) {
        // 水印开着但没设内容：直接拦下，别跑出没水印的结果
        if let Some(msg) = self.wm_problem() {
            self.toast = msg;
            self.right_tab = 1;
            return;
        }
        let settings = self.settings.clone();

        // 先探一次输出目录：系统的「受控文件夹访问」/杀软会拦未签名程序写用户目录，
        // 等压完再报「拒绝访问」既浪费 CPU 又让人以为编码器坏了
        if let Some(bad) = self.blocked_out_dir(&settings) {
            self.toast = tf(
                "输出目录不可写：{}（受控文件夹访问或权限拦截）。把「保存位置」改到程序所在目录这类可写位置，或在安全中心允许本程序",
                &[&bad.display()],
            );
            return;
        }

        // 上次被打断时留下的 .pictmp 清掉，不然输出目录里会攒一堆半成品
        for dir in self.out_dirs(&settings) {
            clean_temp_files(&dir);
        }

        let mut jobs = Vec::new();
        // 「文件夹名+序号」按队列顺序编号，跳过的项不占号
        let mut seq = 0usize;
        for (idx, item) in self.items.iter_mut().enumerate() {
            if !item.checked {
                continue;
            }
            let Some(src) = item.path.clone() else {
                continue;
            };
            item.reset();
            seq += 1;
            jobs.push(Job {
                idx,
                seq,
                src,
                settings: settings.clone(),
            });
        }

        if jobs.is_empty() {
            self.toast = String::from(t("队列里没有可处理的图片"));
            return;
        }

        self.phase = Phase::Running;
        self.progress = 0.0;
        self.started_at = Some(Instant::now());
        self.auto_follow = true;
        self.toast = if settings.wm_only {
            tf("正在加水印 {} 张…", &[&jobs.len()])
        } else {
            tf("正在压缩 {} 张…", &[&jobs.len()])
        };
        // GIF 动图只会被处理成首帧：开跑时再提醒一次，免得压完才发现动画没了
        let gif_n = self
            .items
            .iter()
            .filter(|it| it.checked && it.path.as_deref().is_some_and(is_gif))
            .count();
        if gif_n > 0 {
            self.toast.push_str(&tf("；其中 {} 张 GIF 动图只输出首帧", &[&gif_n]));
        }

        let workers = settings.concurrency as usize;
        self.pool = Some(Pool::spawn(jobs, workers, ctx.clone()));
    }

    fn pause_run(&mut self) {
        if let Some(pool) = self.pool.as_ref() {
            pool.pause(true);
        }
        if self.phase == Phase::Running {
            self.phase = Phase::Paused;
            self.toast = String::from(t("已暂停：点「继续」或按空格恢复"));
            self.save_session();
        }
    }

    fn resume_run(&mut self) {
        if let Some(pool) = self.pool.as_ref() {
            pool.pause(false);
        }
        if self.phase == Phase::Paused {
            self.phase = Phase::Running;
            self.toast = String::from(t("继续处理…"));
        }
    }

    /// 停止整批：取消队列里还没开工的任务，正在做的那张随线程自然收尾
    fn stop(&mut self) {
        if let Some(pool) = self.pool.take() {
            pool.pause(false);
            pool.cancel();
        }
        if matches!(self.phase, Phase::Running | Phase::Paused) {
            self.phase = Phase::Idle;
        }
        self.progress = self.done_count() as f32 / self.checked_count().max(1) as f32;
        self.shown_progress = self.progress;
        self.started_at = None;
        self.toast = String::from(t("已停止"));
        self.save_session();
    }

    /// 收后台回传的尺寸与缩略图。
    ///
    /// 纹理必须在主线程建（`load_texture` 会改 egui 的资源表），
    /// 但解码已经在别的线程做完了，这里只是一次显存上传，几微秒。
    fn poll_thumbs(&mut self, ctx: &egui::Context) {
        while let Ok(msg) = self.thumb_rx.try_recv() {
            if msg.epoch != self.epoch {
                continue;
            }
            let Some(item) = self.items.get_mut(msg.idx) else {
                continue;
            };
            if let Some(d) = msg.dims {
                item.dims = Some(d);
            }
            if let Some((w, h, px)) = msg.pixels {
                let img = egui::ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &px);
                item.thumb = Some(ctx.load_texture(
                    format!("thumb:{}:{}", self.epoch, msg.idx),
                    img,
                    egui::TextureOptions::LINEAR,
                ));
            }
        }
    }

    /// 收后台解码好的预览图
    ///
    /// `preview_for` 既是「已装好的 key」也是「已下单的 key」：
    /// 用户快速上下切图时，先回来的旧结果 key 对不上，直接丢掉。
    fn poll_preview(&mut self, ctx: &egui::Context) {
        while let Ok(msg) = self.preview_rx.try_recv() {
            if msg.epoch != self.epoch || Some(msg.key) != self.preview_for {
                continue;
            }
            self.preview_tex = None;
            self.out_tex = None;
            self.preview_dims = None;

            if let Some((w, h, px)) = msg.src {
                self.preview_dims = Some((w, h));
                self.preview_tex = Some(ctx.load_texture(
                    format!("preview-src:{}:{}", self.epoch, msg.key.0),
                    egui::ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &px),
                    egui::TextureOptions::LINEAR,
                ));
            }
            if let Some((w, h, px)) = msg.out {
                self.out_tex = Some(ctx.load_texture(
                    format!("preview-out:{}:{}", self.epoch, msg.key.0),
                    egui::ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &px),
                    egui::TextureOptions::LINEAR,
                ));
            }
        }
    }

    /// 队列里的格式分类（JPG/JPEG 合并、TIF/TIFF 合并）
    fn fmt_class(ext: &str) -> String {
        match ext.to_ascii_uppercase().as_str() {
            "JPG" | "JPEG" => String::from("JPEG"),
            "TIF" | "TIFF" => String::from("TIFF"),
            other => other.to_string(),
        }
    }

    fn queue_formats(&self) -> Vec<String> {
        let mut v: Vec<String> = Vec::new();
        for it in &self.items {
            let e = it
                .path
                .as_ref()
                .and_then(|p| p.extension())
                .map(|x| x.to_string_lossy().to_string())
                .unwrap_or_default();
            if e.is_empty() {
                continue;
            }
            let c = Self::fmt_class(&e);
            if !v.contains(&c) {
                v.push(c);
            }
        }
        v
    }

    /// 按格式筛选：命中的自动勾选，其它取消勾选（None = 全部勾选）
    fn apply_format_filter(&mut self, ext: Option<String>) {
        for it in self.items.iter_mut() {
            let e = it
                .path
                .as_ref()
                .and_then(|p| p.extension())
                .map(|x| x.to_string_lossy().to_string())
                .unwrap_or_default();
            let c = Self::fmt_class(&e);
            it.checked = match &ext {
                Some(f) => *f == c,
                None => true,
            };
        }
        self.queue_filter = ext;
        self.save_session();
    }

    fn sort_queue(&mut self, key: SortKey) {
        let selected_path = self.items.get(self.selected).and_then(|i| i.path.clone());
        match key {
            SortKey::Name => self
                .items
                .sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase())),
            SortKey::Size => self.items.sort_by(|a, b| b.src_size.cmp(&a.src_size)),
            SortKey::Modified => {
                let stamp = |p: &Option<std::path::PathBuf>| -> std::time::SystemTime {
                    p.as_ref()
                        .and_then(|x| std::fs::metadata(x).ok())
                        .and_then(|m| m.modified().ok())
                        .unwrap_or(std::time::UNIX_EPOCH)
                };
                self.items.sort_by(|a, b| stamp(&b.path).cmp(&stamp(&a.path)));
            }
        }
        self.queue_sort = key;
        if let Some(path) = selected_path {
            if let Some(idx) = self
                .items
                .iter()
                .position(|i| i.path.as_ref() == Some(&path))
            {
                self.selected = idx;
            }
        }
        // 索引全变了：作废在途缩略图/预览任务
        self.epoch += 1;
        self.thumbs.clear();
        for i in self.items.iter_mut() {
            if i.thumb.is_none() {
                i.thumb_req = false;
            }
        }
        self.preview_for = None;
        self.save_session();
    }

    /// 队列栏的「排序 + 筛选」弹层
    fn queue_menu_popup(&mut self, ctx: &egui::Context) {
        if !self.queue_menu_open {
            return;
        }
        let p = self.palette();
        let formats = self.queue_formats();
        let cur_sort = self.queue_sort;
        let cur_filter = self.queue_filter.clone();
        let mut new_sort: Option<SortKey> = None;
        let mut new_filter: Option<Option<String>> = None;
        let area = egui::Area::new(egui::Id::new("queue-menu"))
            .order(egui::Order::Foreground)
            .fixed_pos(self.queue_menu_anchor)
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(p.panel)
                    .stroke(Stroke::new(1.0, p.stroke))
                    .corner_radius(10)
                    .inner_margin(egui::Margin::symmetric(8, 8))
                    .shadow(egui::epaint::Shadow {
                        offset: [0, 6],
                        blur: 16,
                        spread: 0,
                        color: Color32::from_black_alpha(50),
                    })
                    .show(ui, |ui| {
                        ui.set_width(188.0);
                        ui.label(RichText::new(t("排序")).size(12.0).color(p.text_dim));
                        ui.add_space(2.0);
                        for key in SortKey::ALL {
                            let r = menu_row(ui, key.label(), cur_sort == key, p);
                            if r.clicked() {
                                new_sort = Some(key);
                            }
                        }
                        ui.add_space(6.0);
                        ui.separator();
                        ui.add_space(6.0);
                        ui.label(
                            RichText::new(t("按格式筛选（自动勾选并取消其它）"))
                                .size(12.0)
                                .color(p.text_dim),
                        );
                        ui.add_space(2.0);
                        if menu_row(ui, t("全部"), cur_filter.is_none(), p).clicked() {
                            new_filter = Some(None);
                        }
                        for f in &formats {
                            let active = cur_filter.as_deref() == Some(f.as_str());
                            if menu_row(ui, f, active, p).clicked() {
                                new_filter = Some(Some(f.clone()));
                            }
                        }
                    });
            });
        let rect = area.response.rect;
        let clicked_any = ctx.input(|i| i.pointer.any_click());
        let pos = ctx.input(|i| i.pointer.interact_pos());
        if self.queue_menu_guard {
            self.queue_menu_guard = false;
        } else if clicked_any && pos.map_or(true, |q| !rect.contains(q)) {
            self.queue_menu_open = false;
        }
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.queue_menu_open = false;
        }
        if let Some(k) = new_sort {
            self.sort_queue(k);
        }
        if let Some(f) = new_filter {
            self.apply_format_filter(f);
        }
    }

    /// 水印开着但内容无效时给出原因（用于红字提示 / 拦截开始 / 置灰按钮）
    fn wm_problem(&self) -> Option<String> {
        if !(self.settings.wm_on || self.settings.wm_only) {
            return None;
        }
        if self.settings.wm_kind == 1 {
            let p = self.settings.wm_image.trim();
            if p.is_empty() {
                return Some(String::from(t(
                    "还没选择水印图片：请到「水印」页选择一张图片",
                )));
            }
            if image::image_dimensions(Path::new(p)).is_err() {
                return Some(String::from(t(
                    "水印图片不存在或无法读取：请到「水印」页重新选择",
                )));
            }
        } else if self.settings.wm_text.trim().is_empty() {
            return Some(String::from(t(
                "水印文字不能为空：请到「水印」页填写文字",
            )));
        }
        None
    }

    fn has_output(&self) -> bool {
        self.items
            .get(self.selected)
            .and_then(|i| i.out_path.as_ref())
            .is_some()
    }

    /// 收结果、更新状态
    fn poll_pool(&mut self, _ctx: &egui::Context) {
        let mut touched_selected = false;
        let mut got_msg = false;

        {
            let Some(pool) = self.pool.as_mut() else {
                return;
            };
            for msg in pool.drain() {
                got_msg = true;
                match msg {
                    Msg::Started(i) => {
                        if let Some(it) = self.items.get_mut(i) {
                            it.status = ItemStatus::Working;
                        }
                    }
                    Msg::Done(i, o) => {
                        if let Some(it) = self.items.get_mut(i) {
                            if o.skipped {
                                it.status = ItemStatus::Skipped;
                            } else {
                                it.status = ItemStatus::Done;
                                it.out_size = Some(o.out_size);
                            }
                            it.out_path = Some(o.out_path.clone());
                            it.out_dims = Some(o.out_dims);
                            it.ms = Some(o.ms);
                            it.quality = Some(o.quality);
                            it.colors = o.colors;
                            it.note = o.note.clone();
                        }
                        if i == self.selected {
                            touched_selected = true;
                        }
                        // 跟随进度：处理完一张就切到它（预览是「刚完成的那张」）
                        if self.auto_follow {
                            self.selected = i;
                        }
                        pool.processed += 1;
                    }
                    Msg::Failed(i, e) => {
                        if let Some(it) = self.items.get_mut(i) {
                            it.status = ItemStatus::Failed;
                            it.note = Some(e);
                        }
                        if i == self.selected {
                            touched_selected = true;
                        }
                        pool.processed += 1;
                    }
                }
            }
        }

        let (processed, total) = match self.pool.as_ref() {
            Some(p) => (p.processed, p.total),
            None => return,
        };
        self.progress = processed as f32 / total.max(1) as f32;

        if processed >= total {
            self.last_elapsed = self
                .started_at
                .map(|t| t.elapsed())
                .unwrap_or(Duration::ZERO);
            self.phase = Phase::Done;
            self.pool = None;
            self.progress = 1.0;

            let failed = self
                .items
                .iter()
                .filter(|i| i.checked && i.status == ItemStatus::Failed)
                .count();
            let src = self.total_src();
            let out = self.total_out();
            let pct = 1.0 - out as f32 / src.max(1) as f32;
            let secs = format!("{:.1}", self.last_elapsed.as_secs_f32());
            let (src_s, out_s, ratio_s) = (human_size(src), human_size(out), ratio_text(pct));
            self.toast = if failed > 0 {
                tf(
                    "完成 {}，失败 {} · 用时 {}s",
                    &[&self.done_count(), &failed, &secs],
                )
            } else if self.settings.wm_only {
                tf(
                    "完成 {} 张（仅加水印）· 用时 {}s",
                    &[&self.done_count(), &secs],
                )
            } else if self.settings.wm_on {
                tf(
                    "完成 {} 张（压缩 + 水印）· {} → {}（{}）· 用时 {}s",
                    &[&self.done_count(), &src_s, &out_s, &ratio_s, &secs],
                )
            } else {
                tf(
                    "完成 {} 张 · {} → {}（{}）· 用时 {}s",
                    &[&self.done_count(), &src_s, &out_s, &ratio_s, &secs],
                )
            };
            // 一批压完就把结果记进会话：这时关窗口/断电，下次打开还能看到哪些已完成
            self.save_session();
        } else if got_msg {
            self.save_session();
        }
    }

    /// 选中项变了就下单让后台解码预览图，主线程不等
    fn sync_preview(&mut self, _ctx: &egui::Context) {
        // 水印参数也进 key：改水印时就重新解码预览
        let wm_rev = {
            use std::hash::{Hash, Hasher};
            let st = &self.settings;
            let mut h = std::collections::hash_map::DefaultHasher::new();
            // 元组最多实现到 12 元，拆成两段
            (st.wm_on, st.wm_size, st.wm_opacity, st.wm_pos, st.wm_margin,
             st.wm_tile, st.wm_gap).hash(&mut h);
            (&st.wm_text, st.wm_kind, &st.wm_image, st.wm_img_scale, st.wm_color,
             st.wm_angle).hash(&mut h);
            h.finish()
        };
        // 压缩参数也进哈希：改了参数后，旧的输出文件不再代表当前设置
        let settings_rev = {
            use std::hash::{Hash, Hasher};
            let st = &self.settings;
            let mut h = std::collections::hash_map::DefaultHasher::new();
            (st.mode as u8, st.target_kb, st.format as u8, st.quality).hash(&mut h);
            (st.resize_on, st.resize_mode as u8, st.px_mode as u8, st.width, st.height,
             st.percent, st.long_edge, st.no_upscale, st.sharpen).hash(&mut h);
            wm_rev.hash(&mut h);
            h.finish()
        };
        let key = (self.selected, self.has_output(), settings_rev);
        if self.preview_for == Some(key) {
            return;
        }
        // 只是参数变了（同一张图、同一个输出状态）：不要清空旧纹理，
        // 新图回来之前继续显示旧的，否则拖滑块时预览会一直白屏
        let same_item = self.preview_for.map_or(false, |k| k.0 == key.0);
        // 同一张图、参数变了：忽略磁盘上那份旧输出，按当前设置重新算
        let settings_changed = same_item
            && self.preview_for.map_or(false, |k| k.2 != key.2);
        // 正在拖滑块/按住鼠标时不重新解码，等松手再做（否则每次都排队解码）
        let dragging = self
            .preview_for
            .is_some()
            && same_item
            && _ctx.input(|i| i.pointer.any_down());
        if dragging {
            _ctx.request_repaint_after(std::time::Duration::from_millis(80));
            return;
        }
        self.preview_for = Some(key);
        // 不清旧纹理：切到下一张（跟随进度）时等新图回来再替换，避免中间空一截

        let Some(item) = self.items.get(self.selected) else {
            return;
        };
        let Some(src) = item.path.clone() else {
            return;
        };
        let out = if settings_changed {
            None
        } else {
            item.out_path.clone()
        };
        self.preview_worker.push(PreviewJob {
            epoch: self.epoch,
            key,
            src,
            out,
            wm: Some(self.settings.clone()),
        });
    }

    // ---------------- 各区域渲染 ----------------

    /// 自绘标题栏（系统边框已经关掉）。
    ///
    /// 左侧商标与名字、右侧系统按钮；中间整条是拖动区。
    /// 拖动/双击最大化/贴边吸附都交给系统（`win.rs` 把这块命中测试成 `HTCAPTION`），
    /// 所以这里不需要自己处理鼠标拖动——除非钩子没装上，那才退回 egui 的 StartDrag。
    fn titlebar(&mut self, ui: &mut egui::Ui) {
        const H: f32 = 44.0;
        /// 三枚系统按钮的总宽（46×3），齿轮要排在它们左边
        const BUTTONS_W: f32 = 138.0;

        let ctx = ui.ctx().clone();
        let p = self.palette();
        let ppp = ctx.pixels_per_point();
        let maxed = ctx.input(|i| i.viewport().maximized).unwrap_or(false);
        let mut toggle_settings = false;
        let mut controls_left = 0.0f32;

        egui::Panel::top("titlebar")
            .exact_size(H)
            .frame(egui::Frame::new().fill(p.panel))
            .show(ui, |ui| {
                let rect = ui.max_rect();

                // 系统按钮：贴右上角，46×32，彼此间距 0 —— 和原生窗口一致
                ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    if window_button(ui, WinButton::Close, p).clicked() {
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                    let kind = if maxed {
                        WinButton::Restore
                    } else {
                        WinButton::Maximize
                    };
                    if window_button(ui, kind, p).clicked() {
                        ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!maxed));
                    }
                    if window_button(ui, WinButton::Minimize, p).clicked() {
                        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
                    }
                });

                // 从右往左排：系统按钮 → 关于 → 齿轮 → 状态灯。
                // 系统按钮是 46 高、图标居中在 23，所以这几个也得按标题栏中线摆，
                // 否则和最小化那排差半个头
                let mut right = rect.right() - BUTTONS_W;
                let info_c = Pos2::new(right - 22.0, rect.center().y);
                if icon_button(ui, "about", info_c, 30.0, Icon::Info, self.about_open, p).clicked()
                {
                    self.about_open = true;
                }
                right -= 44.0;

                let gear_c = Pos2::new(right - 22.0, rect.center().y);
                if icon_button(
                    ui,
                    "settings",
                    gear_c,
                    30.0,
                    Icon::Settings,
                    self.settings_open,
                    p,
                )
                .clicked()
                {
                    toggle_settings = true;
                }
                right -= 44.0;

                // 「本地批量压缩 · 不联网」：第一眼就该看到的承诺，不放进设置页
                let lamp = privacy_lamp(ui, right - 4.0, rect.center().y, p);
                controls_left = lamp.left() - 6.0;

                // 品牌区：只有标志 + 名字，标语挪到右上角的状态胶囊里了
                let icon = Rect::from_min_size(
                    Pos2::new(rect.left() + 14.0, rect.center().y - 13.0),
                    Vec2::splat(26.0),
                );
                logo(ui, icon);

                // 英文名固定 Bookman、中文用默认字体，不跟随设置页的字体选择
                let en = ui.painter().layout_no_wrap(
                    String::from("SpryPic"),
                    egui::FontId::new(
                        theme::quantize_size(17.0),
                        egui::FontFamily::Name("bookman".into()),
                    ),
                    p.text,
                );
                let cn = ui.painter().layout_no_wrap(
                    String::from(i18n::brand_suffix()),
                    theme::bold_font(15.0),
                    p.text,
                );
                let cy = rect.center().y;
                let x0 = icon.right() + 11.0;
                let ey = cy - en.size().y / 2.0;
                ui.painter().galley(
                    theme::snap(&ctx, Pos2::new(x0, ey)),
                    en.clone(),
                    p.text,
                );
                ui.painter().galley(
                    theme::snap(&ctx, Pos2::new(x0 + en.size().x, ey)),
                    cn,
                    p.text,
                );

                // 告诉 Win32 哪一块能拖动、哪一块是真控件
                #[cfg(target_os = "windows")]
                win::set_zones(
                    (H * ppp).round() as i32,
                    ((rect.right() - controls_left + 6.0) * ppp).round() as i32,
                );

                // 钩子没装上时的退路：自己发 StartDrag / 双击最大化
                if !self.win_hooked {
                    let drag_rect = Rect::from_min_max(
                        rect.min,
                        Pos2::new(controls_left, rect.bottom()),
                    );
                    let resp = ui.interact(
                        drag_rect,
                        ui.scope_id().with("title-drag"),
                        Sense::click_and_drag(),
                    );
                    if resp.drag_started() {
                        ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
                    }
                    if resp.double_clicked() {
                        ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(!maxed));
                    }
                }
            });

        if toggle_settings {
            self.settings_open = !self.settings_open;
            self.reset_armed = false;
        }
    }
    /// 底部状态栏（对照轻压）：左边四组统计数字，中间贯穿式进度胶囊，
    /// 右边「打开输出目录」+ 主按钮（压完变「重新压缩」）。
    ///
    /// 统计块统一成「小灰标签 + 大号数字」两行。之前是一行挤着
    /// 「0% 0/6 张 · 原始 7.36 MB」，字号一样、没有层级，扫一眼抓不到重点。
    fn status_bar(&mut self, ui: &mut egui::Ui) {
        let p = self.palette();
        let ctx = ui.ctx().clone();
        let mut bad_click_msg: Option<String> = None;

        // 进度平滑：差得远时追得快，快到了慢慢收，数字和条都不会一格格跳
        let dt = ctx.input(|i| i.stable_dt).clamp(0.001, 0.1);
        let target = self.progress.clamp(0.0, 1.0);
        let diff = target - self.shown_progress;
        if diff.abs() > 0.002 {
            self.shown_progress += diff * (1.0 - (-dt * 11.0).exp());
            ctx.request_repaint();
        } else {
            self.shown_progress = target;
        }

        let done = self.done_count();
        let checked = self.checked_count();
        let src = self.total_src();
        let out = self.total_out();
        let has_out = out > 0;
        // 节省只按「已经处理完的」算：处理中拿全队列原始大小去除已完成的输出会显示成 -98%
        let done_src: u64 = self
            .items
            .iter()
            .filter(|i| i.checked && matches!(i.status, ItemStatus::Done | ItemStatus::Skipped))
            .map(|i| i.src_size)
            .sum();
        let saved = done_src.saturating_sub(out);
        let ratio = if has_out && done_src > 0 {
            1.0 - out as f32 / done_src as f32
        } else {
            0.0
        };

        let wm_bad = self.wm_problem();
        let can = checked > 0 && wm_bad.is_none();
        let running = self.phase == Phase::Running;
        let paused = self.phase == Phase::Paused;
        let busy = running || paused;
        let restart = !busy && (self.phase == Phase::Done || has_out);
        let shown = self.shown_progress;
        let pct = format!("{:.0}%", shown * 100.0);

        // 预计剩余时间：按已处理速度粗估（暂停时不算）
        let eta_text = if busy {
            self.pool.as_ref().and_then(|pool| {
                let el = self.started_at?.elapsed().as_secs_f32();
                let proc = pool.processed as f32;
                if proc >= 1.0 && pool.total > 0 && (pool.processed < pool.total) {
                    let remain = el / proc * (pool.total - pool.processed) as f32;
                    let m = (remain / 60.0).floor() as u32;
                    let s = (remain % 60.0).round() as u32;
                    Some(if m > 0 {
                        tf("剩余约 {} 分 {} 秒", &[&m, &s])
                    } else {
                        tf("剩余约 {} 秒", &[&s])
                    })
                } else {
                    None
                }
            })
        } else {
            None
        };

        let saved_s = if has_out {
            human_size(saved)
        } else {
            String::from("—")
        };
        let src_s = human_size(src);
        let out_s = if has_out {
            human_size(out)
        } else {
            String::from("—")
        };
        let ratio_s = ratio_text(ratio);
        let cnt_s = format!("{done} / {checked}");
        let dim_text = p.text_dim;

        let mut do_start = false;
        let mut do_pause = false;
        let mut do_resume = false;
        let mut do_stop = false;
        let mut open_out = false;

        let side_w = side_width(ui);
        const SIDE_PAD: f32 = 14.0;
        let primary_w: f32 = i18n::primary_btn_width();

        egui::Panel::bottom("status")
            .exact_size(64.0)
            .frame(
                egui::Frame::new()
                    .fill(p.panel)
                    .inner_margin(egui::Margin::symmetric(0, 0)),
            )
            .show(ui, |ui| {
                // 顶部一道分隔线：状态栏和上面的内容不能糊成一片
                let bar = ui.max_rect();
                ui.painter()
                    .hline(bar.x_range(), bar.top() + 0.5, Stroke::new(1.0, p.stroke));

                ui.horizontal_centered(|ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;

                    // ---- 左：与左侧栏同宽的一块，放 原始 / 输出 / 节省 ----
                    ui.allocate_ui_with_layout(
                        Vec2::new(side_w, 44.0),
                        Layout::left_to_right(Align::Center),
                        |ui| {
                            ui.set_min_width(side_w);
                            ui.set_max_width(side_w);
                            ui.spacing_mut().item_spacing.x = 10.0;
                            ui.add_space(SIDE_PAD);
                            stat(ui, t("原始"), &src_s, None, p.text, p);
                            stat(
                                ui,
                                t("输出"),
                                &out_s,
                                None,
                                if has_out { p.text } else { dim_text },
                                p,
                            );
                            stat(
                                ui,
                                t("节省"),
                                &saved_s,
                                if has_out {
                                    Some((ratio_s.as_str(), p.good))
                                } else {
                                    None
                                },
                                if has_out { p.text } else { dim_text },
                                p,
                            );
                        },
                    );
                    // 左侧栏右边界在底栏里延续一段，信息块正好和左栏等宽
                    ui.painter().vline(
                        bar.left() + side_w,
                        (bar.top() + 12.0)..=(bar.bottom() - 12.0),
                        Stroke::new(1.0, p.stroke),
                    );
                    ui.add_space(SIDE_PAD);

                    // ---- 右：主按钮（最右，紧贴参数面板）+ 次按钮 ----
                    let (sec_label, sec_icon, sec_w) = if busy {
                        (t("停止"), Icon::Stop, 112.0f32)
                    } else if has_out {
                        let w = if i18n::lang() == i18n::Lang::En { 164.0 } else { 140.0 };
                        (t("打开输出目录"), Icon::Folder, w)
                    } else {
                        ("", Icon::Stop, 0.0f32)
                    };
                    let buttons_w = primary_w
                        + if sec_w > 0.0 { 8.0 + sec_w } else { 0.0 }
                        + SIDE_PAD;

                    // ---- 中：进度；完成数量放在进度条右侧上方 ----
                    let bar_w = (ui.available_width() - buttons_w - 10.0).max(110.0);
                    ui.allocate_ui_with_layout(
                        Vec2::new(bar_w, 34.0),
                        Layout::top_down(Align::Min),
                        |ui| {
                            ui.spacing_mut().item_spacing.y = 0.0;
                            // 文字行定高 20：否则默认 interact_size(32) 会把行撑高，进度条就被顶到底边
                            ui.allocate_ui_with_layout(
                                Vec2::new(bar_w, 20.0),
                                Layout::left_to_right(Align::Center),
                                |ui| {
                                ui.spacing_mut().item_spacing.x = 6.0;
                                ui.label(RichText::new(t("进度")).size(12.0).color(p.text_dim));
                                ui.label(
                                    RichText::new(&pct)
                                        .font(theme::bold_font(13.0))
                                        .color(p.accent),
                                );
                                if paused {
                                    ui.label(RichText::new(t("已暂停")).size(12.0).color(p.warn));
                                } else if running {
                                    if let Some(eta) = eta_text.as_deref() {
                                        ui.label(
                                            RichText::new(eta).size(12.0).color(p.text_dim),
                                        );
                                    }
                                }
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    ui.label(
                                        RichText::new(tf("完成 {}", &[&cnt_s]))
                                            .size(12.0)
                                            .color(p.text_dim),
                                    );
                                });
                                },
                            );
                            ui.add_space(6.0);
                            progress_capsule(ui, shown, p);
                        },
                    );

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        ui.add_space(SIDE_PAD);
                        let wm = self.settings.wm_on || self.settings.wm_only;
                        let only_wm = self.settings.wm_only;
                        // 主按钮四态同位置同宽度：开始 → 暂停 → 继续 → 重新…
                        let (label, icon) = if running {
                            (t("暂停"), Some(Icon::Pause))
                        } else if paused {
                            (t("继续"), Some(Icon::Play))
                        } else if restart {
                            (
                                if only_wm {
                                    t("重新加水印")
                                } else if wm {
                                    t("重新处理")
                                } else {
                                    t("重新压缩")
                                },
                                Some(Icon::Restart),
                            )
                        } else if only_wm {
                            (t("开始加水印"), Some(Icon::Play))
                        } else if wm {
                            (t("开始压缩+水印"), Some(Icon::Play))
                        } else {
                            (t("开始压缩"), Some(Icon::Play))
                        };
                        let enabled = if busy { true } else { can };
                        if primary_button_icon(ui, label, icon, primary_w, p, enabled).clicked() {
                            if running {
                                do_pause = true;
                            } else if paused {
                                do_resume = true;
                            } else if can {
                                do_start = true;
                            } else if let Some(msg) = wm_bad.clone() {
                                bad_click_msg = Some(msg);
                            } else {
                                bad_click_msg =
                                    Some(String::from(t("队列里没有可处理的图片")));
                            }
                        }
                        if sec_w > 0.0
                            && outline_button(ui, sec_label, Some(sec_icon), sec_w, p).clicked()
                        {
                            if busy {
                                do_stop = true;
                            } else {
                                open_out = true;
                            }
                        }
                    });
                });
            });

        if do_pause {
            self.pause_run();
        }
        if do_resume {
            self.resume_run();
        }
        if do_start {
            self.start(&ctx);
        }
        if do_stop {
            self.stop();
        }
        if open_out {
            self.open_output_dir();
        }
        if let Some(msg) = bad_click_msg {
            self.toast = msg;
            // 水印有问题：把水印卡片展开，提示就在眼前
            if self.wm_problem().is_some() {
                self.wm_open = true;
            }
        }
    }

    /// 清空队列。菜单和队列面板上的「清空」都走这里，别各写一份。
    fn clear_queue(&mut self) {
        for item in self.items.iter_mut() {
            item.reset();
        }
        self.items.clear();
        self.selected = 0;
        self.preview_for = None;
        self.preview_tex = None;
        self.out_tex = None;
        self.preview_dims = None;
        // 清空后回到初始状态：否则主按钮会停在「重新压缩/重新加水印」
        self.phase = Phase::Idle;
        self.progress = 0.0;
        self.shown_progress = 0.0;
        self.started_at = None;
        self.pool = None;
        // 旧任务全部作废：不清掉的话后台还在解已经删掉的图
        self.epoch += 1;
        self.thumbs.clear();
        self.toast = String::from(t("队列已清空"));
        // 会话也清掉，下次打开不会又冒出来
        self.save_session();
    }

    /// 打开这批结果的输出目录。
    ///
    /// 优先跟结果走（每张图可能落在各自的原目录），没有结果才退回设置里
    /// 指定的目录，最后兜底到第一张图的目录——总比点了没反应强。
    fn open_output_dir(&mut self) {
        let from_out = self
            .items
            .iter()
            .filter_map(|i| i.out_path.as_ref())
            .next()
            .and_then(|p| p.parent().map(|d| d.to_path_buf()));
        let configured = {
            let d = self.settings.out_dir.trim();
            if !d.is_empty() && d != OUT_SAME_DIR && Path::new(d).is_dir() {
                Some(PathBuf::from(d))
            } else {
                None
            }
        };
        let from_src = self
            .items
            .iter()
            .filter_map(|i| i.path.as_ref())
            .next()
            .and_then(|p| p.parent().map(|d| d.to_path_buf()));
        match from_out.or(configured).or(from_src) {
            Some(d) => open_in_explorer(&d),
            None => self.toast = String::from(t("还没有可打开的位置：先加入图片或设置输出目录")),
        }
    }

    /// 提示浮层：文案一变就在预览区底部浮一条，几秒后淡出。
    ///
    /// 状态栏里那行常驻小字删掉了——提示只在「刚发生」时有意义，之后就是噪声，
    /// 而且它和「开始压缩」挤在同一行。错误类文案留久一点（6s），别让人错过。
    fn toast_overlay(&mut self, ctx: &egui::Context) {
        if self.toast != self.toast_seen {
            self.toast_seen = self.toast.clone();
            self.toast_at = Some(Instant::now());
        }
        let Some(at) = self.toast_at else {
            return;
        };
        let text = self.toast.clone();
        if text.trim().is_empty() {
            return;
        }
        let is_error = i18n::looks_like_error(&text);
        let hold: f32 = if is_error { 6.0 } else { 3.0 };
        let age = at.elapsed().as_secs_f32();
        if age > hold + 0.4 {
            self.toast_at = None;
            return;
        }
        // 最后 0.4s 淡出
        let a = if age <= hold {
            1.0
        } else {
            (1.0 - (age - hold) / 0.4).clamp(0.0, 1.0)
        };

        let p = self.palette();
        let fg = if is_error { Color32::WHITE } else { p.text }.gamma_multiply(a);
        let bg = if is_error {
            p.bad.gamma_multiply(0.92 * a)
        } else {
            p.panel_alt.gamma_multiply(0.97 * a)
        };
        let border = if is_error {
            p.bad.gamma_multiply(a)
        } else {
            p.stroke.gamma_multiply(a)
        };
        let font = theme::font(13.0);
        let layer = egui::LayerId::new(egui::Order::Tooltip, egui::Id::unique("sprypic-toast"));
        let painter = ctx.layer_painter(layer);
        let galley = painter.layout(text, font, fg, 560.0);
        let pad = Vec2::new(16.0, 9.0);
        let size = galley.size() + pad * 2.0;
        let content = ctx.content_rect();
        let center = Pos2::new(content.center().x, content.bottom() - 152.0);
        let rect = Rect::from_center_size(center, size);

        // 投影 + 底色 + 描边
        painter.rect_filled(
            rect.translate(Vec2::new(0.0, 2.0)).expand(2.0),
            11.0,
            Color32::from_black_alpha((28.0 * a) as u8),
        );
        painter.rect_filled(rect, 10.0, bg);
        painter.rect_stroke(rect, 10.0, Stroke::new(1.0, border), StrokeKind::Inside);
        painter.galley(rect.min + pad, galley, fg);

        if a < 1.0 {
            ctx.request_repaint();
        }
    }

    /// 当前这批图实际会写到哪里（「与原图同目录」时取第一张图所在目录）
    fn out_dir_now(&self) -> PathBuf {
        let d = self.settings.out_dir.trim();
        if !d.is_empty() && d != OUT_SAME_DIR {
            return PathBuf::from(d);
        }
        self.items
            .iter()
            .filter_map(|i| i.path.as_ref())
            .next()
            .and_then(|p| p.parent().map(|x| x.to_path_buf()))
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")))
    }

    /// 目录可写性（带 2 秒缓存），给参数面板的常驻提示用
    fn out_writable(&mut self, dir: &Path) -> bool {
        if let Some((d, ok, at)) = &self.out_probe {
            if d.as_path() == dir && at.elapsed() < Duration::from_secs(2) {
                return *ok;
            }
        }
        let ok = probe_dir_writable(dir);
        self.out_probe = Some((dir.to_path_buf(), ok, Instant::now()));
        ok
    }

    /// 这次批次会写到的全部目录（去重）
    fn out_dirs(&self, s: &Settings) -> Vec<PathBuf> {
        let mut dirs: Vec<PathBuf> = Vec::new();
        let d = s.out_dir.trim();
        if !d.is_empty() && d != OUT_SAME_DIR {
            dirs.push(PathBuf::from(d));
        } else {
            for item in self.items.iter().filter(|i| i.checked) {
                if let Some(dir) = item.path.as_ref().and_then(|p| p.parent()) {
                    let pb = dir.to_path_buf();
                    if !dirs.contains(&pb) {
                        dirs.push(pb);
                    }
                }
            }
        }
        dirs
    }

    /// 队列 → 会话记录（给 `persist::save_session` 用）
    fn session_items(&self) -> Vec<persist::SessionItem> {
        self.items
            .iter()
            .filter_map(|i| {
                let src = i.path.clone()?;
                Some(persist::SessionItem {
                    status: i.status,
                    src,
                    out: i.out_path.clone(),
                    out_size: i.out_size,
                })
            })
            .collect()
    }

    /// 把当前队列写进会话文件（失败就算了，不影响正在做的事）
    fn save_session(&self) {
        let _ = persist::save_session(&self.session_items());
    }

    /// 开压之前先确认输出目录能写：等压完才报「拒绝访问」是最烦人的
    fn blocked_out_dir(&self, s: &Settings) -> Option<PathBuf> {
        self.out_dirs(s).into_iter().find(|d| !probe_dir_writable(d))
    }

    /// 「关于」窗口：版本号来自 Cargo，一句话说清这是个什么工具
    fn about_window(&mut self, ctx: &egui::Context) {
        if !self.about_open {
            return;
        }
        let p = self.palette();
        let mut close = false;
        // 英文说明更长，窗口给高一点、宽一点；中文也要留足底部「自检」几行的高度
        let (w, h) = if i18n::lang() == i18n::Lang::En {
            (560.0, 494.0)
        } else {
            (520.0, 468.0)
        };
        let full = Rect::from_center_size(ctx.content_rect().center(), Vec2::new(w, h));

        egui::Area::new(egui::Id::unique("about-page"))
            .order(egui::Order::Foreground)
            .fixed_pos(full.min)
            .show(ctx, |ui| {
                ui.painter().add(
                    egui::epaint::Shadow {
                        offset: [0, 8],
                        blur: 24,
                        spread: 0,
                        color: Color32::from_black_alpha(40),
                    }
                    .as_shape(full, 12.0),
                );
                ui.painter().rect_filled(full, 12.0, p.panel);
                ui.painter().rect_stroke(
                    full,
                    12.0,
                    Stroke::new(1.0, p.stroke),
                    StrokeKind::Inside,
                );

                let head = Rect::from_min_size(full.min, Vec2::new(w, 44.0));
                dialog_header(ui, head, t("关于 SpryPic · 轻捷"), p, &mut close);

                let body = Rect::from_min_max(Pos2::new(full.left(), head.bottom()), full.max);
                ui.scope_builder(
                    egui::UiBuilder::new().max_rect(body.shrink2(Vec2::new(20.0, 16.0))),
                    |ui| {
                        ui.horizontal(|ui| {
                            let icon =
                                Rect::from_min_size(ui.cursor().min, Vec2::splat(44.0));
                            logo(ui, icon);
                            ui.add_space(54.0);
                            ui.vertical(|ui| {
                                ui.label(
                                    RichText::new(t("SpryPic · 轻捷"))
                                        .font(theme::bold_font(18.0))
                                        .color(p.text),
                                );
                                ui.label(
                                    RichText::new(tf(
                                        "版本 {}",
                                        &[&env!("CARGO_PKG_VERSION")]
                                    ))
                                    .size(13.0)
                                    .color(p.text_dim),
                                );
                            });
                        });
                        ui.add_space(14.0);
                        ui.label(
                            RichText::new(t(
                                "本地批量图片压缩与加水印：JPEG / PNG / WebP 真实重编码，文字/图片水印、只加水印都支持，参数与结果都落盘。",
                            ))
                            .size(13.0)
                            .color(p.text_dim),
                        );
                        ui.add_space(6.0);
                        ui.label(
                            RichText::new(t(
                                "纯原生渲染，没有 Electron / WebView，不联网、不上传。",
                            ))
                            .size(13.0)
                            .color(p.text_dim),
                        );
                        ui.add_space(8.0);
                        hrow(ui, 22.0, |ui| {
                            ui.label(RichText::new(t("作者：")).size(12.0).color(p.text_dim));
                            ui.hyperlink_to(
                                RichText::new("Leesing").size(13.0),
                                "https://github.com/leesing",
                            );
                        });
                        ui.add_space(2.0);
                        hrow(ui, 22.0, |ui| {
                            ui.label(
                                RichText::new(t("GitHub 开源仓库：")).size(12.0).color(p.text_dim),
                            );
                            ui.hyperlink_to(
                                RichText::new("https://github.com/leesing/spry-pic").size(13.0),
                                "https://github.com/leesing/spry-pic",
                            );
                        });
                        ui.add_space(4.0);

                        // ---- 自检 ----
                        // 写入失败（os error 5）只能靠现场判断，所以把三个关键位置的
                        // 可写性直接摆出来：用户截图一发就知道卡在哪
                        ui.add_space(12.0);
                        ui.separator();
                        ui.add_space(8.0);
                        ui.label(
                            RichText::new(t("自检 · 写入位置"))
                                .font(theme::bold_font(13.0))
                                .color(p.text),
                        );
                        ui.add_space(4.0);
                        let cfg = persist::config_path();
                        let out_dir = self.out_dir_now();
                        let exe_dir = std::env::current_exe()
                            .ok()
                            .and_then(|p| p.parent().map(|d| d.to_path_buf()))
                            .unwrap_or_else(|| PathBuf::from("."));
                        for (label, path, is_dir) in [
                            (t("配置"), cfg.clone(), false),
                            (t("输出"), out_dir.clone(), true),
                            (t("程序"), exe_dir.clone(), true),
                        ] {
                            let ok = if is_dir {
                                probe_dir_writable(&path)
                            } else {
                                persist::writable(&path)
                            };
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 6.0;
                                ui.label(
                                    RichText::new(label).size(12.0).color(p.text_dim),
                                );
                                let reserve = if i18n::lang() == i18n::Lang::En { 88.0 } else { 56.0 };
                                let avail = (ui.available_width() - reserve).max(80.0);
                                ui.allocate_ui_with_layout(
                                    Vec2::new(avail, 18.0),
                                    Layout::left_to_right(Align::Center),
                                    |ui| {
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(path.display().to_string())
                                                    .size(12.0)
                                                    .color(p.text_dim),
                                            )
                                            .truncate(),
                                        );
                                    },
                                );
                                let (color, text) = if ok {
                                    (p.good, t("可写"))
                                } else {
                                    (p.bad, t("不可写"))
                                };
                                ui.label(RichText::new(text).size(12.0).color(color));
                            });
                        }
                    },
                );
            });

        if close || ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.about_open = false;
        }
    }
    fn queue_panel(&mut self, ui: &mut egui::Ui) {
        let p = self.palette();
        // 左右侧栏同宽（24%，300~400），预览自适应
        let queue_w = side_width(ui);
        egui::Panel::left("queue")
            .resizable(false)
            .exact_size(queue_w)
            .frame(
                egui::Frame::new()
                    .fill(p.panel)
                    .inner_margin(egui::Margin::symmetric(0, 0)),
            )
            .show(ui, |ui| {
                let ctx = ui.ctx().clone();

                // 顶部固定区（左右 12 内边距；列表整行铺满、不受这个内边距影响）
                egui::Frame::new()
                    .inner_margin(egui::Margin::symmetric(12, 0))
                    .show(ui, |ui| {
                        ui.add_space(12.0);

                        const BTN_GAP: f32 = 8.0;
                        let btn_w = ((ui.available_width() - BTN_GAP) / 2.0).max(90.0);
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = BTN_GAP;
                            if add_button_plain(ui, t("添加图片"), btn_w, p).clicked() {
                                if let Some(files) = rfd::FileDialog::new()
                                    .add_filter(
                                        t("图片"),
                                        &["jpg", "jpeg", "png", "webp", "gif", "bmp", "tif", "tiff", "ico"],
                                    )
                                    .pick_files()
                                {
                                    self.add_files(&ctx, files);
                                }
                            }
                            if add_button_icon(ui, t("添加文件夹"), Icon::Folder, btn_w, p).clicked() {
                                self.add_folder(&ctx);
                            }
                        });
                        ui.add_space(10.0);

                        ui.allocate_ui_with_layout(
                            Vec2::new(ui.available_width(), 30.0),
                            Layout::left_to_right(Align::Center),
                            |ui| {
                                ui.label(
                                    RichText::new(t("队列"))
                                        .font(theme::bold_font(16.0))
                                        .color(p.text),
                                );
                                ui.add_space(2.0);
                                {
                                    // 已选数量徽章下移 2px
                                    let g = ui.painter().layout_no_wrap(
                                        tf(
                                            "已选 {} / {}",
                                            &[&self.checked_count(), &self.items.len()]
                                        ),
                                        theme::font(12.0),
                                        p.text_dim,
                                    );
                                    let (r, _) = ui.allocate_exact_size(
                                        Vec2::new(g.size().x, 30.0),
                                        Sense::hover(),
                                    );
                                    ui.painter().galley(
                                        Pos2::new(
                                            r.left(),
                                            r.center().y - g.size().y * 0.5 + 2.0,
                                        ),
                                        g,
                                        p.text_dim,
                                    );
                                }
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    ui.spacing_mut().item_spacing.x = 6.0;
                                    // 排序 + 筛选（整组下移 1px）
                                    let r = ui
                                        .allocate_ui_with_layout(
                                            Vec2::new(26.0, 30.0),
                                            Layout::top_down(Align::Center),
                                            |ui| {
                                                ui.add_space(3.0);
                                                icon_btn(
                                                    ui,
                                                    Icon::SortFilter,
                                                    26.0,
                                                    self.queue_menu_open,
                                                    p,
                                                )
                                            },
                                        )
                                        .inner;
                                    if r.clicked() {
                                        self.queue_menu_open = !self.queue_menu_open;
                                        self.queue_menu_guard = self.queue_menu_open;
                                        self.queue_menu_anchor =
                                            Pos2::new(r.rect.left(), r.rect.bottom() + 4.0);
                                    }
                                    if ghost_button_small(ui, t("清空"), p).clicked() {
                                        self.clear_queue();
                                    }
                                    if ghost_button_small(ui, t("反选"), p).clicked() {
                                        for item in self.items.iter_mut() {
                                            item.checked = !item.checked;
                                        }
                                    }
                                    if ghost_button_small(ui, t("全选"), p).clicked() {
                                        for item in self.items.iter_mut() {
                                            item.checked = true;
                                        }
                                    }
                                });
                            },
                        );
                        ui.add_space(8.0);
                    });

                if self.items.is_empty() {
                    ui.add_space(36.0);
                    ui.vertical_centered(|ui| {
                        ui.label(RichText::new(t("还没有图片")).size(15.0).color(p.text_dim));
                        ui.add_space(6.0);
                        ui.label(
                            RichText::new(t("把图片或整个文件夹拖进窗口"))
                                .size(13.0)
                                .color(p.text_dim),
                        );
                    });
                    return;
                }

                // 有「处理中」就按帧重绘，进度圈才会转
                if self.items.iter().any(|i| i.status == ItemStatus::Working) {
                    ctx.request_repaint_after(Duration::from_millis(60));
                }

                let selected = self.selected;
                let mut clicked_row = None;
                let total = self.items.len();
                let epoch = self.epoch;
                // 拆开借用：闭包里要同时改 items、往 thumbs 里塞任务
                let items = &mut self.items;
                let thumbs = &self.thumbs;

                let show_path = ui.available_width() >= 280.0;
                let row_h = if show_path { ROW_HEIGHT } else { 64.0 };
                ui.spacing_mut().item_spacing.y = 0.0;
                ScrollArea::vertical()
                    .id_salt("queue-scroll")
                    .auto_shrink([false, false])
                    .show_rows(ui, row_h, total, |ui, range| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        ui.style_mut().interaction.selectable_labels = false;
                        for i in range.clone() {
                            let item = &mut items[i];
                            if item.thumb.is_none() && !item.thumb_req {
                                if let Some(path) = item.path.clone() {
                                    item.thumb_req = true;
                                    thumbs.push(epoch, i, &path, Kind::Thumb);
                                }
                            }
                        }

                        for i in range {
                            let item = &mut items[i];
                            let is_sel = i == selected;

                            // 整行先占一块点击区，再画内容（后注册的控件在上面，勾选框抢得到点击）
                            let row_rect = Rect::from_min_size(
                                ui.cursor().min,
                                Vec2::new(ui.available_width(), row_h),
                            );
                            let row_resp =
                                ui.interact(row_rect, ui.scope_id().with(("row", i)), Sense::click());
                            // 斑马纹：整行铺满（现在左右没有额外边距了）
                            let zebra = if i % 2 == 1 {
                                p.hover.gamma_multiply(0.45)
                            } else {
                                Color32::TRANSPARENT
                            };
                            let bg = if is_sel {
                                p.selection
                            } else if row_resp.hovered() {
                                p.hover.gamma_multiply(0.55)
                            } else {
                                zebra
                            };
                            ui.painter().rect_filled(
                                row_rect.expand2(Vec2::new(0.0, 0.5)),
                                0.0,
                                bg,
                            );
                            if is_sel {
                                let bar = Rect::from_min_size(
                                    row_rect.min,
                                    Vec2::new(4.0, row_rect.height()),
                                );
                                ui.painter().rect_filled(bar, 0.0, p.accent);
                            }

                            let name = item.name.clone();
                            let status = item.status;
                            let dir = item
                                .path
                                .as_ref()
                                .and_then(|q| q.parent())
                                .map(|d| d.display().to_string())
                                .unwrap_or_default();
                            let src_size = item.src_size;
                            let out_size = item.out_size;
                            let ratio = item.saved_ratio();
                            let dims = item.dims;
                            let note = item.note.clone().unwrap_or_default();

                            // 右侧状态列：整列固定宽度（圆点/进度圈/对勾）
                            const STATUS_COL: f32 = 36.0;

                            egui::Frame::new()
                                .inner_margin(egui::Margin::symmetric(10, 6))
                                .show(ui, |ui| {
                                    ui.allocate_ui_with_layout(
                                        Vec2::new(ui.available_width(), row_h - 12.0),
                                        Layout::left_to_right(Align::Center),
                                        |ui| {
                                            check_box(ui, &mut item.checked, p);
                                            thumbnail(ui, item.thumb.as_ref(), p, 44.0);

                                            let col_w =
                                                (ui.available_width() - STATUS_COL - 8.0).max(96.0);
                                            let show_ratio = show_path && col_w >= 230.0;
                                            let avail_h = row_h - 12.0;
                                            const SUM3: f32 = 54.0; // 20 + 17 + 17
                                            const SUM2: f32 = 37.0; // 20 + 17
                                            let (gap, text_top_pad) = if show_path {
                                                let g = ((avail_h - SUM3) / 4.0).max(2.0);
                                                (g, g)
                                            } else {
                                                (
                                                    (44.0 - SUM2).max(4.0),
                                                    ((avail_h - 44.0) * 0.5 - 6.0).max(1.0),
                                                )
                                            };
                                            let text_h: f32 = if show_path { avail_h } else { 44.0 };
                                            ui.allocate_ui_with_layout(
                                                Vec2::new(col_w, text_h),
                                                Layout::top_down(Align::Min),
                                                |ui| {
                                                    ui.spacing_mut().item_spacing.y = gap;
                                                    ui.add_space(text_top_pad);

                                                    // 第一行：文件名（纯文本，格式徽章已按设计稿去掉）
                                                    ui.allocate_ui_with_layout(
                                                        Vec2::new(col_w, 20.0),
                                                        Layout::left_to_right(Align::Center),
                                                        |ui| {
                                                            ui.set_min_width(col_w);
                                                            ui.add(
                                                                egui::Label::new(
                                                                    RichText::new(name.clone())
                                                                        .size(14.0)
                                                                        .color(p.text),
                                                                )
                                                                .truncate(),
                                                            )
                                                            .on_hover_text(name.clone());
                                                        },
                                                    );

                                                    // 第二行：所在目录（窄窗口省掉）
                                                    if show_path && !dir.is_empty() {
                                                        ui.allocate_ui_with_layout(
                                                            Vec2::new(col_w, 17.0),
                                                            Layout::left_to_right(Align::Center),
                                                            |ui| {
                                                                ui.add(
                                                                    egui::Label::new(
                                                                        RichText::new(dir.clone())
                                                                            .size(12.0)
                                                                            .color(
                                                                                p.text_dim,
                                                                            ),
                                                                    )
                                                                    .truncate(),
                                                                );
                                                            },
                                                        );
                                                    }

                                                    // 第三行：体积变化 + 迷你条 + 节省率（文字与以前一致）
                                                    ui.allocate_ui_with_layout(
                                                        Vec2::new(col_w, 17.0),
                                                        Layout::left_to_right(Align::Center),
                                                        |ui| {
                                                            ui.spacing_mut().item_spacing.x = 6.0;
                                                            match (status, out_size) {
                                                                (ItemStatus::Done, Some(o))
                                                                    if o == src_size =>
                                                                {
                                                                    ui.label(
                                                                        RichText::new(human_size(
                                                                            src_size,
                                                                        ))
                                                                        .size(12.0)
                                                                        .color(p.text_dim),
                                                                    );
                                                                    ui.label(
                                                                        RichText::new(t("已是最优"))
                                                                            .size(12.0)
                                                                            .color(p.warn),
                                                                    );
                                                                }
                                                                (
                                                                    ItemStatus::Done
                                                                    | ItemStatus::Skipped,
                                                                    Some(o),
                                                                ) => {
                                                                    ui.label(
                                                                        RichText::new(format!(
                                                                            "{} → {}",
                                                                            human_size(src_size),
                                                                            human_size(o)
                                                                        ))
                                                                        .font(theme::bold_font(13.0))
                                                                        .color(p.text),
                                                                    );
                                                                    if show_ratio {
                                                                        let (bar, _) = ui.allocate_exact_size(
                                                                            Vec2::new(40.0, 4.0),
                                                                            Sense::hover(),
                                                                        );
                                                                        mini_bar(
                                                                            ui.painter(),
                                                                            bar,
                                                                            ratio,
                                                                            p.good,
                                                                            p.input_bg,
                                                                        );
                                                                        ui.label(
                                                                            RichText::new(
                                                                                ratio_text(ratio),
                                                                            )
                                                                            .font(theme::bold_font(12.0))
                                                                            .color(p.good),
                                                                        );
                                                                    }
                                                                }
                                                                (ItemStatus::Failed, _) => {
                                                                    ui.label(
                                                                        RichText::new(format!(
                                                                            "{} · {}",
                                                                            human_size(src_size),
                                                                            note
                                                                        ))
                                                                        .size(12.0)
                                                                        .color(p.bad),
                                                                    );
                                                                }
                                                                (ItemStatus::Working, _) => {
                                                                    ui.label(
                                                                        RichText::new(t("处理中…"))
                                                                            .size(12.0)
                                                                            .color(p.accent),
                                                                    );
                                                                }
                                                                _ => {
                                                                    ui.label(
                                                                        RichText::new(human_size(
                                                                            src_size,
                                                                        ))
                                                                        .size(12.0)
                                                                        .color(p.text_dim),
                                                                    );
                                                                    if let Some((w, h)) = dims {
                                                                        ui.label(
                                                                            RichText::new(format!(
                                                                                "· {w}×{h}"
                                                                            ))
                                                                            .size(12.0)
                                                                            .color(
                                                                                p.text_dim,
                                                                            ),
                                                                        );
                                                                    }
                                                                }
                                                            }
                                                        },
                                                    );
                                                },
                                            );
                                        },
                                    );
                                });

                            // 右侧状态圆点/进度圈/对勾（按设计稿）
                            {
                                let sc = Pos2::new(row_rect.right() - 20.0, row_rect.center().y);
                                match status {
                                    ItemStatus::Done => {
                                        ui.painter()
                                            .circle_filled(sc, 10.0, p.good.gamma_multiply(0.16));
                                        Icon::Check.paint_centered(
                                            ui.painter(),
                                            sc,
                                            12.0,
                                            p.good,
                                        );
                                    }
                                    ItemStatus::Working => {
                                        let t = ui.input(|i| i.time) as f32;
                                        let rot = t * 4.0;
                                        let r = 8.5;
                                        let pts: Vec<Pos2> = (0..=20)
                                            .map(|k| {
                                                let a = rot
                                                    + (k as f32 / 20.0)
                                                        * std::f32::consts::TAU
                                                        * 0.72;
                                                Pos2::new(sc.x + r * a.cos(), sc.y + r * a.sin())
                                            })
                                            .collect();
                                        ui.painter().add(egui::Shape::line(
                                            pts,
                                            Stroke::new(2.2, p.accent),
                                        ));
                                    }
                                    ItemStatus::Failed => {
                                        ui.painter()
                                            .circle_filled(sc, 10.0, p.bad.gamma_multiply(0.16));
                                        Icon::Alert.paint_centered(
                                            ui.painter(),
                                            sc,
                                            12.0,
                                            p.bad,
                                        );
                                    }
                                    ItemStatus::Skipped => {
                                        ui.painter()
                                            .circle_filled(sc, 10.0, p.warn.gamma_multiply(0.16));
                                        Icon::Alert.paint_centered(
                                            ui.painter(),
                                            sc,
                                            12.0,
                                            p.warn,
                                        );
                                    }
                                    ItemStatus::Pending => {
                                        ui.painter()
                                            .circle_stroke(sc, 8.5, Stroke::new(1.5, p.stroke));
                                    }
                                }
                            }

                            if row_resp.hovered() {
                                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                            }
                            if row_resp.clicked() {
                                clicked_row = Some(i);
                            }
                        }
                    });

                if let Some(i) = clicked_row {
                    self.selected = i;
                    self.auto_follow = false;
                }
            });
    }

    fn settings_panel(&mut self, ui: &mut egui::Ui) {
        let p = self.palette();
        // 区块图标（SVG 光栅化贴图）：只加载一次
        let icons = match self.card_icons.clone() {
            Some(i) => i,
            None => {
                let i = icon_svg::CardIcons::load(ui.ctx());
                self.card_icons = Some(i.clone());
                i
            }
        };
        let mut card_h = self.card_heights;
        let mut s = std::mem::take(&mut self.settings);
        let running = matches!(self.phase, Phase::Running | Phase::Paused);

        // 面板里不直接改 self，先把动作攒起来，等 settings 放回去再执行
        let mut picked_preset: Option<(String, Profile)> = None;
        let mut open_dialog = false;
        let mut delete_preset: Option<String> = None;
        let mut reset_defaults = false;

        // 与左侧栏同宽（24%，300~400）
        let settings_w = side_width(ui);
        egui::Panel::right("settings")
            .resizable(false)
            .exact_size(settings_w)
            .frame(
                egui::Frame::new()
                    .fill(p.bg)
                    // 外框不留边距：滚动条贴在窗口最右边；内边距放到内容里
                    .inner_margin(egui::Margin::symmetric(0, 0)),
            )
            .show(ui, |ui| {
                // ---- 顶部标题：参数方案 + 恢复默认（左右 12 内边距）----
                egui::Frame::new()
                    .inner_margin(egui::Margin::symmetric(12, 0))
                    .show(ui, |ui| {
                ui.add_space(12.0);
                ui.allocate_ui_with_layout(
                    Vec2::new(ui.available_width(), 30.0),
                    Layout::left_to_right(Align::Center),
                    |ui| {
                        ui.set_min_height(30.0);
                        ui.label(
                            RichText::new(t("参数方案"))
                                .font(theme::bold_font(16.0))
                                .color(p.text),
                        );
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ghost_button_small(ui, t("恢复默认"), p).clicked() {
                                reset_defaults = true;
                            }
                        });
                    },
                );
                    });

                // 只有用户自己在滚/在拖时才记录位置：否则内容变矮时 egui 把
                // offset 夹到 0，我们照着存就会「一开关就跳回顶部」
                let user_scrolling = ui.ctx().input(|i| {
                    i.smooth_scroll_delta != egui::Vec2::ZERO || i.pointer.any_down()
                });
                let scroll_out = ScrollArea::vertical()
                    // 固定 id：开关展开会增减控件，自动 id 一变滚动位置就归零
                    .id_salt("panel-scroll")
                    .auto_shrink([false, false])
                    .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::VisibleWhenNeeded)
                    // 钉住滚动位置：开关展开让内容变高时，视口不跟着位移
                    .vertical_scroll_offset(self.panel_scroll)
                    .show(ui, |ui| {
                        // 内容左右各留 12；滚动条在滚动区最右缘（即窗口右边）
                        egui::Frame::new()
                            .inner_margin(egui::Margin::symmetric(12, 0))
                            .show(ui, |ui|{

                        // ===================== 压缩 =====================
                        let png_out = s.format == OutFormat::Png;
                        let fmt_short = match s.format {
                            OutFormat::Keep => t("原格式"),
                            OutFormat::Jpeg => "JPG",
                            OutFormat::Png => "PNG",
                            OutFormat::Webp => "WEBP",
                            OutFormat::Avif => "AVIF",
                        };
                        let comp_summary = if s.wm_only {
                            String::from(t("未启用（只加水印）"))
                        } else if s.mode == CompressMode::TargetSize {
                            tf("目标 {} KB · {}", &[&s.target_kb, &fmt_short])
                        } else {
                            let q_label = if png_out { t("色数") } else { t("质量") };
                            tf("{} {} · {}", &[&q_label, &s.quality, &fmt_short])
                        };
                        let mut comp_on = !s.wm_only;
                        card(ui, p, |ui| {
                            // 关着的时候内容不显示，箭头也按收起画（点了不会「展开空气」）
                            let mut dummy_open = false;
                            let open_ref = if s.wm_only {
                                &mut dummy_open
                            } else {
                                &mut self.compress_open
                            };
                            card_header(
                                ui,
                                &icons.compress,
                                if s.wm_only {
                                    p.accent.gamma_multiply(0.55)
                                } else {
                                    p.accent
                                },
                                t("压缩"),
                                &comp_summary,
                                Some(&mut comp_on),
                                open_ref,
                                p,
                            );
                            // 开关：关 = 只加水印（水印未开时顺手打开，避免「什么都不做」）
                            if comp_on != !s.wm_only {
                                s.wm_only = !comp_on;
                                if s.wm_only {
                                    s.wm_on = true;
                                }
                            }
                            let body_open = self.compress_open && !s.wm_only;
                            let iid = ui.make_persistent_id("sec-anim-compress");
                            animated_section(ui, iid, body_open, &mut card_h[0], |ui| {
                                ui.add_space(8.0);
                                ui.add_enabled_ui(!s.wm_only, |ui| {
                    // ---------- 预设 ----------
                    let matched = {
                        let prof = Profile::of(&s);
                        persist::builtin_presets()
                            .into_iter()
                            .chain(self.store.custom.iter().map(|x| persist::Preset {
                                name: x.name.clone(),
                                profile: x.profile.clone(),
                            }))
                            .find(|x| x.profile == prof)
                            .map(|x| x.name)
                    };

                    ui.allocate_ui_with_layout(
                        Vec2::new(ui.available_width(), 32.0),
                        Layout::left_to_right(Align::Center),
                        |ui| {
                            ui.label(RichText::new(t("预设")).size(13.0).color(p.text_dim));
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if ghost_button(ui, t("存为预设"), 76.0, p)
                                    .on_hover_text(t("把当前这套参数存下来，下次一键套用"))
                                    .clicked()
                                {
                                    open_dialog = true;
                                }
                            });
                        },
                    );

                    egui::ComboBox::from_id_salt("preset")
                        .selected_text(matched.clone().unwrap_or_else(|| String::from(t("自定义参数"))))
                        .width(ui.available_width())
                        .show_ui(ui, |ui| {
                            ui.set_min_width(248.0);
                            for x in persist::builtin_presets() {
                                let on = matched.as_deref() == Some(x.name.as_str());
                                if ui
                                    .selectable_label(on, x.name.clone())
                                    .on_hover_text(x.profile.summary())
                                    .clicked()
                                {
                                    picked_preset = Some((x.name.clone(), x.profile.clone()));
                                    ui.close();
                                }
                            }
                            if !self.store.custom.is_empty() {
                                ui.separator();
                                for x in &self.store.custom {
                                    let on = matched.as_deref() == Some(x.name.as_str());
                                    if ui
                                        .selectable_label(on, x.name.clone())
                                        .on_hover_text(x.profile.summary())
                                        .clicked()
                                    {
                                        picked_preset =
                                            Some((x.name.clone(), x.profile.clone()));
                                        ui.close();
                                    }
                                }
                            }
                        });

                    ui.label(
                        RichText::new(Profile::of(&s).summary())
                            .size(13.0)
                            .color(p.text_dim),
                    );

                    if let Some(name) = matched.as_ref() {
                        if self.store.custom.iter().any(|x| &x.name == name) {
                            let name = name.clone();
                            if preset(ui, t("删除这个预设"), false, p).clicked() {
                                delete_preset = Some(name);
                            }
                        }
                    }

                    ui.add_space(12.0);

                    // ---------- 压缩等级 ----------
                    ui.label(RichText::new(t("压缩等级")).size(12.0).color(p.text_dim));
                    // 两档：指定质量 / 目标体积（内部仍用原来的三种策略，只是入口收成两档）
                    let by_quality = s.mode != CompressMode::TargetSize;
                    let mut pick_quality = by_quality;
                    if let Some(v) = segmented(
                        ui,
                        pick_quality,
                        &[(true, t("指定质量")), (false, t("目标体积"))],
                        p,
                    ) {
                        pick_quality = v;
                    }
                    if pick_quality != by_quality {
                        s.mode = if pick_quality {
                            CompressMode::Smaller
                        } else {
                            CompressMode::TargetSize
                        };
                    }
                    ui.add_space(6.0);

                    if pick_quality {
                        // 质量滑块（PNG 输出时按色数说话）
                        let png_out = s.format == OutFormat::Png;
                        let mut q = s.quality as u32;
                        capsule_slider(
                            ui,
                            if png_out { t("色数") } else { t("质量") },
                            &mut q,
                            10..=100,
                            "",
                            p,
                        );
                        s.quality = q.clamp(10, 100) as u8;

                        // 常用档位：点一下到对应质量，省得慢慢拖
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            let pill_w = ((ui.available_width() - 4.0 * 6.0) / 5.0).max(48.0);
                            for (label, v) in [
                                ("45", 45u8),
                                ("68", 68),
                                ("78", 78),
                                ("90", 90),
                                ("100", 100),
                            ] {
                                let active = (s.quality as i16 - v as i16).abs() <= 3;
                                if preset_sized(ui, label, active, pill_w, p).clicked() {
                                    s.quality = v;
                                }
                            }
                        });

                    } else {
                        hrow(ui, 30.0, |ui| {
                            ui.label(RichText::new(t("目标")).size(13.0).color(p.text_dim));
                            ui.add(
                                egui::DragValue::new(&mut s.target_kb)
                                    .range(20..=5000)
                                    .speed(5.0)
                                    .suffix(" KB"),
                            );
                        });
                        ui.label(
                            RichText::new(t("先压进预算（PNG 先量化、其它先调质量），装不下才缩长宽"))
                                .size(12.0)
                                .color(p.text_dim),
                        );
                    }

                    ui.add_space(10.0);

                    // ---------- 输出格式 ----------
                    ui.label(RichText::new(t("输出格式")).size(12.0).color(p.text_dim));
                    egui::ComboBox::from_id_salt("fmt")
                        .selected_text(s.format.label())
                        .width(ui.available_width())
                        .show_ui(ui, |ui| {
                            for f in OutFormat::ALL {
                                ui.selectable_value(&mut s.format, f, f.label());
                            }
                        })
                        .response
                        .on_hover_text(format_desc(s.format));

                                });
                            });
                        });
                        ui.add_space(4.0);

                        // ===================== 尺寸调整 =====================
                        let resize_summary = if !s.resize_on {
                            String::from(t("未启用"))
                        } else {
                            match s.resize_mode {
                                ResizeMode::Pixels => match s.px_mode {
                                    PxMode::Contain => {
                                        tf("{}×{} 内", &[&s.width, &s.height])
                                    }
                                    PxMode::Width => tf("宽 {}", &[&s.width]),
                                    PxMode::Height => tf("高 {}", &[&s.height]),
                                    PxMode::Exact => format!("{}×{}", s.width, s.height),
                                },
                                ResizeMode::Percent => format!("{}%", s.percent),
                                ResizeMode::LongEdge => tf("长边 {}", &[&s.long_edge]),
                            }
                        };
                        let resize_on_before = s.resize_on;
                        card(ui, p, |ui| {
                            let mut dummy_open = false;
                            let open_ref = if s.resize_on {
                                &mut self.resize_open
                            } else {
                                &mut dummy_open
                            };
                            card_header(
                                ui,
                                &icons.resize,
                                if s.resize_on {
                                    p.accent
                                } else {
                                    p.accent.gamma_multiply(0.55)
                                },
                                t("尺寸调整"),
                                &resize_summary,
                                Some(&mut s.resize_on),
                                open_ref,
                                p,
                            );
                            // 打开开关 → 自动展开
                            if s.resize_on && !resize_on_before {
                                self.resize_open = true;
                            }
                            let body_open = self.resize_open && s.resize_on;
                            let iid = ui.make_persistent_id("sec-anim-resize");
                            animated_section(ui, iid, body_open, &mut card_h[1], |ui| {
                                ui.add_space(8.0);
                    if s.resize_on {
                        // 五种缩放方式收进一个下拉，避免两排胶囊把面板撑得很高
                        #[derive(Clone, Copy, PartialEq, Eq)]
                        enum SizeMode {
                            Percent,
                            LongEdge,
                            Width,
                            Height,
                            Exact,
                        }
                        let cur = match (s.resize_mode, s.px_mode) {
                            (ResizeMode::Percent, _) => SizeMode::Percent,
                            (ResizeMode::LongEdge, _) => SizeMode::LongEdge,
                            (ResizeMode::Pixels, PxMode::Width) => SizeMode::Width,
                            (ResizeMode::Pixels, PxMode::Height) => SizeMode::Height,
                            _ => SizeMode::Exact,
                        };
                        let label_of = |m: SizeMode| match m {
                            SizeMode::Percent => t("按百分比"),
                            SizeMode::LongEdge => t("按最长边"),
                            SizeMode::Width => t("指定宽度"),
                            SizeMode::Height => t("指定高度"),
                            SizeMode::Exact => t("自定义宽 × 高"),
                        };
                        let mut pick = cur;
                        egui::ComboBox::from_id_salt("size-mode")
                            .selected_text(label_of(cur))
                            .width(ui.available_width())
                            .show_ui(ui, |ui| {
                                for m in [
                                    SizeMode::Percent,
                                    SizeMode::LongEdge,
                                    SizeMode::Width,
                                    SizeMode::Height,
                                    SizeMode::Exact,
                                ] {
                                    ui.selectable_value(&mut pick, m, label_of(m));
                                }
                            });
                        if pick != cur {
                            match pick {
                                SizeMode::Percent => s.resize_mode = ResizeMode::Percent,
                                SizeMode::LongEdge => s.resize_mode = ResizeMode::LongEdge,
                                SizeMode::Width => {
                                    s.resize_mode = ResizeMode::Pixels;
                                    s.px_mode = PxMode::Width;
                                }
                                SizeMode::Height => {
                                    s.resize_mode = ResizeMode::Pixels;
                                    s.px_mode = PxMode::Height;
                                }
                                SizeMode::Exact => {
                                    s.resize_mode = ResizeMode::Pixels;
                                    s.px_mode = PxMode::Exact;
                                }
                            }
                        }

                        ui.add_space(6.0);
                        // 数值行：统一成「输入框 + 单位」的样子
                        match cur {
                            SizeMode::Percent => {
                                capsule_slider(ui, t("缩放比例"), &mut s.percent, 5..=200, " %", p);
                            }
                            SizeMode::LongEdge => {
                                ui.horizontal(|ui| {
                                    ui.add(
                                        egui::DragValue::new(&mut s.long_edge)
                                            .range(16..=20000)
                                            .speed(4.0),
                                    );
                                    ui.label(
                                        RichText::new(t("px 最长边")).size(12.0).color(p.text_dim),
                                    );
                                });
                            }
                            SizeMode::Width => {
                                ui.horizontal(|ui| {
                                    ui.add(
                                        egui::DragValue::new(&mut s.width)
                                            .range(16..=20000)
                                            .speed(4.0),
                                    );
                                    ui.label(RichText::new(t("px 宽")).size(12.0).color(p.text_dim));
                                });
                            }
                            SizeMode::Height => {
                                ui.horizontal(|ui| {
                                    ui.add(
                                        egui::DragValue::new(&mut s.height)
                                            .range(16..=20000)
                                            .speed(4.0),
                                    );
                                    ui.label(RichText::new(t("px 高")).size(12.0).color(p.text_dim));
                                });
                            }
                            SizeMode::Exact => {
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 6.0;
                                    ui.add(
                                        egui::DragValue::new(&mut s.width)
                                            .range(16..=20000)
                                            .speed(4.0),
                                    );
                                    ui.label(RichText::new(t("宽")).size(12.0).color(p.text_dim));
                                    ui.label(RichText::new("×").size(12.0).color(p.text_dim));
                                    ui.add(
                                        egui::DragValue::new(&mut s.height)
                                            .range(16..=20000)
                                            .speed(4.0),
                                    );
                                    ui.label(RichText::new(t("高")).size(12.0).color(p.text_dim));
                                });
                            }
                        }

                        // 常用值
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            if cur == SizeMode::Percent {
                                for v in [25u32, 50, 75] {
                                    if preset(ui, &format!("{}%", v), s.percent == v, p).clicked() {
                                        s.percent = v;
                                    }
                                }
                            } else if cur == SizeMode::LongEdge {
                                for v in [720u32, 1080, 1440, 2160, 2560] {
                                    if preset(ui, &v.to_string(), s.long_edge == v, p).clicked() {
                                        s.long_edge = v;
                                    }
                                }
                            } else if cur == SizeMode::Exact {
                                // 说明放到「锁定宽高比例」的 tooltip 里
                            } else {
                                for v in [1280u32, 1920, 2560, 3840] {
                                    let active = if cur == SizeMode::Height {
                                        s.height == v
                                    } else {
                                        s.width == v
                                    };
                                    if preset(ui, &v.to_string(), active, p).clicked() {
                                        if cur == SizeMode::Height {
                                            s.height = v;
                                        } else {
                                            s.width = v;
                                        }
                                    }
                                }
                            }
                        });

                        // 锁定宽高比例：自定义宽高时决定「等比放入」还是「精确拉伸」
                        ui.add_space(4.0);
                        if cur == SizeMode::Exact {
                            let mut lock = s.px_mode == PxMode::Contain;
                            if switch(ui, t("锁定宽高比例"), &mut lock, p)
                                .on_hover_text(t("等比缩放并完整放入框内"))
                                .clicked()
                            {
                                s.px_mode = if lock { PxMode::Contain } else { PxMode::Exact };
                            }
                        }

                        ui.add_space(2.0);
                        switch(ui, t("不放大图片"), &mut s.no_upscale, p)
                            .on_hover_text(t("原图小于目标尺寸时保持原样"));

                        ui.add_space(2.0);
                        // 换算预览：用选中图算，队列其它图按各自比例
                        match self.items.get(self.selected).and_then(|i| i.dims) {
                            Some((w, h)) => match target_dims(&s, w, h) {
                                Some(d) if d.changed_from(w, h) => {
                                    ui.label(
                                        RichText::new(format!(
                                            "{}×{} → {}×{}",
                                            w, h, d.w, d.h
                                        ))
                                        .size(12.0)
                                        .color(p.text_dim),
                                    );
                                }
                                Some(d) => {
                                    let mut line = tf("{}×{} → 不变", &[&w, &h]);
                                    if d.kept_original {
                                        line.push_str(t("（原图更小，保持原样）"));
                                    }
                                    ui.label(RichText::new(line).size(12.0).color(p.text_dim));
                                }
                                None => {}
                            },
                            None => {}
                        }
                        // 整批统计
                        let (scaled, same, kept) = self.resize_stats(&s);
                        if scaled + same > 0 {
                            let mut line = tf("队列 {} 张会缩放", &[&scaled]);
                            if same > 0 {
                                line.push_str(&tf("，{} 张已是目标尺寸", &[&same]));
                            }
                            if kept > 0 {
                                line.push_str(&tf("，{} 张保持原样", &[&kept]));
                            }
                            ui.label(RichText::new(line).size(12.0).color(p.text_dim));
                        }
                    }
                            });
                        });
                        ui.add_space(4.0);

                        // ===================== 水印 =====================
                        let wm_pos_txt = [
                            t("左上"), t("上中"), t("右上"), t("左中"), t("居中"), t("右中"),
                            t("左下"), t("下中"), t("右下"),
                        ]
                        .get(s.wm_pos.min(8) as usize)
                        .copied()
                        .unwrap_or("");
                        let wm_summary = if !s.wm_on {
                            String::from(t("未启用"))
                        } else {
                            let kind = if s.wm_kind == 1 { t("图片水印") } else { t("文字水印") };
                            tf("{} · {}", &[&kind, &wm_pos_txt])
                        };
                        card(ui, p, |ui| {
                            let mut dummy_open = false;
                            let open_ref = if s.wm_on {
                                &mut self.wm_open
                            } else {
                                &mut dummy_open
                            };
                            card_header(
                                ui,
                                &icons.watermark,
                                if s.wm_on {
                                    p.accent
                                } else {
                                    p.accent.gamma_multiply(0.55)
                                },
                                t("水印"),
                                &wm_summary,
                                Some(&mut s.wm_on),
                                open_ref,
                                p,
                            );
                            if !s.wm_on {
                                s.wm_only = false;
                            }
                            let body_open = self.wm_open && s.wm_on;
                            let iid = ui.make_persistent_id("sec-anim-watermark");
                            animated_section(ui, iid, body_open, &mut card_h[2], |ui| {
                                ui.add_space(4.0);
                        ui.add_enabled_ui(s.wm_on, |ui| {
                            ui.add_space(2.0);
                            if let Some(v) = segmented(
                                ui,
                                s.wm_kind,
                                &[(0u32, t("文字")), (1u32, t("图片"))],
                                p,
                            ) {
                                let switched = s.wm_kind != v;
                                s.wm_kind = v;
                                // 点到「图片」：这一帧先让胶囊切过去，下一帧再弹选择框
                                if v == 1 && (switched || s.wm_image.is_empty()) {
                                    // 等胶囊滑动画（0.14s）走完再弹框
                                    self.wm_pick_at =
                                        Some(Instant::now() + Duration::from_millis(180));
                                } else if v == 0 {
                                    self.wm_pick_at = None;
                                }
                            }
                            ui.add_space(4.0);
                            if s.wm_kind == 0 {
                                let text_bad = s.wm_text.trim().is_empty();
                                hrow(ui, 30.0, |ui| {
                                    ui.label(RichText::new(t("文字")).size(13.0).color(p.text_dim));
                                    let r = ui.add(
                                        line_edit(&mut s.wm_text, ui.available_width() - 52.0)
                                            .hint_text("SpryPic"),
                                    );
                                    if text_bad {
                                        ui.painter().rect_stroke(
                                            r.rect.expand(1.0),
                                            6.0,
                                            Stroke::new(1.5, p.bad),
                                            StrokeKind::Outside,
                                        );
                                    }
                                });
                                if text_bad {
                                    ui.label(
                                        RichText::new(t("水印文字不能为空（可用 {name} {date}）"))
                                            .size(12.0)
                                            .color(p.bad),
                                    );
                                }
                                capsule_slider(ui, t("字号"), &mut s.wm_size, 1..=20, " %", p);
                                ui.add_space(4.0);
                                ui.label(RichText::new(t("颜色")).size(12.0).color(p.text_dim));
                                ui.add_space(2.0);
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 10.0;
                                    for (name, c) in [
                                        (t("白色"), 0xFFFFFFu32),
                                        (t("黑色"), 0x000000),
                                        (t("灰色"), 0x808080),
                                        (t("红色"), 0xE53935),
                                        (t("蓝色"), 0x1E88E5),
                                        (t("黄色"), 0xFDD835),
                                    ] {
                                        let r = ((c >> 16) & 0xFF) as u8;
                                        let g = ((c >> 8) & 0xFF) as u8;
                                        let b = (c & 0xFF) as u8;
                                        let on = s.wm_color == c;
                                        // 固定 26x26 的命中区：正圆、无文字、无 hover 变化
                                        // （hover 改样式会让行高抖动）
                                        let (rect, resp) = ui.allocate_exact_size(
                                            Vec2::splat(26.0),
                                            Sense::click(),
                                        );
                                        let center = rect.center();
                                        ui.painter().circle_filled(
                                            center,
                                            9.0,
                                            Color32::from_rgb(r, g, b),
                                        );
                                        ui.painter().circle_stroke(
                                            center,
                                            9.0,
                                            Stroke::new(1.0, p.stroke),
                                        );
                                        if on {
                                            ui.painter().circle_stroke(
                                                center,
                                                12.0,
                                                Stroke::new(2.0, p.accent),
                                            );
                                        }
                                        if resp.on_hover_text(name).clicked() {
                                            s.wm_color = c;
                                        }
                                    }
                                });
                            } else {
                                // 一行：路径输入框（占满）+ 选择按钮
                                let path_now = s.wm_image.trim().to_string();
                                let path_bad = path_now.is_empty();
                                let path_missing = !path_bad
                                    && image::image_dimensions(Path::new(&path_now)).is_err();
                                hrow(ui, 30.0, |ui| {
                                    let r = ui.add(
                                        line_edit(&mut s.wm_image, ui.available_width() - 54.0)
                                            .hint_text(t("未选择水印图片")),
                                    );
                                    if path_bad || path_missing {
                                        ui.painter().rect_stroke(
                                            r.rect.expand(1.0),
                                            6.0,
                                            Stroke::new(1.5, p.bad),
                                            StrokeKind::Outside,
                                        );
                                    }
                                    if ghost_button(ui, t("选择"), 48.0, p).clicked() {
                                        if let Some(f) = rfd::FileDialog::new()
                                            .add_filter(
                                                t("图片"),
                                                &["png", "jpg", "jpeg", "webp", "bmp", "gif"],
                                            )
                                            .pick_file()
                                        {
                                            s.wm_image = f.display().to_string();
                                            s.wm_img_scale = 100;
                                            self.wm_img_touched = false;
                                        }
                                    }
                                });
                                if path_bad {
                                    ui.label(
                                        RichText::new(t("还没选择水印图片"))
                                            .size(12.0)
                                            .color(p.bad),
                                    );
                                } else if path_missing {
                                    ui.label(
                                        RichText::new(t("水印图片不存在或无法读取，请重新选择"))
                                            .size(12.0)
                                            .color(p.bad),
                                    );
                                }
                                {
                                    let before = s.wm_img_scale;
                                    let label = if self.wm_img_touched || s.wm_img_scale != 100 {
                                        t("宽度占比")
                                    } else {
                                        t("宽度占比（原始大小）")
                                    };
                                    capsule_slider(ui, label, &mut s.wm_img_scale, 1..=300, " %", p);
                                    if s.wm_img_scale != before {
                                        self.wm_img_touched = true;
                                    }
                                }
                            }
                            capsule_slider(ui, t("不透明度"), &mut s.wm_opacity, 5..=100, " %", p);
                            capsule_slider(ui, t("旋转"), &mut s.wm_angle, 0..=90, " °", p);
                            ui.add_space(4.0);
                            let pos_names = [
                                t("左上"), t("上"), t("右上"), t("左"), t("居中"), t("右"),
                                t("左下"), t("下"), t("右下"),
                            ];
                            hrow(ui, 30.0, |ui| {
                                ui.label(RichText::new(t("位置")).size(13.0).color(p.text_dim));
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    egui::ComboBox::from_id_salt("wm-pos")
                                        .selected_text(pos_names[(s.wm_pos as usize).min(8)])
                                        .width(150.0)
                                        .show_ui(ui, |ui| {
                                            for row in 0..3u32 {
                                                ui.horizontal(|ui| {
                                                    ui.spacing_mut().item_spacing.x = 4.0;
                                                    for col in 0..3u32 {
                                                        let idx = row * 3 + col;
                                                        let active = s.wm_pos == idx;
                                                        let mut b = egui::Button::new(
                                                            RichText::new(pos_names[idx as usize])
                                                                .size(12.0),
                                                        )
                                                        .min_size(Vec2::new(48.0, 26.0))
                                                        .corner_radius(6);
                                                        if active {
                                                            b = b.fill(
                                                                p.accent.gamma_multiply(0.25),
                                                            );
                                                        }
                                                        if ui.add(b).clicked() {
                                                            s.wm_pos = idx;
                                                        }
                                                    }
                                                });
                                            }
                                        });
                                });
                            });
                            ui.add_space(4.0);
                            capsule_slider(ui, t("边距"), &mut s.wm_margin, 0..=20, " %", p);
                            switch(ui, t("平铺"), &mut s.wm_tile, p);
                            if s.wm_tile {
                                capsule_slider(ui, t("间距"), &mut s.wm_gap, 0..=300, " %", p);
                            }
                        });

                            });
                        });
                        // 后缀跟随模式自动变（用户手动改过后就不动）
                        if self.suffix_auto {
                            let want = if s.wm_only {
                                "_wm"
                            } else if s.wm_on {
                                "_sprypic"
                            } else {
                                "_min"
                            };
                            if s.suffix != want {
                                s.suffix = String::from(want);
                            }
                        }
                        ui.add_space(4.0);

                        // ===================== 输出 =====================
                        let same_dir = s.out_dir.trim().is_empty()
                            || s.out_dir.trim() == OUT_SAME_DIR;
                        let dir_label = if same_dir {
                            String::from(t("原文件夹"))
                        } else {
                            Path::new(s.out_dir.trim())
                                .file_name()
                                .map(|x| x.to_string_lossy().to_string())
                                .unwrap_or_else(|| s.out_dir.clone())
                        };
                        let default_tpl = s.name_template.trim() == "{name}{suffix}";
                        let out_summary = if same_dir && default_tpl {
                            String::from(t("原文件夹 · 原文件名+后缀"))
                        } else if same_dir {
                            tf("原文件夹 · {}", &[&s.name_template.trim()])
                        } else if default_tpl {
                            tf("{} · 原文件名+后缀", &[&dir_label])
                        } else {
                            format!("{} · {}", dir_label, s.name_template.trim())
                        };
                        card(ui, p, |ui| {
                            card_header(
                                ui,
                                &icons.output,
                                p.accent,
                                t("输出"),
                                &out_summary,
                                None,
                                &mut self.out_open,
                                p,
                            );
                            let iid = ui.make_persistent_id("sec-anim-output");
                            animated_section(ui, iid, self.out_open, &mut card_h[3], |ui| {
                                ui.add_space(8.0);
                    // ---------- 保存位置 ----------
                    section_label(ui, t("保存位置"), p);
                    let same = s.out_dir.trim().is_empty()
                        || s.out_dir.trim() == OUT_SAME_DIR;
                    // 等待选择文件夹期间，先让胶囊停在「指定文件夹」上
                    let showing_same = same && self.out_pick_at.is_none();
                    if let Some(v) = segmented(
                        ui,
                        showing_same,
                        &[(true, t("原文件夹")), (false, t("指定文件夹"))],
                        p,
                    ) {
                        if v {
                            s.out_dir.clear();
                            self.out_pick_at = None;
                        } else if same {
                            // 先让胶囊滑过去，等动画走完再弹文件夹选择框
                            self.out_pick_at =
                                Some(Instant::now() + Duration::from_millis(180));
                        }
                    }
                    if !same {
                        ui.add_space(4.0);
                        hrow(ui, 30.0, |ui| {
                            ui.add(line_edit(&mut s.out_dir, ui.available_width() - 54.0));
                            if ghost_button(ui, t("选择"), 48.0, p).clicked() {
                                if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                                    s.out_dir = dir.display().to_string();
                                }
                            }
                        });
                    }
                    // 输出目录写不进去时常驻红字提示：Windows 的「受控文件夹访问」
                    // 会拦未签名程序写用户目录，等压完才报错太晚
                    {
                        let probe_dir = {
                            let d = s.out_dir.trim();
                            if !d.is_empty() && d != OUT_SAME_DIR {
                                Some(PathBuf::from(d))
                            } else {
                                self.items
                                    .iter()
                                    .filter_map(|i| i.path.as_ref())
                                    .next()
                                    .and_then(|p| p.parent())
                                    .map(|d| d.to_path_buf())
                            }
                        };
                        if let Some(dir) = probe_dir {
                            if !self.out_writable(&dir) {
                                ui.label(
                                    RichText::new(t("这个位置写不进去（受控文件夹访问 / 权限），压缩会失败"))
                                        .size(13.0)
                                        .color(p.bad),
                                );
                                ui.add_space(4.0);
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 8.0;
                                    if preset(ui, t("改到程序目录"), false, p)
                                        .on_hover_text(t("在程序旁边建一个「输出」文件夹，那个位置通常允许写"))
                                        .clicked()
                                    {
                                        if let Some(dir) = std::env::current_exe()
                                            .ok()
                                            .and_then(|p| p.parent().map(|d| d.to_path_buf()))
                                        {
                                            s.out_dir =
                                                dir.join(t("输出")).display().to_string();
                                            self.out_probe = None;
                                        }
                                    }
                                    ui.label(
                                        RichText::new(t("或在安全中心允许本程序"))
                                            .size(12.0)
                                            .color(p.text_dim),
                                    );
                                });
                            }
                        }
                    }
                    ui.add_space(2.0);
                    // 文件名模板：一个输入框 + 占位符胶囊，点胶囊就把它插到末尾
                    ui.label(RichText::new(t("重命名格式")).size(12.0).color(p.text_dim));
                    ui.add_space(2.0);
                    ui.add(
                        line_edit(&mut s.name_template, ui.available_width())
                            .hint_text("{name}{suffix}"),
                    );
                    ui.add_space(4.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        for (tok, tip) in [
                            ("{name}", t("原文件名（不含扩展名）")),
                            ("{suffix}", t("后缀输入框里的内容，如 _min")),
                            ("{index}", t("批次序号，位数随队列规模自动扩展")),
                            ("{date}", t("源文件修改日期，形如 20241214")),
                            ("{width}", t("缩放后的宽度（像素）")),
                            ("{height}", t("缩放后的高度（像素）")),
                            ("{foldername}", t("源文件所在文件夹名")),
                        ] {
                            // 已包含在模板里就高亮，再点一次移除
                            let on = s.name_template.contains(tok);
                            if preset(ui, tok, on, p)
                                .on_hover_text(tip)
                                .clicked()
                            {
                                if on {
                                    s.name_template = s.name_template.replace(tok, "");
                                } else {
                                    s.name_template.push_str(tok);
                                }
                            }
                        }
                    });

                    // 后缀（模板里用到 {suffix} 才生效）
                    hrow(ui, 30.0, |ui| {
                        ui.label(RichText::new(t("后缀")).size(13.0).color(p.text_dim));
                        if ui.add(line_edit(&mut s.suffix, 90.0).hint_text("_min")).changed() {
                            self.suffix_auto = false;
                        }
                    });
                    // 示例单独一行：名字太长时中间省略，扩展名始终保留
                    {
                        let sample = sample_name(&s, self.items.get(self.selected));
                        let shown = elide_name(&sample, 34);
                        let col = p.text_dim;
                        let g1 = ui
                            .painter()
                            .layout_no_wrap(String::from(t("例：")), theme::font(12.0), col);
                        let g2 = ui
                            .painter()
                            .layout_no_wrap(shown, theme::font(12.0), col);
                        let w = g1.size().x + g2.size().x;
                        let h = g1.size().y.max(g2.size().y);
                        let (r, _) =
                            ui.allocate_exact_size(Vec2::new(w, h), Sense::hover());
                        // 「例：」下移 1px 对齐
                        let w1 = g1.size().x;
                        ui.painter()
                            .galley(Pos2::new(r.left(), r.top() + 1.0), g1.clone(), col);
                        ui.painter()
                            .galley(Pos2::new(r.left() + w1, r.top()), g2, col);
                    }
                    hrow(ui, 30.0, |ui| {
                        ui.label(RichText::new(t("重名时")).size(13.0).color(p.text_dim));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            egui::ComboBox::from_id_salt("conflict")
                                .selected_text(s.conflict.label())
                                .width(140.0)
                                .show_ui(ui, |ui| {
                                    for c in Conflict::ALL {
                                        ui.selectable_value(&mut s.conflict, c, c.label());
                                    }
                                });
                        });
                    });

                    // 覆盖原图是唯一不可撤销的选项，给它一块醒目的警示
                    if s.conflict == Conflict::Overwrite {
                        ui.add_space(6.0);
                        egui::Frame::new()
                            .fill(p.bad.gamma_multiply(0.14))
                            .corner_radius(7)
                            .inner_margin(egui::Margin::symmetric(9, 7))
                            .show(ui, |ui| {
                                ui.label(
                                    RichText::new(t("正在覆盖原图"))
                                        .size(13.0)
                                        .strong()
                                        .color(p.bad),
                                );
                                ui.label(
                                    RichText::new(t(
                                        "源文件会被直接改写，没有撤销。这项不会被记住，下次打开自动回到「加后缀另存」。",
                                    ))
                                    .size(13.0)
                                    .color(p.text_dim),
                                );
                            });
                    }
                            });
                        });
                        ui.add_space(4.0);

                        // ===================== 其他 =====================
                        card(ui, p, |ui| {
                            card_header(
                                ui,
                                &icons.other,
                                p.accent,
                                t("其他"),
                                "",
                                None,
                                &mut self.other_open,
                                p,
                            );
                            let iid = ui.make_persistent_id("sec-anim-other");
                            animated_section(ui, iid, self.other_open, &mut card_h[4], |ui| {
                                ui.add_space(8.0);
                    // ---------- 其他（默认展开，不做折叠）----------
                    ui.add_enabled_ui(!running, |ui| {
                        let exif_tip = format!(
                            "{}\n{}",
                            t("相机、镜头、时间、GPS 原样带走，方向和宽高按新尺寸改。"),
                            t("注意：GPS 位置也会保留，对外发图前想清楚。")
                        );
                        switch(ui, t("保留 EXIF"), &mut s.keep_exif, p).on_hover_text(exif_tip);
                        
                        ui.add_space(8.0);
                        capsule_slider(ui, t("并发数"), &mut s.concurrency, 1..=16, "", p);
                    });
                            });
                        });

                        ui.add_space(8.0);
                            });
                    });
                // 用户滚动后把新位置记下来，下一帧继续钉住
                if user_scrolling {
                    let off = scroll_out.state.clamped_offset().y;
                    if (off - self.panel_scroll).abs() > 0.5 {
                        self.panel_scroll = off;
                    }
                }
            });

        self.card_heights = card_h;
        self.settings = s;

        // ---- 面板里的动作在这里统一落地 ----
        if let Some((name, profile)) = picked_preset {
            profile.apply_to(&mut self.settings);
            self.toast = tf("已套用预设「{}」", &[&name]);
            self.dirty_at = Some(Instant::now());
        }
        if open_dialog {
            self.save_dialog = Some(String::new());
            self.dialog_focus = true;
        }
        if let Some(name) = delete_preset {
            self.delete_preset(&name);
        }
        if reset_defaults {
            // 只重置压缩参数，保存位置和并发是这台机器的环境，留着
            let dir = self.settings.out_dir.clone();
            let conc = self.settings.concurrency;
            let mut d = Settings::default();
            d.out_dir = dir;
            d.concurrency = conc;
            self.settings = d;
            self.toast = String::from(t("已恢复默认参数（保存位置保持不变）"));
            self.dirty_at = Some(Instant::now());
        }
    }

    fn font_picker(&mut self, ui: &mut egui::Ui, p: Palette) {
        let current = if self.font.is_empty() {
            String::from(t("跟随系统（Segoe UI + 微软雅黑）"))
        } else {
            self.font.clone()
        };
        let width = ui.available_width();
        egui::ComboBox::from_id_salt("ui-font")
            .selected_text(RichText::new(current).size(13.0))
            .width(width)
            .show_ui(ui, |ui| {
                ui.set_min_width(width.min(280.0));
                ScrollArea::vertical().max_height(300.0).show(ui, |ui| {
                    if ui
                        .selectable_label(self.font.is_empty(), t("跟随系统（Segoe UI + 微软雅黑）"))
                        .clicked()
                    {
                        self.font.clear();
                    }
                    ui.separator();
                    let filter = self.font_filter.trim().to_lowercase();
                    for fam in fontlist::family_names(fontlist::system()) {
                        if !filter.is_empty() && !fam.to_lowercase().contains(&filter) {
                            continue;
                        }
                        if ui
                            .selectable_label(self.font == fam, fam.as_str())
                            .clicked()
                        {
                            self.font = fam.clone();
                        }
                    }
                });
            });
        ui.label(
            RichText::new(t("列表来自系统已安装字体；所选字体缺汉字时回退到微软雅黑"))
                .size(12.0)
                .color(p.text_dim),
        );
    }

    /// 独立的设置页。
    ///
    /// 外观、维护这类「一年改两次」的东西不该占主界面的宽度——主界面那点空间
    /// 全给参数更有用。所以收进一个居中窗口：点标题栏齿轮打开，Esc / 关闭按钮退出。
    fn settings_page(&mut self, ctx: &egui::Context) {
        if !self.settings_open {
            self.reset_armed = false;
            return;
        }
        let p = self.palette();
        let mut close = false;

        // 高度跟着可用空间走：小窗口里别把「恢复初始设置」顶到框外
        // 高度跟着内容走：内容多高对话框多高，超出可用高度才滚动。
        // 正文高度是上一帧量出来的（这一帧要先知道高度才能排版），
        // 打开设置页时给个接近的初值，避免第一次弹出来明显跳一下。
        let avail = ctx.content_rect().height() - 96.0;
        let h = (self.settings_h + 46.0).clamp(420.0, avail.max(420.0)).min(760.0);
        let w = 520.0;
        let full = Rect::from_center_size(ctx.content_rect().center(), Vec2::new(w, h));

        // 不用 `egui::Window`：它是 auto-size 的（内容多高窗口多高），
        // 而 `anchor` 又按 `fixed_size` 算位置——两者对不上，窗口就贴着顶边下不来。
        // 这里拿一个固定矩形自己画：背景、标题条、滚动区都在已知尺寸里排。
        egui::Area::new(egui::Id::unique("settings-page"))
            .order(egui::Order::Foreground)
            .fixed_pos(full.min)
            .show(ctx, |ui| {
                // 一点投影：不然对话框和底下的面板贴在一起，分不清层次
                ui.painter().add(egui::epaint::Shadow {
                    offset: [0, 8],
                    blur: 24,
                    spread: 0,
                    color: Color32::from_black_alpha(36),
                }
                .as_shape(full, 12.0));
                ui.painter().rect_filled(full, 12.0, p.panel);
                ui.painter().rect_stroke(
                    full,
                    12.0,
                    Stroke::new(1.0, p.stroke),
                    egui::StrokeKind::Inside,
                );

                // ---- 标题条 ----
                let head = Rect::from_min_size(full.min, Vec2::new(w, 46.0));
                dialog_header(ui, head, t("设置"), p, &mut close);
                // 标题条底部一条细线，和内容分开
                ui.painter()
                    .hline(head.x_range(), head.bottom(), Stroke::new(1.0, p.stroke));

                // ---- 正文（定高，滚动区吃掉剩下的）----
                let body = Rect::from_min_max(Pos2::new(full.left(), head.bottom()), full.max);
                // 滚动条是画在滚动区最右缘的：给右/下留一点内缩，它才会待在弹窗里面，
                // 不会压在圆角边框上、看起来像溢出到窗口外
                let scroll_rect = Rect::from_min_max(
                    body.min,
                    Pos2::new(body.max.x - 12.0, body.max.y - 8.0),
                );
                let out = ui
                    .scope_builder(egui::UiBuilder::new().max_rect(scroll_rect), |ui| {
                        ScrollArea::vertical()
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                egui::Frame::new()
                                    .inner_margin(egui::Margin::symmetric(20, 14))
                                    .show(ui, |ui| {
                                        ui.set_width(ui.available_width());
                                        self.settings_body(ui, p, &mut close);
                                    });
                            })
                    })
                    .inner;
                // 正文的自然高度留到下一帧用（含上下 14 的内边距）
                self.settings_h = out.content_size.y;
            });

        if close || ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.settings_open = false;
            self.reset_armed = false;
        }
    }

    /// 设置页正文（分成几个区块，区块之间用分隔线）
    fn settings_body(&mut self, ui: &mut egui::Ui, p: Palette, close: &mut bool) {
        // ---------- 外观 ----------
        section_label(ui, t("外观"), p);
        ui.add_space(8.0);
        let theme_opts = [
            (ThemeMode::System, t("跟随系统")),
            (ThemeMode::Light, t("浅色")),
            (ThemeMode::Dark, t("深色")),
        ];
        if let Some(t) = segmented(ui, self.theme, &theme_opts, p) {
            self.theme = t;
        }

        ui.add_space(10.0);
        ui.label(RichText::new(t("强调色")).size(13.0).color(p.text_dim));
        ui.add_space(6.0);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            if preset(ui, t("跟随系统"), self.accent == Accent::System, p)
                .on_hover_text(t("用「设置 → 个性化 → 颜色」里选的那个色"))
                .clicked()
            {
                self.accent = Accent::System;
            }
            for c in theme::ACCENT_SWATCHES {
                let val = rgb_u32(c);
                if swatch(ui, c, self.accent == Accent::Rgb(val), p).clicked() {
                    self.accent = Accent::Rgb(val);
                }
            }
            // 自定义色：彩虹圆圈 + 自绘取色面板（egui 自带的那个是「u8 📋 R G B」
            // 开发者面板，图标还会因为缺字形显示成方块）
            let mut cur = self.accent_color().unwrap_or(if self.dark {
                theme::DEFAULT_ACCENT_DARK
            } else {
                theme::DEFAULT_ACCENT_LIGHT
            });
            if accent_picker(ui, &mut cur, &mut self.picker_open, &mut self.hex_buf, p) {
                self.accent = Accent::Rgb(rgb_u32(cur));
                self.dirty_at = Some(Instant::now());
            }
        });

        ui.add_space(10.0);
        ui.label(RichText::new(t("界面字体")).size(13.0).color(p.text_dim));
        ui.add_space(6.0);
        self.font_picker(ui, p);

        ui.add_space(10.0);
        ui.separator();
        ui.add_space(8.0);

        // ---------- 处理 ----------
        section_label(ui, t("处理"), p);
        ui.add_space(8.0);
        capsule_slider(ui, t("并发数"), &mut self.settings.concurrency, 1..=16, "", p)
            .on_hover_text(t("默认 4。图大时可以拉到 8–12；再高只会抢同一块磁盘 IO"));

        ui.add_space(10.0);
        ui.separator();
        ui.add_space(8.0);

        // ---------- 更多 ----------
        section_label(ui, t("更多"), p);
        ui.add_space(8.0);
        // 界面语言：三段胶囊，切换立刻重绘；写盘随其它设置一起防抖保存
        ui.label(RichText::new(t("界面语言")).size(13.0).color(p.text));
        ui.add_space(6.0);
        let lang_opts = [
            (LangChoice::System, LangChoice::System.label()),
            (LangChoice::Zh, LangChoice::Zh.label()),
            (LangChoice::En, LangChoice::En.label()),
        ];
        if let Some(v) = segmented(ui, self.lang, &lang_opts, p) {
            self.lang = v;
            i18n::set_lang(v.resolve(i18n::system_lang()));
            // 语言是单击切换，没有后续拖动/输入来触发防抖计时，直接落盘免得重启又变回去
            self.flush_settings();
            ui.ctx().request_repaint();
        }
        ui.add_space(6.0);
        ui.add_enabled_ui(false, |ui| {
            row_note(ui, t("资源管理器右键菜单"), t("即将支持「用 SpryPic 压缩」"), p);
        });

        ui.add_space(10.0);
        ui.separator();
        ui.add_space(8.0);

        // ---------- 维护 ----------
        section_label(ui, t("维护"), p);
        ui.add_space(8.0);
        let path = persist::config_path();
        ui.horizontal(|ui| {
            ui.label(RichText::new(t("配置文件")).size(13.0).color(p.text_dim))
                .on_hover_text(path.display().to_string());
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let open_btn_w = if i18n::lang() == i18n::Lang::En { 104.0 } else { 92.0 };
                if ghost_button(ui, t("打开目录"), open_btn_w, p).clicked() {
                    if let Some(dir) = path.parent() {
                        let _ = std::fs::create_dir_all(dir);
                        open_in_explorer(dir);
                    }
                }
            });
        });
        ui.label(
            RichText::new(t("当前参数与外观都记在这里"))
                .size(12.0)
                .color(p.text_dim),
        );

        ui.add_space(10.0);
        ui.horizontal(|ui| {
            // 英文按钮文字更长：按钮按语言放宽，注释也缩短，两者都不顶出弹窗
            let reset_w = if i18n::lang() == i18n::Lang::En { 168.0 } else { 118.0 };
            if primary_button(ui, t("恢复初始设置"), reset_w, p, true).clicked() {
                self.reset_dialog_open = true;
            }
            ui.label(
                RichText::new(t("参数与外观回到出厂，自定义预设保留"))
                    .size(12.0)
                    .color(p.text_dim),
            );
        });
    }

    /// 恢复初始设置：参数 + 外观，预设和输出目录里的文件不动
    fn reset_everything(&mut self) {
        self.settings = Settings::default();
        self.theme = ThemeMode::System;
        self.accent = Accent::System;
        self.font.clear();
        self.lang = LangChoice::System;
        i18n::set_lang(self.lang.resolve(i18n::system_lang()));
        self.sys_accent_at = None;
        self.dirty_at = Some(Instant::now());
        self.flush_settings();
        self.toast = String::from(t("已恢复初始设置"));
    }

    /// 命名新预设的小窗
    /// 「恢复初始设置」确认弹窗
    /// 关闭确认弹窗：处理中关闭窗口时弹出，避免误关丢进度
    fn close_dialog(&mut self, ctx: &egui::Context) {
        if !self.close_confirm {
            return;
        }
        let p = self.palette();
        let (w, h) = (430.0, 212.0);
        let screen = ctx.content_rect();

        // 压暗 + 挡住底下所有交互
        egui::Area::new(egui::Id::unique("close-block"))
            .order(egui::Order::Foreground)
            .fixed_pos(screen.min)
            .show(ctx, |ui| {
                let (rect, _) = ui.allocate_exact_size(screen.size(), Sense::click());
                ui.painter().rect_filled(rect, 0.0, Color32::from_black_alpha(110));
            });

        let mut keep = false;
        let mut quit = false;
        let win = Rect::from_center_size(screen.center(), Vec2::new(w, h));
        egui::Area::new(egui::Id::unique("close-dialog"))
            .order(egui::Order::Tooltip)
            .fixed_pos(win.min)
            .show(ctx, |ui| {
                ui.painter().add(
                    egui::epaint::Shadow {
                        offset: [0, 10],
                        blur: 30,
                        spread: 0,
                        color: Color32::from_black_alpha(60),
                    }
                    .as_shape(win, 12.0),
                );
                ui.painter().rect_filled(win, 12.0, p.panel);
                ui.painter().rect_stroke(
                    win,
                    12.0,
                    Stroke::new(1.0, p.stroke),
                    StrokeKind::Inside,
                );
                let head = Rect::from_min_size(win.min, Vec2::new(w, 44.0));
                dialog_header(ui, head, t("正在处理中"), p, &mut keep);
                let body = Rect::from_min_max(Pos2::new(win.left(), head.bottom()), win.max);
                ui.scope_builder(
                    egui::UiBuilder::new().max_rect(body.shrink2(Vec2::new(20.0, 16.0))),
                    |ui| {
                        ui.set_width(ui.available_width());
                        let total = self.checked_count();
                        let done = self.done_count();
                        ui.label(
                            RichText::new(tf(
                                "已完成 {} / {}，还有 {} 张没处理完。",
                                &[&done, &total, &total.saturating_sub(done)]
                            ))
                            .size(13.0)
                            .color(p.text_dim),
                        );
                        ui.label(
                            RichText::new(t(
                                "现在退出会中断这批任务；已完成的结果已经保存。要退出还是继续处理？",
                            ))
                            .size(13.0)
                            .color(p.text_dim),
                        );
                        ui.add_space(14.0);
                        ui.horizontal(|ui| {
                            if primary_button(ui, t("继续处理"), 104.0, p, true).clicked() {
                                keep = true;
                            }
                            if outline_button(ui, t("退出程序"), None, 104.0, p).clicked() {
                                quit = true;
                            }
                        });
                    },
                );
            });

        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            keep = true;
        }
        if quit {
            if let Some(pool) = self.pool.as_ref() {
                pool.cancel();
            }
            self.allow_close = true;
            self.close_confirm = false;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        } else if keep {
            self.close_confirm = false;
            // 原来在跑就恢复；本来就是用户自己暂停的，保持暂停
            if self.close_was_running {
                self.resume_run();
            }
        }
    }

    fn reset_dialog(&mut self, ctx: &egui::Context) {
        if !self.reset_dialog_open {
            return;
        }
        let p = self.palette();
        let mut close = false;
        let mut confirm = false;
        let (w, h) = (392.0, 196.0);
        let full = Rect::from_center_size(ctx.content_rect().center(), Vec2::new(w, h));
        egui::Area::new(egui::Id::unique("reset-dialog"))
            .order(egui::Order::Foreground)
            .fixed_pos(full.min)
            .show(ctx, |ui| {
                ui.painter().add(
                    egui::epaint::Shadow {
                        offset: [0, 8],
                        blur: 24,
                        spread: 0,
                        color: Color32::from_black_alpha(40),
                    }
                    .as_shape(full, 12.0),
                );
                ui.painter().rect_filled(full, 12.0, p.panel);
                ui.painter().rect_stroke(
                    full,
                    12.0,
                    Stroke::new(1.0, p.stroke),
                    StrokeKind::Inside,
                );
                let head = Rect::from_min_size(full.min, Vec2::new(w, 44.0));
                dialog_header(ui, head, t("恢复初始设置"), p, &mut close);
                let body = Rect::from_min_max(Pos2::new(full.left(), head.bottom()), full.max);
                ui.scope_builder(
                    egui::UiBuilder::new().max_rect(body.shrink2(Vec2::new(20.0, 16.0))),
                    |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(
                            RichText::new(t("参数与外观会回到出厂状态，自定义预设保留。确定要恢复吗？"))
                                .size(13.0)
                                .color(p.text_dim),
                        );
                        ui.add_space(14.0);
                        ui.horizontal(|ui| {
                            if primary_button(ui, t("恢复"), 92.0, p, true).clicked() {
                                confirm = true;
                            }
                            if ghost_button(ui, t("取消"), 72.0, p).clicked() {
                                close = true;
                            }
                        });
                    },
                );
            });
        if confirm {
            self.reset_everything();
            close = true;
        }
        if close {
            self.reset_dialog_open = false;
        }
    }

    fn preset_dialog(&mut self, ctx: &egui::Context) {
        let p = self.palette();
        let Some(mut buf) = self.save_dialog.take() else {
            return;
        };

        let custom_names: Vec<String> = self.store.custom.iter().map(|x| x.name.clone()).collect();
        let builtin_names: Vec<String> =
            persist::builtin_presets().into_iter().map(|x| x.name).collect();

        let mut save = false;
        let mut cancel = false;

        // 和设置页、关于窗同一套外壳：圆角 12 + 投影 + 主题色 50% 的标题条
        let (w, h) = (392.0, 236.0);
        let full = Rect::from_center_size(ctx.content_rect().center(), Vec2::new(w, h));
        egui::Area::new(egui::Id::unique("preset-dialog"))
            .order(egui::Order::Foreground)
            .fixed_pos(full.min)
            .show(ctx, |ui| {
                ui.painter().add(
                    egui::epaint::Shadow {
                        offset: [0, 8],
                        blur: 24,
                        spread: 0,
                        color: Color32::from_black_alpha(40),
                    }
                    .as_shape(full, 12.0),
                );
                ui.painter().rect_filled(full, 12.0, p.panel);
                ui.painter().rect_stroke(
                    full,
                    12.0,
                    Stroke::new(1.0, p.stroke),
                    StrokeKind::Inside,
                );

                let head = Rect::from_min_size(full.min, Vec2::new(w, 44.0));
                dialog_header(ui, head, t("保存为预设"), p, &mut cancel);

                let body = Rect::from_min_max(Pos2::new(full.left(), head.bottom()), full.max);
                ui.scope_builder(
                    egui::UiBuilder::new().max_rect(body.shrink2(Vec2::new(20.0, 16.0))),
                    |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(
                            RichText::new(t("把当前这套参数存下来，以后一键套用。"))
                                .size(13.0)
                                .color(p.text_dim),
                        );
                        ui.add_space(10.0);

                        let te = ui.add(
                            egui::TextEdit::singleline(&mut buf)
                                .hint_text(t("例如：公众号配图"))
                                .desired_width(f32::INFINITY),
                        );
                        if self.dialog_focus {
                            te.request_focus();
                            self.dialog_focus = false;
                        }
                        if te.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                            save = true;
                        }

                        let name = buf.trim().to_string();
                        let conflict_with_builtin = builtin_names.iter().any(|n| n == &name);
                        let overrides = custom_names.iter().any(|n| n == &name);
                        let valid = !name.is_empty() && !conflict_with_builtin;

                        ui.add_space(8.0);
                        let hint = if name.is_empty() {
                            (String::from(t("名字不能为空")), p.text_dim)
                        } else if conflict_with_builtin {
                            (String::from(t("和内嵌预设同名了，换一个")), p.bad)
                        } else if overrides {
                            (String::from(t("已有同名预设，保存会覆盖它")), p.warn)
                        } else {
                            (tf("将保存为「{}」", &[&name]), p.text_dim)
                        };
                        ui.label(RichText::new(hint.0).size(12.0).color(hint.1));

                        ui.add_space(14.0);
                        ui.horizontal(|ui| {
                            if primary_button(ui, t("保存"), 92.0, p, valid).clicked() && valid {
                                save = true;
                            }
                            if ghost_button(ui, t("取消"), 72.0, p).clicked() {
                                cancel = true;
                            }
                        });
                    },
                );
            });

        if save {
            let name = buf.trim().to_string();
            let blocked = name.is_empty()
                || persist::builtin_presets()
                    .into_iter()
                    .any(|x| x.name == name);
            if blocked {
                // 校验没过就把窗口留着，别把用户刚敲的字丢了
                self.save_dialog = Some(buf);
            } else {
                self.save_preset(name);
            }
        } else if !cancel {
            self.save_dialog = Some(buf);
        }
    }

    fn preview_panel(&mut self, ui: &mut egui::Ui) {
        let p = self.palette();
        egui::CentralPanel::no_frame()
            .frame(
                egui::Frame::new()
                    .fill(p.bg)
                    .inner_margin(egui::Margin::symmetric(16, 12)),
            )
            .show(ui, |ui| {
                // 空队列：中间大拖放区（点击选文件；整窗拖放仍然可用）
                if self.items.is_empty() {
                    let ctx = ui.ctx().clone();
                    let avail = ui.available_size();
                    let w = 440.0f32.min((avail.x - 32.0).max(220.0));
                    let h = 244.0f32.min((avail.y - 32.0).max(150.0));
                    let mut clicked = false;
                    ui.vertical_centered(|ui| {
                        ui.add_space(((avail.y - h) * 0.5 - 8.0).max(0.0));
                        clicked = drop_zone(ui, w, h, true, p).clicked();
                    });
                    if clicked {
                        if let Some(files) = rfd::FileDialog::new()
                            .add_filter(
                                t("图片"),
                                &["jpg", "jpeg", "png", "webp", "gif", "bmp", "tif", "tiff", "ico"],
                            )
                            .pick_files()
                        {
                            self.add_files(&ctx, files);
                        }
                    }
                    return;
                }

                let total = self.items.len();
                let sel = self.selected.min(total.saturating_sub(1));
                let (name, dims) = match self.items.get(sel) {
                    Some(item) => (item.name.clone(), item.dims),
                    None => (String::from(t("未选择图片")), None),
                };

                let mut nav: Option<usize> = None;
                let mut toggle_full = false;

                // 与 compare_view 一致的「适应窗口」比例，用来显示当前缩放百分比
                let chart_h = 34.0;
                let avail_w = ui.available_width();
                let avail_h = (ui.available_height() - chart_h - 12.0).max(120.0);
                let pct = match (self.preview_dims, self.zoom) {
                    (Some((w, h)), z) if w > 0 && h > 0 => {
                        let base = ((avail_w - 48.0) / w as f32).min((avail_h - 48.0) / h as f32);
                        (base * z * 100.0).round().max(1.0)
                    }
                    _ => 0.0,
                };

                // 顶部工具条：圆角底 + ‹ 文件 1/12 ›   ……   50% ⛶
                let (bar_rect, _) =
                    ui.allocate_exact_size(Vec2::new(avail_w, chart_h), Sense::hover());
                ui.painter().rect_filled(bar_rect, RADIUS, p.panel);
                ui.painter().rect_stroke(
                    bar_rect,
                    RADIUS,
                    Stroke::new(1.0, p.stroke),
                    egui::StrokeKind::Inside,
                );
                let bar_inner = bar_rect.shrink2(Vec2::new(12.0, 0.0));
                ui.scope_builder(
                    egui::UiBuilder::new()
                        .max_rect(bar_inner)
                        .layout(Layout::left_to_right(Align::Center)),
                    |ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        if icon_btn(ui, Icon::ChevronLeft, 26.0, false, p).clicked() {
                            nav = Some(if sel == 0 { total - 1 } else { sel - 1 });
                        }
                        ui.label(
                            RichText::new(name)
                                .font(theme::bold_font(14.0))
                                .color(p.text),
                        );
                        ui.add_space(2.0);
                        ui.label(
                            RichText::new(format!("{} / {}", sel + 1, total))
                                .size(12.0)
                                .color(p.text_dim),
                        );
                        if icon_btn(ui, Icon::ChevronRight, 26.0, false, p).clicked() {
                            nav = Some(if sel + 1 >= total { 0 } else { sel + 1 });
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if icon_btn(
                                ui,
                                if self.preview_full {
                                    Icon::Collapse
                                } else {
                                    Icon::Expand
                                },
                                26.0,
                                self.preview_full,
                                p,
                            )
                            .clicked()
                            {
                                toggle_full = true;
                            }
                            if pct > 0.0 {
                                ui.label(
                                    RichText::new(format!("{:.0}%", pct))
                                        .size(12.0)
                                        .color(p.text_dim),
                                );
                            }
                        });
                    },
                );
                ui.add_space(10.0);

                let tex = self.preview_tex.clone();
                let out = self.out_tex.clone();
                let dims = self.preview_dims;
                let (src_size, out_size) = self
                    .items
                    .get(sel)
                    .map(|i| (i.src_size, i.out_size))
                    .unwrap_or((0, None));
                let has_real_out = self
                    .items
                    .get(sel)
                    .and_then(|i| i.out_path.as_ref())
                    .is_some();
                let wm_on = self.settings.wm_on || self.settings.wm_only;
                let left_v = human_size(src_size);
                let right: Option<(String, String, bool)> = if has_real_out {
                    Some((
                        String::from(t("压缩后")),
                        out_size.map(human_size).unwrap_or_default(),
                        true,
                    ))
                } else if wm_on {
                    Some((String::from(t("水印预览")), String::new(), false))
                } else {
                    Some((String::from(t("未处理")), String::new(), false))
                };

                ui.allocate_ui_with_layout(
                    Vec2::new(avail_w, avail_h),
                    Layout::top_down(Align::Min),
                    |ui| {
                        let running_now = matches!(self.phase, Phase::Running | Phase::Paused);
                        let waiting_first = running_now && self.done_count() == 0;
                        let lt: Option<(&str, &str)> = Some((t("原始"), left_v.as_str()));
                        let rt: Option<(&str, &str)> = right
                            .as_ref()
                            .map(|(a, b, _)| (a.as_str(), b.as_str()));
                        let good = right.as_ref().map(|(_, _, g)| *g).unwrap_or(false);
                        compare_view(
                            ui,
                            tex.as_ref(),
                            out.as_ref(),
                            dims,
                            &mut self.split,
                            &mut self.zoom,
                            &mut self.pan,
                            self.settings.wm_only,
                            !running_now,
                            waiting_first,
                            lt,
                            rt,
                            good,
                            p,
                        );
                    },
                );

                if let Some(i) = nav {
                    self.selected = i;
                    self.auto_follow = false;
                }
                if toggle_full {
                    self.preview_full = !self.preview_full;
                }
            });
    }

}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();

        // 关窗前把没落盘的改动写掉（防抖期间直接关窗也不会丢）
        if ctx.input(|i| i.viewport().close_requested()) {
            self.flush_settings();
            self.save_session();
            // 正在处理（或已暂停但仍有一批没做完）：先拦下这次关闭，暂停后台并弹确认
            if matches!(self.phase, Phase::Running | Phase::Paused) && !self.allow_close {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                if !self.close_confirm {
                    self.close_was_running = self.phase == Phase::Running;
                    if let Some(pool) = self.pool.as_ref() {
                        pool.pause(true);
                    }
                    self.phase = Phase::Paused;
                    self.close_confirm = true;
                }
            }
        }

        // 拖放导入
        let dropped: Vec<PathBuf> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .map(|f| f.path().to_path_buf())
                .collect()
        });
        if !dropped.is_empty() {
            self.add_files(&ctx, dropped);
        }

        if !self.pending_args.is_empty() {
            let paths = std::mem::take(&mut self.pending_args);
            // 换一批图就等于换一代：旧任务回来时索引对不上，靠 epoch 丢掉
            self.items.clear();
            self.epoch += 1;
            self.thumbs.clear();
            let added = self.add_files(&ctx, paths);
            if let Some(why) = self.pending_notice.clone() {
                eprintln!("{}", tf("SpryPic：{}（已加入 {} 张）", &[&why, &added]));
                if !self.auto_start {
                    // --auto 时 start() 随后会把 toast 改成「正在压缩…」，
                    // 这条说明留到 start() 之后拼回去
                    self.pending_notice = None;
                    self.toast = tf("已加入 {} 张（{}）", &[&added, &why]);
                }
            }
        } else {
            self.pending_notice = None;
        }

        // 水印切到「图片」后，等胶囊滑过去再弹选择框
        if let Some(at) = self.wm_pick_at {
            if Instant::now() >= at {
                self.wm_pick_at = None;
                if let Some(f) = rfd::FileDialog::new()
                    .add_filter(t("图片"), &["png", "jpg", "jpeg", "webp", "bmp", "gif"])
                    .pick_file()
                {
                    self.settings.wm_image = f.display().to_string();
                    self.settings.wm_img_scale = 100;
                    self.wm_img_touched = false;
                    self.dirty_at = Some(Instant::now());
                }
                ctx.request_repaint();
            } else {
                ctx.request_repaint_after(at - Instant::now());
            }
        }

        // 保存位置切「指定文件夹」后，等胶囊滑过去再弹文件夹选择框
        if let Some(at) = self.out_pick_at {
            if Instant::now() >= at {
                self.out_pick_at = None;
                if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                    self.settings.out_dir = dir.display().to_string();
                    self.dirty_at = Some(Instant::now());
                }
                ctx.request_repaint();
            } else {
                ctx.request_repaint_after(at - Instant::now());
            }
        }

        if self.auto_start && self.phase == Phase::Idle && self.checked_count() > 0 {
            self.auto_start = false;
            self.start(&ctx);
            // 文件夹扫描撞上限的说明不能因为 --auto 被「正在压缩…」盖掉
            if let Some(why) = self.pending_notice.take() {
                self.toast = format!("{}（{}）", self.toast, why);
            }
        }

        // 空格：开始 / 暂停 / 继续（焦点不在输入框、没有弹层时）
        if ctx.input(|i| i.key_pressed(egui::Key::Space))
            && !ctx.egui_wants_keyboard_input()
            && !self.settings_open
            && !self.about_open
            && !self.picker_open
            && !self.reset_dialog_open
            && !self.queue_menu_open
            && !self.close_confirm
            && self.save_dialog.is_none()
        {
            match self.phase {
                Phase::Running => self.pause_run(),
                Phase::Paused => self.resume_run(),
                _ => {
                    if self.checked_count() > 0 {
                        self.start(&ctx);
                    }
                }
            }
        }

        self.poll_pool(&ctx);
        self.poll_thumbs(&ctx);
        self.poll_preview(&ctx);
        self.sync_preview(&ctx);
        self.autosave_tick();
        self.sync_theme(&ctx);

        // 窗口钩子第一次可能没装上（窗口还没建好），这里补一次
        if !self.win_hooked {
            #[cfg(target_os = "windows")]
            {
                self.win_hooked = win::attach("SpryPic");
            }
        }

        // 预览全屏：只留标题栏 + 预览；Esc 退出
        if self.preview_full
            && (self.items.is_empty() || ctx.input(|i| i.key_pressed(egui::Key::Escape)))
        {
            self.preview_full = false;
        }
        self.titlebar(ui);
        if !self.preview_full {
            self.status_bar(ui);
            self.queue_panel(ui);
            self.settings_panel(ui);
        }
        self.preview_panel(ui);
        self.queue_menu_popup(&ctx);
        self.preset_dialog(&ctx);
        self.reset_dialog(&ctx);
        self.settings_page(&ctx);
        self.about_window(&ctx);
        self.toast_overlay(&ctx);
        self.close_dialog(&ctx);

        if self.phase == Phase::Running {
            ctx.request_repaint_after(Duration::from_millis(80));
        }
        if let Some(t) = self.tab_fade_at {
            if t.elapsed() < Duration::from_millis(200) {
                ctx.request_repaint();
            }
        } else if self.dirty_at.is_some() {
            // 等防抖到点，别让界面睡过去导致这次改动永远不落盘
            ctx.request_repaint_after(Duration::from_millis(250));
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.flush_settings();
        self.save_session();
    }
}

// ---------------- 辅助函数 ----------------



/// 队列规模 → 序号位数（最少 2 位）
fn digits_for(n: usize) -> usize {
    let mut d = 2;
    let mut cap = 100;
    while n >= cap && d < 8 {
        d += 1;
        cap *= 10;
    }
    d
}

/// 文件名太长时中间省略，但保留扩展名
fn elide_name(name: &str, max: usize) -> String {
    if name.chars().count() <= max {
        return name.to_string();
    }
    let (stem, ext) = match name.rsplit_once('.') {
        Some((a, b)) => (a, format!(".{b}")),
        None => (name, String::new()),
    };
    let keep = max.saturating_sub(ext.chars().count() + 1);
    let head: String = stem.chars().take(keep.saturating_sub(1)).collect();
    let tail: String = stem
        .chars()
        .rev()
        .take(2)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    format!("{head}…{tail}{ext}")
}

/// 模板示例：用当前选中图（没有就用占位值）算出「实际会生成的文件名」
fn sample_name(s: &Settings, item: Option<&QueueItem>) -> String {
    let stem = item
        .map(|i| i.name.rsplit_once('.').map(|(a, _)| a.to_string()).unwrap_or_else(|| i.name.clone()))
        .unwrap_or_else(|| String::from("corpus-001"));
    let folder = item
        .and_then(|i| i.path.as_ref())
        .and_then(|p| p.parent())
        .and_then(|p| p.file_name())
        .map(|x| x.to_string_lossy().to_string())
        .unwrap_or_else(|| String::from("pics"));
    let (w, h) = item
        .and_then(|i| i.dims)
        .or(Some((1920, 1080)))
        .unwrap();
    let mut out = s.name_template.clone();
    out = out.replace("{name}", &stem);
    out = out.replace("{suffix}", &clean_suffix(&s.suffix));
    out = out.replace("{index}", "001");
    out = out.replace("{date}", "20241214");
    out = out.replace("{width}", &w.to_string());
    out = out.replace("{height}", &h.to_string());
    out = out.replace("{foldername}", &folder);
    let cleaned: String = out
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            c => c,
        })
        .collect();
    let cleaned = cleaned.trim().trim_matches('.').to_string();
    if cleaned.is_empty() {
        stem
    } else {
        format!("{cleaned}{}", ext_for_sample(s))
    }
}

/// 示例用的扩展名
fn ext_for_sample(s: &Settings) -> &'static str {
    match s.format {
        OutFormat::Jpeg => ".jpg",
        OutFormat::Png => ".png",
        OutFormat::Webp => ".webp",
        _ => ".jpg",
    }
}

fn pref_of(mode: ThemeMode) -> egui::ThemePreference {
    match mode {
        ThemeMode::System => egui::ThemePreference::System,
        ThemeMode::Light => egui::ThemePreference::Light,
        ThemeMode::Dark => egui::ThemePreference::Dark,
    }
}

fn rgb_of(v: u32) -> Color32 {
    Color32::from_rgb(((v >> 16) & 0xFF) as u8, ((v >> 8) & 0xFF) as u8, (v & 0xFF) as u8)
}

fn rgb_u32(c: Color32) -> u32 {
    ((c.r() as u32) << 16) | ((c.g() as u32) << 8) | (c.b() as u32)
}

fn system_accent() -> Option<Color32> {
    #[cfg(target_os = "windows")]
    {
        win::system_accent().map(|[r, g, b]| Color32::from_rgb(r, g, b))
    }
    #[cfg(not(target_os = "windows"))]
    {
        None
    }
}

/// 节省比例转文案：正数表示变小（-40%），负数表示反而变大（+5%）
fn ratio_text(ratio: f32) -> String {
    let pct = ratio * 100.0;
    if pct >= 0.0 {
        format!("-{:.0}%", pct)
    } else {
        format!("+{:.0}%", -pct)
    }
}

fn is_supported(path: &Path) -> bool {    matches!(
        path.extension()
            .map(|e| e.to_string_lossy().to_lowercase())
            .unwrap_or_default()
            .as_str(),
        "jpg" | "jpeg" | "jpe" | "jfif" | "png" | "webp" | "gif" | "bmp" | "tif" | "tiff" | "ico"
    )
}

/// 单次从文件夹里最多收多少张图、最多往下递归几层
const SCAN_MAX_FILES: usize = 500;
const SCAN_MAX_DEPTH: usize = 4;

/// 递归收集文件夹时撞上的上限（没撞到就两个都是 false）
#[derive(Default, Clone, Copy)]
struct ScanCut {
    /// 图片超过 `SCAN_MAX_FILES` 张，后面的没收
    count: bool,
    /// 有子目录超过 `SCAN_MAX_DEPTH` 层，没进去
    depth: bool,
}

impl ScanCut {
    fn merge(&mut self, other: Self) {
        self.count |= other.count;
        self.depth |= other.depth;
    }

    /// 没撞上限返回 None；撞了就说清楚是哪条上限、少了什么
    fn notice(self) -> Option<String> {
        let mut parts: Vec<String> = Vec::new();
        if self.count {
            parts.push(tf(
                "图片超过单次上限 {} 张，只取了前 {} 张",
                &[&SCAN_MAX_FILES, &SCAN_MAX_FILES],
            ));
        }
        if self.depth {
            parts.push(tf("子目录超过 {} 层的部分没有读取", &[&SCAN_MAX_DEPTH]));
        }
        if parts.is_empty() {
            None
        } else {
            Some(parts.join("；"))
        }
    }
}

/// 按扩展名判断 GIF（不区分大小写）
fn is_gif(path: &Path) -> bool {
    path.extension()
        .map(|e| e.eq_ignore_ascii_case("gif"))
        .unwrap_or(false)
}

fn collect_images(dir: &Path, out: &mut Vec<PathBuf>, depth: usize) -> ScanCut {
    let mut cut = ScanCut::default();
    if depth > SCAN_MAX_DEPTH {
        cut.depth = true;
        return cut;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return cut;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            let sub = collect_images(&path, out, depth + 1);
            cut.merge(sub);
            if cut.count {
                return cut;
            }
        } else if is_supported(&path) {
            // 已经满 500 张还遇到新的：说明确实被截断了，标记出来给提示
            if out.len() >= SCAN_MAX_FILES {
                cut.count = true;
                return cut;
            }
            out.push(path);
        }
    }
    cut
}

/// 设置页里的分组标题：左边标题，右边一条淡线把区块分开
/// 左右侧栏的统一宽度：按窗口内容区宽度的 24% 取，最小 300、最大 400。
/// 左右两边永远用同一个值，窗口怎么缩放都同宽。
fn side_width(ui: &egui::Ui) -> f32 {
    (ui.ctx().content_rect().width() * 0.24).clamp(300.0, 400.0)
}

fn section_label(ui: &mut egui::Ui, text: &str, p: Palette) {
    let w = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(Vec2::new(w, 26.0), Sense::hover());
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_owned(), theme::bold_font(13.0), p.text);
    let x0 = rect.left() + galley.size().x + 10.0;
    ui.painter().galley(
        Pos2::new(rect.left(), rect.center().y - galley.size().y / 2.0),
        galley,
        p.text,
    );
    if rect.right() - x0 > 12.0 {
        ui.painter()
            .hline(x0..=rect.right(), rect.center().y, Stroke::new(1.0, p.stroke));
    }
}

/// 设置页里的「标签 …… 说明」一行：标签左、灰字右
fn row_note(ui: &mut egui::Ui, label: &str, note: &str, p: Palette) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(label).size(13.0));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.label(RichText::new(note).size(13.0).color(p.text_dim));
        });
    });
}

/// 在资源管理器里打开一个目录
fn open_in_explorer(dir: &Path) {
    #[cfg(target_os = "windows")]
    {
        let _ = std::process::Command::new("explorer").arg(dir).spawn();
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = dir;
    }
}

/// 状态栏里的竖分隔线
fn vsep(ui: &mut egui::Ui, p: Palette) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(1.0, 28.0), Sense::hover());
    ui.painter()
        .vline(rect.center().x, rect.y_range(), Stroke::new(1.0, p.stroke));
}

/// 目录能不能写：拿探针文件真试一次（目录本身不能用写句柄打开）
fn probe_dir_writable(dir: &Path) -> bool {
    let probe = dir.join(format!(".sprypic-probe-{}", std::process::id()));
    match std::fs::write(&probe, b"") {
        Ok(()) => {
            let _ = std::fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

/// 清掉上次被打断留下的临时文件（`.pictmp`）。
///
/// `write_atomic` 先写临时文件再改名，进程被杀就会留下它。
/// 这里只在开压前清一遍——那时本程序没有正在跑的写任务，不会误删。
fn clean_temp_files(dir: &Path) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in rd.flatten() {
        let path = entry.path();
        if path
            .extension()
            .map(|e| e.eq_ignore_ascii_case("pictmp"))
            .unwrap_or(false)
        {
            let _ = std::fs::remove_file(&path);
        }
    }
}

/// 弹窗标题条：主题色 50% 透明度铺底，标题文字按底色亮度自动选黑或白。
///
/// 不透明的灰条在深浅两套主题里都像「贴上去的」，半透明主题色反而能和面板底色
/// 咬合；文字颜色交给亮度算，用户换了强调色也不会出现黑字压深底。
fn dialog_header(ui: &egui::Ui, rect: Rect, title: &str, p: Palette, close: &mut bool) {
    let bg = blend(p.panel, p.accent, 0.5);
    let luma = 0.2126 * bg.r() as f32 + 0.7152 * bg.g() as f32 + 0.0722 * bg.b() as f32;
    let light = luma > 150.0;
    let fg = if light {
        Color32::from_rgb(0x14, 0x16, 0x1B)
    } else {
        Color32::WHITE
    };

    ui.painter().rect_filled(
        rect,
        egui::CornerRadius {
            nw: 12,
            ne: 12,
            sw: 0,
            se: 0,
        },
        bg,
    );

    let g = ui
        .painter()
        .layout_no_wrap(title.to_owned(), theme::bold_font(15.0), fg);
    ui.painter().galley(
        theme::snap(
            ui.ctx(),
            Pos2::new(rect.left() + 18.0, rect.center().y - g.size().y / 2.0),
        ),
        g,
        fg,
    );

    // 关闭按钮：和标题同色，悬停浮一层「反色」淡底（浅底压黑、深底提亮）
    let btn = Rect::from_center_size(
        Pos2::new(rect.right() - 24.0, rect.center().y),
        Vec2::splat(28.0),
    );
    let resp = ui.interact(btn, ui.scope_id().with("dlg-close"), Sense::click());
    if resp.hovered() {
        ui.painter().rect_filled(
            btn,
            7.0,
            if light {
                Color32::from_black_alpha(0x16)
            } else {
                Color32::from_white_alpha(0x26)
            },
        );
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    let c = btn.center();
    let s = 4.5;
    let st = Stroke::new(1.4, fg);
    for (a, b) in [
        (Pos2::new(c.x - s, c.y - s), Pos2::new(c.x + s, c.y + s)),
        (Pos2::new(c.x + s, c.y - s), Pos2::new(c.x - s, c.y + s)),
    ] {
        ui.painter().line_segment([a, b], st);
    }
    if resp.clicked() {
        *close = true;
    }
}

/// 标题栏右侧的「本地处理 · 图片不上传」状态灯：一个绿点 + 一句话，整体做成胶囊。
///
/// 这类隐私承诺放在标题栏而不是设置页：用户第一眼要确认的是
/// 「图不会离开这台机器」，藏进设置里等于没说。
/// 文字用产品标语（本地批量压缩 · 不联网）——标语和承诺是同一句，不用写两遍。
fn privacy_lamp(ui: &egui::Ui, right: f32, cy: f32, p: Palette) -> Rect {
    let g = ui.painter().layout_no_wrap(
        String::from(t("本地批量压图与加水印 · 不联网")),
        theme::font(12.0),
        p.text_dim,
    );
    let w = g.size().x + 30.0;
    let rect = Rect::from_min_size(Pos2::new(right - w, cy - 11.0), Vec2::new(w, 22.0));
    ui.painter()
        .rect_filled(rect, 11.0, p.good.gamma_multiply(0.10));
    ui.painter().rect_stroke(
        rect,
        11.0,
        Stroke::new(1.0, p.good.gamma_multiply(0.22)),
        StrokeKind::Inside,
    );
    // 状态灯：实心点 + 一圈淡光晕，和「已连接」那种指示灯一个意思
    let dot = Pos2::new(rect.left() + 11.0, rect.center().y);
    ui.painter()
        .circle_filled(dot, 4.5, p.good.gamma_multiply(0.18));
    ui.painter().circle_filled(dot, 2.5, p.good);
    ui.painter().galley(
        theme::snap(
            ui.ctx(),
            Pos2::new(dot.x + 5.5, rect.center().y - g.size().y / 2.0),
        ),
        g,
        p.text_dim,
    );
    rect
}

#[cfg(test)]
mod scan_tests {
    use super::*;

    #[test]
    fn scan_cut_explains_each_limit() {
        assert!(ScanCut::default().notice().is_none());
        let n = ScanCut { count: true, depth: false }.notice().unwrap();
        assert!(n.contains("500") && n.contains("只取了前 500 张"), "{n}");
        let both = ScanCut { count: true, depth: true }.notice().unwrap();
        assert!(both.contains("4 层"), "{both}");
        let mut m = ScanCut::default();
        m.merge(ScanCut { count: false, depth: true });
        assert!(m.depth && !m.count);
    }

    #[test]
    fn collect_stops_at_500_and_reports_cut() {
        let dir = std::env::temp_dir().join("sprypic_scan_limit_test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for i in 0..SCAN_MAX_FILES + 1 {
            std::fs::write(dir.join(format!("{i:03}.jpg")), b"x").unwrap();
        }
        let mut out = Vec::new();
        let cut = collect_images(&dir, &mut out, 0);
        assert_eq!(out.len(), SCAN_MAX_FILES, "最多收 500 张");
        assert!(cut.count, "第 501 张要标出被截断");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn collect_flags_dirs_deeper_than_limit() {
        let dir = std::env::temp_dir().join("sprypic_scan_depth_test");
        let _ = std::fs::remove_dir_all(&dir);
        let deep = dir.join("a").join("b").join("c").join("d").join("e").join("f");
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::write(deep.join("deep.jpg"), b"x").unwrap();
        let mut out = Vec::new();
        let cut = collect_images(&dir, &mut out, 0);
        assert!(out.is_empty(), "超过 4 层的子目录不读");
        assert!(cut.depth, "深层子目录要标出来");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn gif_detection_is_case_insensitive() {
        assert!(is_gif(Path::new("a.GIF")));
        assert!(is_gif(Path::new("a.gif")));
        assert!(!is_gif(Path::new("a.png")));
        assert!(!is_gif(Path::new("gif")));
    }
}
