//! SpryPic · CPUI 版（0.2.0）
//!
//! 界面全部由 CPUI 0.4 的原生组件搭成（Button / Segmented / Select / Slider / NumberInput /
//! Switch / Checkbox / List / Badge / Alert / Toast / Empty / Card / Scroll / Dialog /
//! AlertDialog / DropdownMenu / ColorPicker / FileDialog / 图标库），只有中间预览区用
//! `custom_area` + `App::paint` 做双图层对比。
//!
//! 0.2.0 在 0.1.0 基础上补齐 egui 版的体验：设置持久化（参数 / 主题 / 强调色 / 语言 / 预设）、
//! 参数方案（预设）与恢复默认、折叠卡片式参数面板、水印（文字 / 图片 / 只加水印）、
//! 自定义标题栏与窗口按钮、队列排序与按格式筛选、预览全屏、状态栏统计与四态主按钮、
//! 设置对话框（外观 / 处理 / 语言 / 维护）、关于对话框与写入自检、处理中关闭确认。

// Windows 发布版不显示控制台窗口（官方分发指引）：调试版保留控制台方便看日志
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod avif;
mod bench;
mod encode;
mod exif;
mod fontlist;
mod i18n;
mod icc;
mod jpegopt;
mod model;
mod persist;
mod png;
mod preview;
mod quant;
mod thumbs;
mod watermark;

use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use cpui::{
    App, Appearance, Bitmap, Color, CursorIcon, Edges, FileDialog, FontSet, FontSpec, Frame,
    IconName, Key, Locale, Options, Place, Rect, Response, Style, Theme, ToastPosition, Ui, Waker,
    Window,
};

use crate::encode::{Job, Msg, Pool};
use crate::i18n::{t, tf, Lang, LangChoice};
use crate::model::{
    clean_suffix, human_size, target_dims, Accent, CompressMode, Conflict, ItemStatus, OutFormat,
    PxMode, QueueItem, ResizeMode, Settings, ThemeMode, OUT_SAME_DIR,
};
use crate::persist::{Preset, Profile};
use crate::preview::PreviewPane;
use crate::thumbs::{Kind, Worker};

const SIDE_W: f32 = 324.0;
const SETTINGS_W: f32 = 352.0;
/// 设置 / 关于 Sheet 面板宽度（英文界面文案更长，留足空间）
const SHEET_W: f32 = 520.0;
const AUTOSAVE_DEBOUNCE: Duration = Duration::from_millis(600);
const ROW_HEIGHT: f32 = 68.0;
const TITLEBAR_H: f32 = 44.0;
const STATUS_H: f32 = 64.0;
const CAPTION_W: f32 = 46.0;
const CAPTION_H: f32 = TITLEBAR_H;
/// 缩略图预取：可见区之外再多算这么多行，滚动时不会一路转圈（以前固定预取 24 行，
/// 大图解码慢时把队列堵住，可见行反而迟迟出不来）
const THUMB_PREFETCH: usize = 4;
/// 刚入队时先算前多少张（首屏 + 少数几行；其余由队列面板按可见范围补单）
const THUMB_INITIAL: usize = 12;
/// 强调色色板（与 egui 版一致的 6 个色）
const ACCENT_SWATCHES: [u32; 6] = [0x2F6BFF, 0x7A5AF8, 0x189A70, 0xE07A1F, 0xD33A40, 0x0E8FB5];

#[derive(PartialEq, Clone, Copy, Debug)]
enum Phase {
    Idle,
    Running,
    Paused,
    Done,
}

#[derive(Clone, Copy)]
enum ToastTone {
    Info,
    Success,
    Warning,
    Danger,
}

/// 尺寸调整的 5 种入口（内部映射到 ResizeMode / PxMode）。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum SizeMode {
    Percent,
    LongEdge,
    Width,
    Height,
    Exact,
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

/// 参数面板里的动作：面板里只读局部状态，动作攒起来在外面统一落地
#[derive(Default)]
struct PanelActions {
    picked_preset: Option<(String, Profile)>,
    open_save_dialog: bool,
    delete_preset: Option<String>,
    reset_defaults: bool,
    suffix_edited: bool,
    clear_out_probe: bool,
    choose_exe_dir: bool,
}

struct Cli {
    pending: Vec<PathBuf>,
    auto_start: bool,
    notice: Option<String>,
    overrides: bool,
}

struct SpryApp {
    items: Vec<QueueItem>,
    selected: usize,
    settings: Settings,
    phase: Phase,
    progress: f32,
    /// 状态栏实际画出来的进度：每帧朝 `progress` 追一点，进度条不会一格格跳
    shown_progress: f32,
    last_progress_at: Option<Instant>,
    pool: Option<Pool>,
    started_at: Option<Instant>,
    last_elapsed: Duration,
    /// 这批任务开跑时的参数指纹：参数改了以后旧的输出不再代表当前设置
    last_run_rev: Option<u64>,
    /// 当前运行使用的并发数（暂停期间可以改；恢复时据此重配线程池）
    run_concurrency: u32,

    thumbs: Option<Worker>,
    thumb_rx: Option<Receiver<thumbs::Msg>>,
    waker: Option<Waker>,
    epoch: u64,

    preview: PreviewPane,
    /// 上次交给预览区的 (选中项, 原图, 结果, 参数指纹)
    preview_key: Option<(usize, Option<PathBuf>, Option<PathBuf>, u64)>,

    toast_seq: u64,
    pending_toast: Option<(String, ToastTone, u64)>,
    startup_toast: Option<String>,

    pending_args: Vec<PathBuf>,
    auto_start: bool,
    pending_notice: Option<String>,
    auto_follow: bool,
    /// 用户用滚轮 / 拖动滚动条手动看过队列后，暂停「自动把选中行滚回视口」
    follow_scroll_paused: bool,
    /// 本批刚处理完：下一帧把最后完成的那一行滚进视口（随后停止自动跟随）
    finish_scroll: bool,

    out_probe: Option<(PathBuf, bool, Instant)>,
    text_focused: bool,
    /// 启动后多刷几帧：CPUI 的布局是「上一帧量、这一帧排」，首帧的填充高度要下一帧才收敛
    warmup: u8,
    icon: Option<Bitmap>,

    // ---- 持久化与外观 ----
    store: persist::Store,
    dirty_at: Option<Instant>,
    persist_ok: bool,
    theme_mode: ThemeMode,
    accent: Accent,
    lang_choice: LangChoice,
    applied_appearance: Option<Appearance>,
    applied_accent: Option<Option<u32>>,
    applied_locale: Option<Locale>,

    // ---- 参数面板折叠 / 自动后缀 ----
    compress_open: bool,
    resize_open: bool,
    wm_open: bool,
    out_open: bool,
    other_open: bool,
    suffix_auto: bool,
    wm_img_touched: bool,

    // ---- 对话框 ----
    save_dialog: Option<String>,
    settings_open: bool,
    about_open: bool,
    reset_dialog_open: bool,
    close_confirm: bool,
    close_was_running: bool,
    allow_close: bool,

    // ---- 队列排序 / 筛选 ----
    queue_sort: SortKey,
    queue_filter: Option<String>,
    /// 自绘「排序与筛选」图标缓存（颜色指纹, 位图）
    sort_filter_icon: Option<(u32, Bitmap)>,

    // ---- 延迟弹出的文件对话框（等胶囊动画走完、鼠标松开再弹，避免连点和提示音）----
    out_dir_ask_at: Option<Instant>,
    out_dir_dialog_open: bool,
    wm_kind_ask_at: Option<Instant>,
    wm_kind_dialog_open: bool,
    wm_kind_switching: bool,

    // ---- 预览全屏 ----
    preview_full: bool,

    // ---- 窗口几何（记忆上次位置 / 大小 / 最大化）----
    last_pos: Option<(f32, f32)>,
    last_size: Option<(f32, f32)>,
    last_max: bool,

    // ---- 设置页：界面字体 ----
    font: String,
    font_families: Option<Vec<String>>,
    font_filter: String,
    /// 水印字体选择器的搜索词（与界面字体的搜索词分开记）
    wm_font_filter: String,

    // ---- 基线采样（SPRYPIC_BENCH）----
    bench: Option<bench::Bench>,
}

impl SpryApp {
    fn new(icon: Option<Bitmap>, store: persist::Store, bench: Option<bench::Bench>) -> Self {
        i18n::set_lang(store.lang.resolve(i18n::system_lang()));
        let mut settings = store.settings.clone();
        // 记住的水印图片如果已经不在了，启动就清掉并提示（否则压完才发现没水印）
        let mut startup_toast: Option<String> = None;
        let wm_path = settings.wm_image.trim().to_string();
        if !wm_path.is_empty() && image::image_dimensions(Path::new(&wm_path)).is_err() {
            settings.wm_image.clear();
            startup_toast = Some(String::from(t(
                "上次使用的水印图片找不到了，已清空，请在水印页重新选择",
            )));
        }
        let mut cli = parse_cli(&mut settings);
        let mut bench = bench;
        if let Some(b) = bench.as_mut() {
            if let Some(dir) = &b.dir {
                cli.pending = bench::Bench::collect_all(dir);
            }
            cli.auto_start = b.auto_run;
        }
        let persist_ok = !(cli.auto_start || cli.overrides) && bench.is_none();
        let (last_pos, last_size, last_max) = (store.win_pos, store.win_size, store.win_max);
        let font = store.font.clone();
        let settings_suffix = settings.suffix.clone();
        Self {
            items: Vec::new(),
            selected: 0,
            settings,
            phase: Phase::Idle,
            progress: 0.0,
            shown_progress: 0.0,
            last_progress_at: None,
            pool: None,
            started_at: None,
            last_elapsed: Duration::ZERO,
            last_run_rev: None,
            run_concurrency: 4,
            thumbs: None,
            thumb_rx: None,
            waker: None,
            epoch: 0,
            preview: PreviewPane::new(),
            preview_key: None,
            toast_seq: 0,
            pending_toast: None,
            startup_toast,
            pending_args: cli.pending,
            auto_start: cli.auto_start,
            pending_notice: cli.notice,
            auto_follow: false,
            follow_scroll_paused: false,
            finish_scroll: false,
            out_probe: None,
            text_focused: false,
            warmup: 3,
            icon,
            theme_mode: store.theme,
            accent: store.accent,
            lang_choice: store.lang,
            applied_appearance: None,
            applied_accent: None,
            applied_locale: None,
            store,
            dirty_at: None,
            persist_ok,
            compress_open: true,
            resize_open: false,
            wm_open: true,
            out_open: false,
            other_open: false,
            // 上次保存的后缀不是自动档的几个值（_min / _wm / _sprypic）就当作手动改过
            suffix_auto: matches!(
                settings_suffix.as_str(),
                "" | "_min" | "_wm" | "_sprypic"
            ),
            wm_img_touched: false,
            save_dialog: None,
            settings_open: false,
            about_open: false,
            reset_dialog_open: false,
            close_confirm: false,
            close_was_running: false,
            allow_close: false,
            queue_sort: SortKey::Name,
            queue_filter: None,
            sort_filter_icon: None,
            out_dir_ask_at: None,
            out_dir_dialog_open: false,
            wm_kind_ask_at: None,
            wm_kind_dialog_open: false,
            wm_kind_switching: false,
            preview_full: false,
            last_pos,
            last_size,
            last_max,
            font,
            font_families: None,
            font_filter: String::new(),
            wm_font_filter: String::new(),
            bench,
        }
    }

    // ---------------------------------------------------------------- 提示

    fn notify(&mut self, msg: String, tone: ToastTone) {
        if msg.trim().is_empty() {
            return;
        }
        self.toast_seq += 1;
        self.pending_toast = Some((msg, tone, self.toast_seq));
    }

    // ---------------------------------------------------------------- 外观与持久化

    fn sync_appearance(&mut self, ui: &mut Ui<'_>) {
        let want_app = match self.theme_mode {
            ThemeMode::System => Appearance::System,
            ThemeMode::Light => Appearance::Light,
            ThemeMode::Dark => Appearance::Dark,
        };
        if self.applied_appearance != Some(want_app) {
            ui.set_appearance(want_app);
            self.applied_appearance = Some(want_app);
        }
        let want_accent = match self.accent {
            Accent::System => None,
            Accent::Rgb(v) => Some(v & 0xFFFFFF),
        };
        if self.applied_accent != Some(want_accent) {
            let (light, dark) = match want_accent {
                Some(v) => {
                    let c = Color::hex(v);
                    // CPUI 的 with_accent 只按对比度选前景字色、不按深浅主题调色：
                    // 深色下把过暗的强调色提亮、浅色下把过亮的压暗，再按感知亮度定前景
                    let lc = accent_for_light(c);
                    let dc = accent_for_dark(c);
                    let mut light = Theme::light().with_accent(lc);
                    light.accent_foreground = accent_fg(lc);
                    let mut dark = dark_theme().with_accent(dc);
                    // 深色主题：开关圆点 / 主按钮文字统一用黑色（与 CPUI 深色主题一致，
                    // 白点在深色底上的彩色胶囊里太突兀），强调色本身已保证足够亮
                    dark.accent_foreground = Color::hex(0x000000);
                    (light, dark)
                }
                None => {
                    let mut light = Theme::light();
                    light.accent_foreground = accent_fg(light.accent);
                    let mut dark = dark_theme();
                    // 深色主题：开关圆点 / 主按钮文字统一用黑色（CPUI 深色主题默认也是黑）
                    dark.accent_foreground = Color::hex(0x000000);
                    (light, dark)
                }
            };
            ui.set_themes(light, dark);
            self.applied_accent = Some(want_accent);
        }
        let want_loc = match self.lang_choice {
            LangChoice::System => Locale::system(),
            LangChoice::Zh => Locale::zh_cn(),
            LangChoice::ZhTw => Locale::zh_tw(),
            LangChoice::En => Locale::en(),
        };
        if self.applied_locale != Some(want_loc) {
            ui.set_locale(want_loc);
            self.applied_locale = Some(want_loc);
        }
    }

    fn settings_dirty(&self) -> bool {
        self.settings != self.store.settings
            || self.theme_mode != self.store.theme
            || self.accent != self.store.accent
            || self.lang_choice != self.store.lang
            || self.font != self.store.font
            || self.last_pos != self.store.win_pos
            || self.last_size != self.store.win_size
            || self.last_max != self.store.win_max
    }

    /// 改完等 600ms 再落盘
    fn autosave_tick(&mut self) {
        if !self.persist_ok {
            return;
        }
        if !self.settings_dirty() {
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
        self.store.theme = self.theme_mode;
        self.store.accent = self.accent;
        self.store.lang = self.lang_choice;
        self.store.font = self.font.clone();
        self.store.win_pos = self.last_pos;
        self.store.win_size = self.last_size;
        self.store.win_max = self.last_max;
        match persist::save(&self.store) {
            Ok(()) => self.dirty_at = None,
            Err(e) => {
                self.dirty_at = None;
                self.notify(tf("设置没能保存：{}", &[&e]), ToastTone::Danger);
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
            self.notify(tf("预设「{}」已更新", &[&name]), ToastTone::Success);
        } else {
            self.store.custom.push(Preset {
                name: name.clone(),
                profile,
            });
            self.notify(tf("已保存预设「{}」", &[&name]), ToastTone::Success);
        }
        self.flush_settings();
    }

    fn delete_preset(&mut self, name: &str) {
        self.store.custom.retain(|p| p.name != name);
        self.notify(tf("已删除预设「{}」", &[&name]), ToastTone::Info);
        self.flush_settings();
    }

    fn reset_everything(&mut self) {
        self.settings = Settings::default();
        self.theme_mode = ThemeMode::System;
        self.accent = Accent::System;
        self.lang_choice = LangChoice::System;
        self.font.clear();
        self.suffix_auto = true;
        i18n::set_lang(self.lang_choice.resolve(i18n::system_lang()));
        self.applied_appearance = None;
        self.applied_accent = None;
        self.applied_locale = None;
        self.out_probe = None;
        self.dirty_at = Some(Instant::now());
        self.flush_settings();
        self.notify(String::from(t("已恢复初始设置")), ToastTone::Info);
    }

    fn session_items(&self) -> Vec<persist::SessionItem> {
        self.items
            .iter()
            .filter_map(|i| {
                i.path.as_ref().map(|p| persist::SessionItem {
                    status: i.status,
                    src: p.clone(),
                    out: i.out_path.clone(),
                    out_size: i.out_size,
                })
            })
            .collect()
    }

    fn save_session(&self) {
        if !self.persist_ok {
            return;
        }
        let _ = persist::save_session(&self.session_items());
    }

    // ---------------------------------------------------------------- 统计

    fn checked_count(&self) -> usize {
        self.items.iter().filter(|i| i.checked).count()
    }

    fn done_count(&self) -> usize {
        self.items
            .iter()
            .filter(|i| i.checked && matches!(i.status, ItemStatus::Done | ItemStatus::Skipped))
            .count()
    }

    fn failed_count(&self) -> usize {
        self.items
            .iter()
            .filter(|i| i.checked && i.status == ItemStatus::Failed)
            .count()
    }

    fn total_src(&self) -> u64 {
        self.items
            .iter()
            .filter(|i| i.checked)
            .map(|i| i.src_size)
            .sum()
    }

    fn total_out(&self) -> u64 {
        self.items
            .iter()
            .filter(|i| i.checked && matches!(i.status, ItemStatus::Done | ItemStatus::Skipped))
            .filter_map(|i| i.out_size)
            .sum()
    }

    /// 水印开着但内容无效时给出原因（用于提示 / 拦截开始 / 置灰按钮）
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

    // ---------------------------------------------------------------- 后台消息

    fn poll_thumbs(&mut self) {
        let mut got = Vec::new();
        if let Some(rx) = &self.thumb_rx {
            while let Ok(m) = rx.try_recv() {
                got.push(m);
            }
        }
        for msg in got {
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
                item.thumb = Bitmap::from_rgba(w, h, px);
            } else if msg.kind == Kind::Thumb {
                // 解码失败：别一直转圈，也别每帧重复下单，界面显示占位图标
                item.thumb_req = false;
                item.thumb_failed = true;
            }
        }
    }

    fn poll_pool(&mut self) {
        let mut got_msg = false;
        let (processed, total) = {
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
                    Msg::Interrupted(i) => {
                        // 暂停 / 停止打断：任务已放回队首（停止则丢弃），这一项回到待处理
                        if let Some(it) = self.items.get_mut(i) {
                            if it.status == ItemStatus::Working {
                                it.status = ItemStatus::Pending;
                            }
                        }
                    }
                    Msg::Done(i, o) => {
                        if let Some(it) = self.items.get_mut(i) {
                            if o.skipped {
                                it.status = ItemStatus::Skipped;
                            } else if o.kept {
                                // 已是最优结果（沿用原文件，没重新编码）：橙色跳过图标，但结果文件仍算输出
                                it.status = ItemStatus::Skipped;
                                it.out_size = Some(o.out_size);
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
                            it.run_rev = self.last_run_rev;
                        }
                        if self.auto_follow {
                            self.selected = i;
                        }
                        pool.processed += 1;
                    }
                    Msg::Failed(i, e) => {
                        if let Some(it) = self.items.get_mut(i) {
                            it.status = ItemStatus::Failed;
                            it.note = Some(e);
                            it.run_rev = self.last_run_rev;
                        }
                        if self.auto_follow {
                            self.selected = i;
                        }
                        pool.processed += 1;
                    }
                }
            }
            (pool.processed, pool.total)
        };
        let _ = got_msg;

        self.progress = processed as f32 / total.max(1) as f32;

        if processed >= total {
            self.last_elapsed = self
                .started_at
                .map(|t0| t0.elapsed())
                .unwrap_or(Duration::ZERO);
            self.phase = Phase::Done;
            self.pool = None;
            self.progress = 1.0;
            // 处理结束：最后一帧仍把最后完成的那一行滚进视口，随后停止自动跟随
            self.finish_scroll = self.auto_follow && !self.follow_scroll_paused;
            self.auto_follow = false;
            self.follow_scroll_paused = false;

            let failed = self.failed_count();
            let done = self.done_count();
            let src = self.total_src();
            let out = self.total_out();
            let pct = 1.0 - out as f32 / src.max(1) as f32;
            let secs = format!("{:.1}", self.last_elapsed.as_secs_f32());
            let src_s = human_size(src);
            let out_s = human_size(out);
            let ratio_s = ratio_text(pct);
            if failed > 0 {
                let msg = tf("完成 {}，失败 {} · 用时 {}s", &[&done, &failed, &secs]);
                self.notify(msg, ToastTone::Warning);
            } else {
                let msg = tf(
                    "完成 {} 张 · {} → {}（{}）· 用时 {}s",
                    &[&done, &src_s, &out_s, &ratio_s, &secs],
                );
                self.notify(msg, ToastTone::Success);
            }
        }
    }

    // ---------------------------------------------------------------- 队列操作

    fn add_files(&mut self, paths: Vec<PathBuf>) -> usize {
        let before = self.items.len();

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

        if let Some(worker) = &self.thumbs {
            for (idx, path) in &queued {
                worker.push(self.epoch, *idx, path, Kind::Meta);
            }
            // 首屏的缩略图立刻下单（Worker 里缩略图优先于 Meta）；
            // 标记 thumb_req，避免队列面板首帧再重复推一遍同样的缩略图任务
            for (idx, path) in queued.iter().take(THUMB_INITIAL) {
                self.items[*idx].thumb_req = true;
                worker.push(self.epoch, *idx, path, Kind::Thumb);
            }
        }

        let added = self.items.len() - before;
        if added > 0 {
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
            if gif_added > 0 {
                msg.push_str(&tf("；其中 {} 张 GIF 动图只输出首帧", &[&gif_added]));
            }
            if let Some(why) = cut.notice() {
                msg.push_str("；");
                msg.push_str(&why);
            }
            self.notify(msg, ToastTone::Info);
            if self.items.len() == added {
                self.selected = 0;
                self.preview_key = None;
            }
        } else {
            self.notify(
                String::from(t("没有识别到支持的图片格式")),
                ToastTone::Warning,
            );
        }
        self.save_session();
        added
    }

    fn start(&mut self) {
        // 水印开着但没设内容：直接拦下，别跑出没水印的结果
        if let Some(msg) = self.wm_problem() {
            self.notify(msg, ToastTone::Warning);
            self.wm_open = true;
            return;
        }
        let settings = self.settings.clone();

        if let Some(bad) = self.blocked_out_dir(&settings) {
            let msg = tf(
                "输出目录不可写：{}（受控文件夹访问或权限拦截）。把「保存位置」改到程序所在目录这类可写位置，或在安全中心允许本程序",
                &[&bad.display()],
            );
            self.notify(msg, ToastTone::Danger);
            return;
        }

        for dir in self.out_dirs(&settings) {
            clean_temp_files(&dir);
        }

        // {index} 位数按本次勾选数量自适应：<100 → 2 位，≥100 → 3 位，≥1000 → 4 位…
        let checked_n = self.checked_count();
        self.settings.index_width = digits_for(checked_n);
        let settings = self.settings.clone();

        let mut jobs = Vec::new();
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
            self.notify(
                String::from(t("队列里没有可处理的图片")),
                ToastTone::Warning,
            );
            return;
        }

        self.phase = Phase::Running;
        self.progress = 0.0;
        self.started_at = Some(Instant::now());
        self.auto_follow = true;
        self.follow_scroll_paused = false;
        self.finish_scroll = false;
        self.last_run_rev = Some(settings_rev(&settings));
        self.run_concurrency = settings.concurrency;
        // 开始处理后预览先显示第一张（带加载遮罩）；之后跟着「刚完成的一张」走
        if let Some(first) = jobs.first() {
            self.selected = first.idx;
        }
        self.preview_key = None;

        let mut msg = if settings.wm_only {
            tf("正在加水印 {} 张…", &[&jobs.len()])
        } else {
            tf("正在压缩 {} 张…", &[&jobs.len()])
        };
        let gif_n = self
            .items
            .iter()
            .filter(|it| it.checked && it.path.as_deref().is_some_and(is_gif))
            .count();
        if gif_n > 0 {
            msg.push_str(&tf("；其中 {} 张 GIF 动图只输出首帧", &[&gif_n]));
        }
        self.notify(msg, ToastTone::Info);

        let waker = self.waker.clone().expect("waker installed on first frame");
        let workers = settings.concurrency as usize;
        self.pool = Some(Pool::spawn(jobs, workers, waker));
    }

    fn pause_run(&mut self) {
        // AVIF 编码内部不可中断：如果当前确实有 AVIF 在编，提示用户这张会先编完再停
        let avif_active = self.settings.format == OutFormat::Avif
            && !self.settings.wm_only
            && self
                .items
                .iter()
                .any(|it| it.status == ItemStatus::Working);
        if let Some(pool) = self.pool.as_ref() {
            pool.pause(true);
        }
        // 被打断的在途项先退回待处理（后台确认后也会发 Interrupted）
        for it in &mut self.items {
            if it.status == ItemStatus::Working {
                it.status = ItemStatus::Pending;
            }
        }
        // 暂停就回收：清掉预览解码缓存里的历史大图 + 归还已释放的工作集
        self.preview.trim_caches();
        encode::trim_working_set();
        if self.phase == Phase::Running {
            self.phase = Phase::Paused;
            let msg = if avif_active {
                String::from(t("已暂停：AVIF 编码较慢且不可中途打断，当前这张会先编完再停下；其余任务已停下等待"))
            } else {
                String::from(t("已暂停：点「继续」或按空格恢复"))
            };
            self.notify(msg, if avif_active { ToastTone::Warning } else { ToastTone::Info });
            self.save_session();
        }
    }

    fn resume_run(&mut self) {
        let rev = settings_rev(&self.settings);
        let conc = self.settings.concurrency;
        let changed = self.last_run_rev != Some(rev) || self.run_concurrency != conc;
        if let Some(pool) = self.pool.as_ref() {
            // 暂停期间改过参数 / 并发数：剩余任务按新参数重写，线程数跟着调
            if changed {
                pool.reconfigure(self.settings.clone(), conc as usize);
            }
            pool.pause(false);
        }
        if changed {
            self.last_run_rev = Some(rev);
            self.run_concurrency = conc;
        }
        if self.phase == Phase::Paused {
            self.phase = Phase::Running;
            let msg = if changed {
                String::from(t("已按新参数继续处理…"))
            } else {
                String::from(t("继续处理…"))
            };
            self.notify(msg, ToastTone::Info);
        }
    }

    fn stop(&mut self) {
        if let Some(pool) = self.pool.take() {
            pool.cancel();
        }
        for it in &mut self.items {
            if it.status == ItemStatus::Working {
                it.status = ItemStatus::Pending;
            }
        }
        self.preview.trim_caches();
        encode::trim_working_set();
        if matches!(self.phase, Phase::Running | Phase::Paused) {
            self.phase = Phase::Idle;
        }
        self.progress = self.done_count() as f32 / self.checked_count().max(1) as f32;
        self.shown_progress = self.progress;
        self.started_at = None;
        self.auto_follow = false;
        self.follow_scroll_paused = false;
        self.finish_scroll = false;
        self.notify(String::from(t("已停止")), ToastTone::Info);
        self.save_session();
    }

    fn clear_queue(&mut self) {
        if let Some(pool) = self.pool.take() {
            pool.cancel();
        }
        self.preview.trim_caches();
        encode::trim_working_set();
        for item in self.items.iter_mut() {
            item.reset();
        }
        self.items.clear();
        self.selected = 0;
        self.preview_key = None;
        self.last_run_rev = None;
        self.phase = Phase::Idle;
        self.progress = 0.0;
        self.shown_progress = 0.0;
        self.started_at = None;
        self.auto_follow = false;
        self.follow_scroll_paused = false;
        self.finish_scroll = false;
        self.queue_filter = None;
        self.epoch += 1;
        if let Some(worker) = &self.thumbs {
            worker.clear();
        }
        self.preview.set_paths(None, None);
        self.notify(String::from(t("队列已清空")), ToastTone::Info);
        self.save_session();
    }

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
            None => self.notify(
                String::from(t("还没有可打开的位置：先加入图片或设置输出目录")),
                ToastTone::Warning,
            ),
        }
    }

    // ---------------------------------------------------------------- 排序 / 筛选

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
                let stamp = |p: &Option<PathBuf>| -> std::time::SystemTime {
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
        if let Some(worker) = &self.thumbs {
            worker.clear();
        }
        for i in self.items.iter_mut() {
            if i.thumb.is_none() {
                i.thumb_req = false;
            }
        }
        self.preview_key = None;
        self.save_session();
    }

    // ---------------------------------------------------------------- 预览同步

    fn sync_preview(&mut self) {
        let wm_on = self.settings.wm_on || self.settings.wm_only;
        let wm_valid = wm_on && self.wm_problem().is_none();
        let rev = settings_rev(&self.settings);
        let item = self.items.get(self.selected);
        let before = item.and_then(|i| i.path.clone());
        let after = item.and_then(|i| {
            if i.out_path.is_some() && i.run_rev == Some(rev) {
                i.out_path.clone()
            } else {
                None
            }
        });
        let stem = before
            .as_deref()
            .and_then(|p| p.file_stem())
            .map(|x| x.to_string_lossy().to_string())
            .unwrap_or_default();
        let key = (self.selected, before.clone(), after.clone(), rev);
        if self.preview_key.as_ref() != Some(&key) {
            self.preview_key = Some(key);
            self.preview.set_paths(before, after);
        }
        self.preview.set_wm_preview(wm_valid);
        let wm = if wm_valid {
            Some(&self.settings)
        } else {
            None
        };
        self.preview.set_watermark(wm, &stem);
    }

    fn out_dir_now(&self) -> PathBuf {
        let d = self.settings.out_dir.trim();
        if !d.is_empty() && d != OUT_SAME_DIR {
            return PathBuf::from(d);
        }
        self.items
            .iter()
            .filter(|i| i.checked)
            .filter_map(|i| i.path.as_ref())
            .next()
            .and_then(|p| p.parent().map(|x| x.to_path_buf()))
            .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")))
    }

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

    fn blocked_out_dir(&self, s: &Settings) -> Option<PathBuf> {
        self.out_dirs(s)
            .into_iter()
            .find(|d| !probe_dir_writable(d))
    }

    // ---------------------------------------------------------------- 界面：标题栏

    fn titlebar(&mut self, ui: &mut Ui<'_>) {
        let th = ui.theme();
        let maximized = ui.window_maximized();
        let mut open_settings = false;
        let mut open_about = false;
        let mut do_min = false;
        let mut do_max = false;
        let mut do_close = false;

        ui.row()
            .w_fill()
            .h(TITLEBAR_H)
            .items_center()
            .bg(th.surface)
            .drag_window()
            .children(|ui| {
                ui.row().pl(16).gap(8).items_center().children(|ui| {
                    if let Some(icon) = &self.icon {
                        ui.image(icon).size(20, 20);
                    }
                    ui.text("SpryPic").font_semibold().text_size(15);
                    let suffix = i18n::brand_suffix();
                    if !suffix.is_empty() {
                        ui.text(suffix).font_semibold().text_size(15);
                    }
                });
                ui.spacer();
                ui.badge(t("本地批量压图与加水印 · 不联网"))
                    .success()
                    .icon(IconName::ShieldCheck);
                ui.row().h_fill().items_center().gap(6).pl(12).children(|ui| {
                    let settings_btn = ui
                        .button(t("设置"))
                        .icon(IconName::Settings)
                        .icon_only()
                        .ghost()
                        .tooltip(t("设置"))
                        .response();
                    hand(ui, &settings_btn);
                    if settings_btn.clicked() {
                        open_settings = true;
                    }
                    let about_btn = ui
                        .button(t("关于"))
                        .icon(IconName::Info)
                        .icon_only()
                        .ghost()
                        .tooltip(t("关于 SpryPic · 轻捷"))
                        .response();
                    hand(ui, &about_btn);
                    if about_btn.clicked() {
                        open_about = true;
                    }
                    // Windows 标准三键：46 宽、与标题栏等高，贴右；图标居中
                    ui.row().h_fill().items_center().gap(0).pl(6).children(|ui| {
                        if caption_button(ui, IconName::Minus, t("最小化"), false) {
                            do_min = true;
                        }
                        let max_icon = if maximized {
                            IconName::WindowRestore
                        } else {
                            IconName::WindowMaximize
                        };
                        let max_tip = if maximized { t("还原") } else { t("最大化") };
                        if caption_button(ui, max_icon, max_tip, false) {
                            do_max = true;
                        }
                        if caption_button(ui, IconName::Close, t("关闭"), true) {
                            do_close = true;
                        }
                    });
                });
            });

        if open_settings {
            if self.settings_open {
                if ui.is_dialog_open("settings") {
                    ui.close_dialog("settings");
                }
                self.settings_open = false;
            } else {
                if self.about_open {
                    if ui.is_dialog_open("about") {
                        ui.close_dialog("about");
                    }
                    self.about_open = false;
                }
                ui.open_dialog("settings");
                self.settings_open = true;
            }
        }
        if open_about {
            if self.about_open {
                if ui.is_dialog_open("about") {
                    ui.close_dialog("about");
                }
                self.about_open = false;
            } else {
                if self.settings_open {
                    if ui.is_dialog_open("settings") {
                        ui.close_dialog("settings");
                    }
                    self.settings_open = false;
                }
                ui.open_dialog("about");
                self.about_open = true;
            }
        }
        if do_min {
            ui.minimize_window();
        }
        if do_max {
            ui.set_window_maximized(!maximized);
        }
        if do_close {
            ui.request_close();
        }
    }

    /// 界面字体选择：跟随系统（CPUI 内置字体）或系统已装字体族（重启后生效）
    fn font_picker(&mut self, ui: &mut Ui<'_>) {
        family_picker(
            ui,
            &mut self.font,
            &mut self.font_filter,
            &mut self.font_families,
            t("跟随系统（内置字体）"),
        );
        hint(ui, t("更改字体后重启生效"));
    }

    // ---------------------------------------------------------------- 界面：队列栏

    fn queue_panel(&mut self, ui: &mut Ui<'_>) {
        let th = ui.theme();
        let dark = th.is_dark();
        let mut act_select_all = false;
        let mut act_invert = false;
        let mut act_clear = false;
        let mut clicked: Option<usize> = None;
        let mut need_thumbs: Vec<(usize, PathBuf)> = Vec::new();
        let mut new_sort: Option<SortKey> = None;
        let mut new_filter: Option<Option<String>> = None;
        let n = self.items.len();
        let checked = self.checked_count();
        let formats = self.queue_formats();
        let cur_sort = self.queue_sort;
        let cur_filter = self.queue_filter.clone();
        let selected = self.selected;
        let finish_scroll = self.finish_scroll;
        let follow = self.auto_follow || finish_scroll;
        let paused_follow = self.follow_scroll_paused;
        let mut manual_scroll = false;

        // 自绘「排序与筛选」图标：向下箭头 + 三条横线（egui 版样式），颜色跟随主题
        let fg_key = rgb_u32(th.foreground);
        let sort_bmp = match &self.sort_filter_icon {
            Some((k, b)) if *k == fg_key => Some(b.clone()),
            _ => {
                let b = sort_filter_bitmap(th.foreground);
                if let Some(bitmap) = &b {
                    self.sort_filter_icon = Some((fg_key, bitmap.clone()));
                }
                b
            }
        };

        let zebra_bg = th.foreground.alpha(if dark { 0.035 } else { 0.028 });
        let transparent = Color::hex(0x000000).alpha(0.0);

        ui.column()
            .w(SIDE_W)
            .h_fill()
            .bg(th.surface)
            .gap(0)
            .children(|ui| {
                // 顶部操作区（左右留 12px；下面的队列行通栏铺底色）
                // 两行按钮之间、以及这一块与队列列表之间留出更明显的呼吸空间
                ui.column().w_fill().px(12).pt(14).pb(12).gap(14).children(|ui| {
                    ui.row().w_fill().gap(8).children(|ui| {
                        let add_files_btn = ui
                            .button(t("添加图片"))
                            .icon(IconName::Plus)
                            .primary()
                            .w_fill()
                            .response();
                        hand(ui, &add_files_btn);
                        if add_files_btn.clicked() {
                            ui.show_file_dialog(
                                "add_files",
                                FileDialog::open_files().filter(
                                    t("图片"),
                                    &[
                                        "jpg", "jpeg", "jpe", "jfif", "png", "webp", "gif", "bmp",
                                        "tif", "tiff", "ico",
                                    ],
                                ),
                            );
                        }
                        let add_folder_btn = ui
                            .button(t("添加文件夹"))
                            .icon(IconName::FolderPlus)
                            .outline()
                            .w_fill()
                            .response();
                        hand(ui, &add_folder_btn);
                        if add_folder_btn.clicked() {
                            ui.show_file_dialog("add_folder", FileDialog::open_folder());
                        }
                    });

                    ui.row().w_fill().items_center().gap(4).children(|ui| {
                        ui.text(t("队列")).font_semibold();
                        let cnt = tf("已选 {} / {}", &[&checked, &n]);
                        if checked > 0 {
                            ui.badge(cnt).primary();
                        } else {
                            ui.badge(cnt);
                        }
                        ui.spacer();
                        let menu_btn = ui
                            .button(t("排序与筛选"))
                            .icon_only()
                            .small()
                            .ghost()
                            .disabled(n == 0)
                            .tooltip(t("排序与筛选"));
                        let menu_btn = match &sort_bmp {
                            Some(b) => menu_btn.icon(b),
                            None => menu_btn.icon(IconName::Sort),
                        };
                        let menu_resp = menu_btn.response();
                        hand(ui, &menu_resp);
                        ui.dropdown_menu(&menu_resp).children(|ui| {
                            ui.menu_label(t("排序"));
                            for key in SortKey::ALL {
                                let mi = ui.menu_item(key.label()).checked(cur_sort == key).response();
                                hand(ui, &mi);
                                if mi.clicked() {
                                    new_sort = Some(key);
                                }
                            }
                            ui.menu_separator();
                            ui.menu_label(t("按格式筛选（自动勾选并取消其它）"));
                            let all_mi = ui.menu_item(t("全部")).checked(cur_filter.is_none()).response();
                            hand(ui, &all_mi);
                            if all_mi.clicked() {
                                new_filter = Some(None);
                            }
                            for f in &formats {
                                let active = cur_filter.as_deref() == Some(f.as_str());
                                let mi = ui.menu_item(f).checked(active).response();
                                hand(ui, &mi);
                                if mi.clicked() {
                                    new_filter = Some(Some(f.clone()));
                                }
                            }
                        });
                        let all_btn = ui
                            .button(t("全选"))
                            .small()
                            .ghost()
                            .disabled(n == 0)
                            .response();
                        hand(ui, &all_btn);
                        if all_btn.clicked() {
                            act_select_all = true;
                        }
                        let inv_btn = ui
                            .button(t("反选"))
                            .small()
                            .ghost()
                            .disabled(n == 0)
                            .response();
                        hand(ui, &inv_btn);
                        if inv_btn.clicked() {
                            act_invert = true;
                        }
                        let clr_btn = ui
                            .button(t("清空"))
                            .small()
                            .ghost()
                            .disabled(n == 0)
                            .response();
                        hand(ui, &clr_btn);
                        if clr_btn.clicked() {
                            act_clear = true;
                        }
                    });
                });

                if n == 0 {
                    ui.column().w_fill().fill().px(12).children(|ui| {
                        ui.empty(t("还没有图片"))
                            .icon(IconName::Image)
                            .description(t("把图片或整个文件夹拖进窗口"));
                    });
                } else {
                    let items = &mut self.items;
                    let list_resp = ui
                        .list(n)
                        .row_height(ROW_HEIGHT)
                        .fill()
                        .scroll_smooth()
                        .show(|ui, i| {
                        let it = &mut items[i];
                        if it.thumb.is_none() && !it.thumb_req && !it.thumb_failed {
                            if let Some(p) = &it.path {
                                it.thumb_req = true;
                                need_thumbs.push((i, p.clone()));
                            }
                        }
                        let is_sel = selected == i;
                        let base_bg = if is_sel {
                            th.accent.alpha(if dark { 0.22 } else { 0.14 })
                        } else if i % 2 == 1 {
                            zebra_bg
                        } else {
                            transparent
                        };
                        let hover_bg = if is_sel {
                            th.accent.alpha(if dark { 0.28 } else { 0.19 })
                        } else {
                            th.foreground.alpha(if dark { 0.07 } else { 0.055 })
                        };
                        let name = it.name.clone();
                        let dir = it
                            .path
                            .as_ref()
                            .and_then(|p| p.parent())
                            .map(|d| d.display().to_string())
                            .unwrap_or_default();
                        let status = it.status;
                        let src_size = it.src_size;
                        let out_size = it.out_size;
                        let dims = it.dims;
                        let out_dims = it.out_dims;
                        let note = it.note.clone().unwrap_or_default();

                        // 第三行：体积与尺寸（处理完成后是 原体积 → 输出体积 · 尺寸）
                        let (meta, _meta_color) = match (status, out_size) {
                            (ItemStatus::Done, Some(o)) => {
                                let d = out_dims.or(dims);
                                let ds = match d {
                                    Some((w, h)) => format!(" · {w}×{h}"),
                                    None => String::new(),
                                };
                                if o == src_size {
                                    (
                                        format!("{}{}", human_size(src_size), ds),
                                        th.muted_foreground,
                                    )
                                } else {
                                    (
                                        format!(
                                            "{} → {}{}",
                                            human_size(src_size),
                                            human_size(o),
                                            ds
                                        ),
                                        th.muted_foreground,
                                    )
                                }
                            }
                            (ItemStatus::Skipped, _) => {
                                let tail = if note.is_empty() {
                                    match dims {
                                        Some((w, h)) => format!(" · {w}×{h}"),
                                        None => String::new(),
                                    }
                                } else {
                                    format!(" · {note}")
                                };
                                (format!("{}{}", human_size(src_size), tail), th.muted_foreground)
                            }
                            (ItemStatus::Failed, _) => {
                                let tail = if note.is_empty() {
                                    String::new()
                                } else {
                                    format!(" · {note}")
                                };
                                (
                                    format!("{}{}", human_size(src_size), tail),
                                    th.danger,
                                )
                            }
                            (ItemStatus::Working, _) => {
                                (String::from(t("处理中…")), th.accent)
                            }
                            _ => {
                                let ds = match dims {
                                    Some((w, h)) => format!(" · {w}×{h}"),
                                    None => String::new(),
                                };
                                (
                                    format!("{}{}", human_size(src_size), ds),
                                    th.muted_foreground,
                                )
                            }
                        };

                        let ((), resp) = ui
                            .container(Style::column().w_fill().h_fill().gap(0).bg(base_bg))
                            .hover(move |s| s.bg(hover_bg))
                            .children_with_response(|ui| {
                                ui.row()
                                    .w_fill()
                                    .h_fill()
                                    .items_center()
                                    .gap(0)
                                    .children(|ui| {
                                        // 选中行左侧 4px 强调色竖条（始终占位，未选中行内容不偏移）
                                        let bar = if is_sel { th.accent } else { transparent };
                                        ui.container(Style::row().w(4).h_fill().bg(bar))
                                            .children(|_| {});
                                        ui.row()
                                            .fill()
                                            .h_fill()
                                            .pl(10)
                                            .pr(10)
                                            .gap(8)
                                            .items_center()
                                            .children(|ui| {
                                                ui.checkbox(&mut it.checked, "");
                                                if let Some(bmp) = &it.thumb {
                                                    ui.container(
                                                        Style::row()
                                                            .size(44, 44)
                                                            .rounded(th.radius_sm)
                                                            .overflow_hidden(),
                                                    )
                                                    .children(|ui| {
                                                        ui.image(bmp).size(44, 44);
                                                    });
                                                } else {
                                                    ui.row()
                                                        .size(44, 44)
                                                        .center()
                                                        .bg_muted()
                                                        .rounded(th.radius_sm)
                                                        .children(|ui| {
                                                            if it.thumb_req {
                                                                ui.spinner().size(16);
                                                            } else {
                                                                ui.icon(IconName::Image)
                                                                    .size(18)
                                                                    .text_color(th.muted_foreground);
                                                            }
                                                        });
                                                }
                                                // 两行文字：标题（黑）/ 路径（灰），与 44px 缩略图上下对齐；
                                                // 体积 / 尺寸 / 结果说明放在状态图标 tooltip 里。
                                                // 每行包一层 `children_with_response` 容器：纯文本的 Response
                                                // 既没有悬停（CPUI 只给注册控件算 hovered）也没有布局矩形，
                                                // tooltip 必须挂在能悬停的控件上；两行各自成为控件后，指针在
                                                // 两行间移动会改变 hot 触发重绘，tooltip 能即时切换内容。
                                                // 外层行容器的 hovered 会把后代控件也算进去（within），
                                                // 行悬停底色与手型光标不受影响；点击需要把内层点击并回行点击。
                                                ui.column()
                                                    .fill()
                                                    .h(44)
                                                    .justify_between()
                                                    .children(|ui| {
                                                        let ((), name_r) = ui
                                                            .container(
                                                                Style::row()
                                                                    .w_fill()
                                                                    .items_center(),
                                                            )
                                                            .children_with_response(|ui| {
                                                                ui.text(&name)
                                                                    .font_medium()
                                                                    .truncate();
                                                            });
                                                        ui.tooltip(&name_r, &name);
                                                        if name_r.clicked() {
                                                            clicked = Some(i);
                                                        }
                                                        if !dir.is_empty() {
                                                            let ((), dir_r) = ui
                                                                .container(
                                                                    Style::row()
                                                                        .w_fill()
                                                                        .items_center(),
                                                                )
                                                                .children_with_response(|ui| {
                                                                    ui.text(&dir)
                                                                        .text_sm()
                                                                        .muted()
                                                                        .truncate();
                                                                });
                                                            ui.tooltip(&dir_r, &dir);
                                                            if dir_r.clicked() {
                                                                clicked = Some(i);
                                                            }
                                                        } else {
                                                            ui.text(" ").text_sm();
                                                        }
                                                    });
                                                // 右侧状态：完成 / 失败 / 跳过是纯图标；
                                                // 处理中是主色旋转圆环（Loader 形状）；待处理空心圆压淡
                                                let ((), status_resp) = ui
                                                    .container(Style::row().w(36).justify_center())
                                                    .children_with_response(|ui| match status {
                                                        ItemStatus::Done => {
                                                            ui.icon(IconName::Success)
                                                                .size(20)
                                                                .text_color(th.success);
                                                        }
                                                        ItemStatus::Failed => {
                                                            ui.icon(IconName::Alert)
                                                                .size(20)
                                                                .text_color(th.danger);
                                                        }
                                                        ItemStatus::Skipped => {
                                                            ui.icon(IconName::Alert)
                                                                .size(20)
                                                                .text_color(th.warning);
                                                        }
                                                        ItemStatus::Working => {
                                                            loader_spin(ui, th);
                                                        }
                                                        ItemStatus::Pending => {
                                                            ui.icon(IconName::Circle)
                                                                .size(18)
                                                                .text_color(
                                                                    th.muted_foreground.alpha(0.42),
                                                                );
                                                        }
                                                    });
                                                if !meta.is_empty() {
                                                    ui.tooltip(&status_resp, &meta);
                                                }
                                            });
                                    });
                            });
                        if resp.hovered() {
                            ui.set_cursor(CursorIcon::Pointer);
                        }
                        // 文字的 Response 没有布局矩形也永远不是 hovered（CPUI 只给注册控件算悬停），
                        // tooltip 必须挂在整行响应上；两行文字上下居中对齐，按指针在行的上半/下半
                        // 决定显示文件名还是路径
                        if resp.clicked() {
                            clicked = Some(i);
                        }
                    });
                    // 用户手动滚动（滚轮或拖右侧滚动条）时暂停自动跟随滚动，不把视图抢回去
                    let list_rect = list_resp.rect();
                    if let Some((px, py)) = ui.input().pointer {
                        if list_rect.w > 0.0
                            && list_rect.h > 0.0
                            && px >= list_rect.x
                            && px <= list_rect.right()
                            && py >= list_rect.y
                            && py <= list_rect.bottom()
                        {
                            let wheel = ui.input().scroll.abs() > 0.01;
                            let bar_drag =
                                ui.input().pressed && px >= list_rect.right() - 18.0;
                            if wheel || bar_drag {
                                manual_scroll = true;
                            }
                        }
                    }
                    // 处理中自动跟随：选中项平滑滚动到可见区域（已手动滚过则让位给用户）
                    if follow && !paused_follow && !manual_scroll && selected < n {
                        ui.scroll_to_row(&list_resp, selected);
                    }
                    // 预取：只算可见行 + 下方几行（大图解码慢，排太多反而堵住当前屏）
                    let (top, _) = ui.top_row(&list_resp);
                    let visible = ((list_resp.rect().h / ROW_HEIGHT).ceil() as usize).clamp(1, 40);
                    let end = (top + visible + THUMB_PREFETCH).min(n);
                    for i in top..end {
                        let it = &mut items[i];
                        if it.thumb.is_none() && !it.thumb_req && !it.thumb_failed {
                            if let Some(p) = &it.path {
                                it.thumb_req = true;
                                need_thumbs.push((i, p.clone()));
                            }
                        }
                    }
                }
            });

        if let Some(k) = new_sort {
            self.sort_queue(k);
        }
        if let Some(f) = new_filter {
            self.apply_format_filter(f);
        }
        if finish_scroll {
            self.finish_scroll = false;
        }
        if manual_scroll {
            self.follow_scroll_paused = true;
        }
        if let Some(i) = clicked {
            if i < self.items.len() {
                self.selected = i;
                self.auto_follow = false;
                self.follow_scroll_paused = false;
            }
        }
        if act_select_all {
            for it in &mut self.items {
                it.checked = true;
            }
        }
        if act_invert {
            for it in &mut self.items {
                it.checked = !it.checked;
            }
        }
        if act_clear {
            self.clear_queue();
        }
        if let Some(worker) = &self.thumbs {
            for (idx, path) in need_thumbs {
                worker.push(self.epoch, idx, &path, Kind::Thumb);
            }
        }
    }

    // ---------------------------------------------------------------- 界面：中间预览

    fn center_panel(&mut self, ui: &mut Ui<'_>) {
        let th = ui.theme();
        let n = self.items.len();
        let sel = self.selected.min(n.saturating_sub(1));
        let mut goto: Option<usize> = None;
        let mut toggle_full = false;
        let mut toggle_actual = false;
        // 很窄的窗口里把顶栏的尺寸 / 缩放 / 细节提示收起，给预览区省出最小宽度，
        // 右侧参数栏就不会被挤到窗口外（输入框和加减号始终完整可见）
        let compact_bar = ui.window_size().0 < 1000.0;

        ui.column()
            .fill()
            .h_fill()
            .bg(th.muted)
            .p(12)
            .gap(10)
            .children(|ui| {
                if n == 0 {
                    // 空队列：中间大拖放区（点击选文件；整窗拖放仍然可用），悬停高亮
                    ui.column().fill().h_fill().center().children(|ui| {
                        let hover_bg = th.surface.mix(th.accent, 0.07);
                        let style = Style::column()
                            .w(440)
                            .p(24)
                            .gap(8)
                            .items_center()
                            .bg(th.surface)
                            .border(1, th.border)
                            .rounded(th.radius_lg)
                            .shadow(16, 4, th.shadow);
                        let ((), resp) = ui
                            .container(style)
                            .hover(move |s| s.bg(hover_bg).border(1, th.accent))
                            .children_with_response(|ui| {
                            ui.row()
                                .size(56, 56)
                                .center()
                                .rounded_full()
                                .bg(th.accent.alpha(0.14))
                                .children(|ui| {
                                    ui.icon(IconName::Download)
                                        .size(26)
                                        .text_color(th.accent);
                                });
                            ui.text(t("拖入图片或文件夹"))
                                .font_semibold()
                                .text_size(16);
                            ui.text(t("或点击选择文件")).text_sm().muted();
                            ui.text(t("支持 JPG / PNG / WebP / GIF / BMP / TIFF"))
                                .text_sm()
                                .muted();
                        });
                        if resp.hovered() {
                            ui.set_cursor(CursorIcon::Pointer);
                        }
                        if resp.clicked() {
                            ui.show_file_dialog(
                                "add_files",
                                FileDialog::open_files().filter(
                                    t("图片"),
                                    &[
                                        "jpg", "jpeg", "jpe", "jfif", "png", "webp", "gif", "bmp",
                                        "tif", "tiff", "ico",
                                    ],
                                ),
                            );
                        }
                    });
                    return;
                }

                let (name, dims) = match self.items.get(sel) {
                    Some(it) => (it.name.clone(), it.dims),
                    None => (String::from(t("未选择图片")), None),
                };
                let zoom = self.preview.zoom_percent();
                let full_tip = if self.preview_full {
                    t("退出全屏预览")
                } else {
                    t("全屏预览")
                };

                ui.row()
                    .w_fill()
                    .h(TITLEBAR_H)
                    .items_center()
                    .gap(6)
                    .px(12)
                    .bg(th.surface)
                    .border(1, th.border)
                    .rounded(th.radius_lg)
                    .children(|ui| {
                        // 左：标题（加载中在旁边转圈）
                        ui.row().fill().items_center().gap(6).children(|ui| {
                            ui.text(&name).font_semibold().truncate();
                            if self.preview.is_loading() {
                                ui.spinner().size(14);
                            }
                        });
                        // 中：< 1 / 36 > 导航；队列只有一张时不显示
                        if n > 1 {
                            ui.row().items_center().gap(4).children(|ui| {
                                let prev_btn = ui
                                    .button(t("上一张"))
                                    .icon(IconName::ChevronLeft)
                                    .icon_only()
                                    .ghost()
                                    .small()
                                    .tooltip(t("上一张"))
                                    .response();
                                hand(ui, &prev_btn);
                                if prev_btn.clicked() {
                                    goto = Some(if sel == 0 { n - 1 } else { sel - 1 });
                                }
                                ui.text(format_args!("{} / {}", sel + 1, n))
                                    .text_sm()
                                    .muted();
                                let next_btn = ui
                                    .button(t("下一张"))
                                    .icon(IconName::ChevronRight)
                                    .icon_only()
                                    .ghost()
                                    .small()
                                    .tooltip(t("下一张"))
                                    .response();
                                hand(ui, &next_btn);
                                if next_btn.clicked() {
                                    goto = Some(if sel + 1 >= n { 0 } else { sel + 1 });
                                }
                            });
                        }
                        // 右：尺寸、放大倍率、全屏
                        ui.row()
                            .fill()
                            .items_center()
                            .justify_end()
                            .gap(10)
                            .children(|ui| {
                                if !compact_bar {
                                    if let Some((w, h)) = dims {
                                        ui.text(format_args!("{w}×{h}")).text_sm().muted();
                                    }
                                    if let Some(z) = zoom {
                                        let at_actual = self.preview.is_actual_pixels();
                                        let tip = if at_actual {
                                            t("点击或按 0 适应窗口")
                                        } else {
                                            t("点击或按 1 切换到 1:1 原始像素")
                                        };
                                        let zb = ui
                                            .button(format_args!("{z:.0}%"))
                                            .ghost()
                                            .small()
                                            .tooltip(tip)
                                            .response();
                                        hand(ui, &zb);
                                        if zb.clicked() {
                                            toggle_actual = true;
                                        }
                                    }
                                    if let Some(note) = self.preview.detail_note() {
                                        ui.text(note).text_sm().muted().truncate();
                                    }
                                }
                                let full_btn = ui
                                    .button(full_tip)
                                    .icon(if self.preview_full {
                                        IconName::Shrink
                                    } else {
                                        IconName::Expand
                                    })
                                    .icon_only()
                                    .ghost()
                                    .small()
                                    .tooltip(full_tip)
                                    .response();
                                hand(ui, &full_btn);
                                if full_btn.clicked() {
                                    toggle_full = true;
                                }
                            });
                    });

                ui.column().fill().children(|ui| {
                    // 处理中：选中项还没出结果或结果还在解码 → 遮罩 + 禁交互
                    let busy = matches!(self.phase, Phase::Running | Phase::Paused);
                    let waiting = busy
                        && self
                            .items
                            .get(self.selected)
                            .is_none_or(|it| {
                                matches!(it.status, ItemStatus::Pending | ItemStatus::Working)
                            });
                    // 有旧图占位时不再因为新图层还在解码就盖整块遮罩（避免每切一张都闪「处理中…」）
                    let mask = waiting
                        || (busy && self.preview.is_loading() && !self.preview.has_content());
                    let modal = self.settings_open
                        || self.about_open
                        || self.save_dialog.is_some()
                        || self.reset_dialog_open
                        || self.close_confirm;
                    self.preview.set_single(self.settings.wm_only);
                    self.preview.set_mask(mask);
                    self.preview.set_blocked(modal);
                    self.preview.ui(ui);
                });
            });

        if let Some(i) = goto {
            if i < self.items.len() {
                self.selected = i;
                self.auto_follow = false;
                self.follow_scroll_paused = false;
            }
        }
        if toggle_full {
            self.preview_full = !self.preview_full;
        }
        if toggle_actual {
            if self.preview.is_actual_pixels() {
                self.preview.fit_to_window();
            } else {
                self.preview.show_actual_pixels();
            }
        }
    }

    // ---------------------------------------------------------------- 界面：参数面板

    fn settings_panel(&mut self, ui: &mut Ui<'_>) {
        let th = ui.theme();
        let dir = self.out_dir_now();
        let writable = self.out_writable(&dir);
        let selected = self.selected;
        let checked_n = self.checked_count();
        let mut focused_any = false;
        let mut s = std::mem::take(&mut self.settings);
        let mut act = PanelActions::default();
        let items: &[QueueItem] = &self.items;

        ui.column()
            .w(SETTINGS_W)
            .h_fill()
            .bg(th.surface)
            .children(|ui| {
                ui.scroll().fill().children(|ui| {
                    ui.column().w_fill().px(12).py(12).gap(8).children(|ui| {
                        ui.row().w_fill().items_center().children(|ui| {
                            ui.text(t("参数方案")).font_semibold().text_size(15);
                            ui.spacer();
                            let reset_btn = ui
                                .button(t("恢复默认"))
                                .small()
                                .ghost()
                                .response();
                            hand(ui, &reset_btn);
                            if reset_btn.clicked() {
                                act.reset_defaults = true;
                            }
                        });

                        compress_card(ui, &mut s, &mut self.compress_open, &mut self.store, &mut act);
                        resize_card(
                            ui,
                            &mut s,
                            &mut self.resize_open,
                            items,
                            selected,
                            &mut focused_any,
                        );
                        watermark_card(
                            ui,
                            &mut s,
                            &mut self.wm_open,
                            &mut self.wm_img_touched,
                            &mut self.wm_kind_ask_at,
                            self.wm_kind_dialog_open,
                            &mut act,
                            &mut focused_any,
                            &mut self.font_families,
                            &mut self.wm_font_filter,
                        );
                        other_card(ui, &mut s, &mut self.other_open, &mut focused_any);
                        // 输出面板放在最底下
                        output_card(
                            ui,
                            &mut s,
                            &mut self.out_open,
                            items,
                            selected,
                            checked_n,
                            &dir,
                            writable,
                            &mut self.out_dir_ask_at,
                            self.out_dir_dialog_open,
                            &mut act,
                            &mut focused_any,
                        );
                    });
                });
            });

        // ---- 面板里的动作在这里统一落地 ----
        // 先处理「手动改过后缀」，再做自动跟随：否则这一帧刚输入的内容会被自动值盖回去
        if act.suffix_edited {
            self.suffix_auto = false;
        }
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
        self.settings = s;
        self.text_focused = focused_any;

        if act.clear_out_probe {
            self.out_probe = None;
        }
        if act.choose_exe_dir {
            if let Some(dir) = std::env::current_exe()
                .ok()
                .and_then(|p| p.parent().map(|d| d.to_path_buf()))
            {
                self.settings.out_dir = dir.join(t("输出")).display().to_string();
                self.out_probe = None;
            }
        }
        if let Some((name, profile)) = act.picked_preset {
            profile.apply_to(&mut self.settings);
            self.notify(tf("已套用预设「{}」", &[&name]), ToastTone::Info);
        }
        if act.open_save_dialog {
            self.save_dialog = Some(String::new());
            ui.open_dialog("save_preset");
        }
        if let Some(name) = act.delete_preset {
            self.delete_preset(&name);
        }
        if act.reset_defaults {
            // 只重置压缩参数，保存位置和并发是这台机器的环境，留着
            let dir = self.settings.out_dir.clone();
            let conc = self.settings.concurrency;
            let mut d = Settings::default();
            d.out_dir = dir;
            d.concurrency = conc;
            self.settings = d;
            self.notify(
                String::from(t("已恢复默认参数（保存位置保持不变）")),
                ToastTone::Info,
            );
        }
        // 暂停中改了参数或并发数：立即改写排队任务的参数并调整 worker 数，
        // 这样点「继续」时剩下的任务就按新参数跑
        if self.phase == Phase::Paused {
            let rev = settings_rev(&self.settings);
            let conc = self.settings.concurrency;
            if self.last_run_rev != Some(rev) || self.run_concurrency != conc {
                if let Some(pool) = self.pool.as_ref() {
                    pool.reconfigure(self.settings.clone(), conc as usize);
                }
                self.last_run_rev = Some(rev);
                self.run_concurrency = conc;
            }
        }
    }

    // ---------------------------------------------------------------- 界面：状态栏

    fn status_bar(&mut self, ui: &mut Ui<'_>) {
        let th = ui.theme();
        let n = self.items.len();
        let checked = self.checked_count();
        let done = self.done_count();
        let src = self.total_src();
        let out = self.total_out();
        let has_out = out > 0;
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
        let running = self.phase == Phase::Running;
        let paused = self.phase == Phase::Paused;
        let busy = running || paused;
        // 已完成的结果都被取消勾选、当前勾选的是新一批待处理图片时，按钮回到「开始压缩」
        let has_pending_checked = self
            .items
            .iter()
            .any(|i| i.checked && i.status == ItemStatus::Pending);
        let restart = is_restart_ready(self.phase, has_out, has_pending_checked);
        let wm_bad = self.wm_problem();
        let can = checked > 0 && wm_bad.is_none();
        let wm = self.settings.wm_on || self.settings.wm_only;
        let only_wm = self.settings.wm_only;

        // 进度平滑：差得远时追得快，快到了慢慢收，数字和条都不会一格格跳
        let now = Instant::now();
        let dt = self
            .last_progress_at
            .map(|t| now.duration_since(t).as_secs_f32().clamp(0.001, 0.1))
            .unwrap_or(0.016);
        self.last_progress_at = Some(now);
        // 上一批已跑完但勾选里只剩下新的待处理图片：进度回到 0，和「开始压缩」按钮一致
        let fresh_pending = !busy && self.phase == Phase::Done && !has_out && has_pending_checked;
        let target = if fresh_pending {
            0.0
        } else {
            self.progress.clamp(0.0, 1.0)
        };
        let diff = target - self.shown_progress;
        if diff.abs() > 0.002 {
            self.shown_progress += diff * (1.0 - (-dt * 11.0).exp());
            ui.request_repaint();
        } else {
            self.shown_progress = target;
        }
        let shown = self.shown_progress;
        let pct = format!("{:.0}%", shown * 100.0);

        let eta: Option<String> = if busy {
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

        let src_s = human_size(src);
        let out_s = if has_out {
            human_size(out)
        } else {
            String::from("—")
        };
        let saved_s = if has_out {
            human_size(saved)
        } else {
            String::from("—")
        };
        let ratio_s = ratio_text(ratio);
        let cnt_s = format!("{done} / {checked}");
        let primary_w = i18n::primary_btn_width();

        let (label, icon) = if running {
            (t("暂停"), IconName::Pause)
        } else if paused {
            (t("继续"), IconName::Play)
        } else if restart {
            (
                if only_wm {
                    t("重新加水印")
                } else if wm {
                    t("重新处理")
                } else {
                    t("重新压缩")
                },
                IconName::Refresh,
            )
        } else if only_wm {
            (t("开始加水印"), IconName::Play)
        } else if wm {
            (t("开始压缩+水印"), IconName::Play)
        } else {
            (t("开始压缩"), IconName::Play)
        };

        let mut do_start = false;
        let mut do_pause = false;
        let mut do_resume = false;
        let mut do_stop = false;
        let mut do_open = false;
        let mut bad_click: Option<String> = None;

        ui.column().w_fill().children(|ui| {
            ui.separator();
            ui.row()
                .w_fill()
                .h(STATUS_H)
                .items_center()
                .bg(th.surface)
                .children(|ui| {
                    // 左：原始 / 输出 / 节省（与左栏同宽，三块均匀分布）
                    ui.row()
                        .w(SIDE_W)
                        .h_fill()
                        .px(16)
                        .gap(8)
                        .items_center()
                        .justify_between()
                        .children(|ui| {
                            stat_block(ui, t("原始"), &src_s, None, false);
                            stat_block(ui, t("输出"), &out_s, None, !has_out);
                            stat_block(
                                ui,
                                t("节省"),
                                &saved_s,
                                if has_out {
                                    Some(ratio_s.as_str())
                                } else {
                                    None
                                },
                                !has_out,
                            );
                        });
                    ui.vertical_separator();
                    // 中：进度
                    ui.column()
                        .fill()
                        .h_fill()
                        .justify_center()
                        .px(14)
                        .gap(6)
                        .children(|ui| {
                        ui.row().w_fill().items_center().gap(6).children(|ui| {
                            ui.text(t("进度")).text_sm().muted();
                            ui.text(&pct).font_semibold().text_color(th.accent);
                            if paused {
                                ui.text(t("已暂停")).text_sm().text_color(th.warning);
                            } else if running {
                                if let Some(e) = eta.as_deref() {
                                    ui.text(e).text_sm().muted();
                                }
                            }
                            ui.spacer();
                            ui.text(tf("完成 {}", &[&cnt_s])).text_sm().muted();
                        });
                        ui.progress(shown as f64).w_fill();
                    });
                    // 右：主按钮 + 次按钮
                    ui.row().px(14).gap(8).items_center().children(|ui| {
                        let enabled = if busy { true } else { can };
                        let main_btn = ui
                            .button(label)
                            .icon(icon)
                            .primary()
                            .w(primary_w)
                            .disabled(!enabled)
                            .response();
                        hand(ui, &main_btn);
                        if main_btn.clicked() {
                            if running {
                                do_pause = true;
                            } else if paused {
                                do_resume = true;
                            } else if can {
                                do_start = true;
                            } else if let Some(m) = &wm_bad {
                                bad_click = Some(m.clone());
                            } else {
                                bad_click =
                                    Some(String::from(t("队列里没有可处理的图片")));
                            }
                        }
                        if busy {
                            let stop_btn = ui
                                .button(t("停止"))
                                .icon(IconName::Stop)
                                .outline()
                                .response();
                            hand(ui, &stop_btn);
                            if stop_btn.clicked() {
                                do_stop = true;
                            }
                        } else if has_out || (self.phase == Phase::Done && !has_pending_checked) {
                            let open_btn = ui
                                .button(t("打开输出目录"))
                                .icon(IconName::FolderOpen)
                                .outline()
                                .response();
                            hand(ui, &open_btn);
                            if open_btn.clicked() {
                                do_open = true;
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
            self.start();
        }
        if do_stop {
            self.stop();
        }
        if do_open {
            self.open_output_dir();
        }
        if let Some(msg) = bad_click {
            let is_wm = self.wm_problem().is_some();
            self.notify(msg, ToastTone::Warning);
            if is_wm {
                self.wm_open = true;
            }
        }
        let _ = n;
    }

    // ---------------------------------------------------------------- 界面：对话框

    fn save_preset_dialog(&mut self, ui: &mut Ui<'_>) {
        let Some(mut buf) = self.save_dialog.take() else {
            return;
        };
        let custom_names: Vec<String> =
            self.store.custom.iter().map(|x| x.name.clone()).collect();
        let builtin_names: Vec<String> = persist::builtin_presets()
            .into_iter()
            .map(|x| x.name)
            .collect();
        let mut save = false;
        let mut cancel = false;
        let mut submitted = false;

        let out = ui
            .dialog("save_preset")
            .title(t("保存为预设"))
            .children(|ui| {
                ui.text(t("把当前这套参数存下来，以后一键套用。"))
                    .text_sm()
                    .muted();
                let te = ui
                    .text_input(&mut buf)
                    .placeholder(t("例如：公众号配图"))
                    .w_fill()
                    .autofocus();
                submitted = te.submitted();
                let name = buf.trim().to_string();
                let conflict_builtin = builtin_names.iter().any(|n| n == &name);
                let overrides = custom_names.iter().any(|n| n == &name);
                let valid = !name.is_empty() && !conflict_builtin;
                let th = ui.theme();
                if name.is_empty() {
                    ui.text(t("名字不能为空")).text_sm().muted();
                } else if conflict_builtin {
                    ui.text(t("和内嵌预设同名了，换一个"))
                        .text_sm()
                        .text_color(th.danger);
                } else if overrides {
                    ui.text(t("已有同名预设，保存会覆盖它"))
                        .text_sm()
                        .text_color(th.warning);
                } else {
                    ui.text(tf("将保存为「{}」", &[&name])).text_sm().muted();
                }
                ui.row().w_fill().gap(8).justify_end().children(|ui| {
                    let cancel_btn = ui.button(t("取消")).outline().response();
                    hand(ui, &cancel_btn);
                    if cancel_btn.clicked() {
                        cancel = true;
                    }
                    let save_btn = ui
                        .button(t("保存"))
                        .primary()
                        .disabled(!valid)
                        .response();
                    hand(ui, &save_btn);
                    if save_btn.clicked() {
                        save = true;
                    }
                });
                valid
            });
        let dismissed = ui.dialog_dismissed("save_preset");
        let valid = out.unwrap_or(false);
        if (save || submitted) && valid {
            let name = buf.trim().to_string();
            ui.close_dialog("save_preset");
            self.save_preset(name);
        } else if cancel || dismissed {
            ui.close_dialog("save_preset");
        } else {
            self.save_dialog = Some(buf);
        }
    }

    /// 设置：CPUI 标准右侧 Sheet 面板（带遮罩、滑入动画、Esc/点遮罩关闭）
    fn settings_dialog(&mut self, ui: &mut Ui<'_>) {
        if self.settings_open && !ui.is_dialog_open("settings") {
            ui.open_dialog("settings");
        }
        let mut close = false;
        let _ = ui
            .sheet("settings")
            .title(t("设置"))
            .size(SHEET_W)
            .children(|ui| {
                ui.scroll().fill().children(|ui| {
                    ui.column().w_fill().gap(10).children(|ui| {
                        self.settings_dialog_body(ui, &mut close);
                    });
                });
                ui.row().w_fill().justify_end().children(|ui| {
                    let close_btn = ui.button(t("关闭")).outline().response();
                    hand(ui, &close_btn);
                    if close_btn.clicked() {
                        close = true;
                    }
                });
            });
        if close || ui.dialog_dismissed("settings") {
            if ui.is_dialog_open("settings") {
                ui.close_dialog("settings");
            }
            self.settings_open = false;
        }
    }

    fn settings_dialog_body(&mut self, ui: &mut Ui<'_>, close: &mut bool) {
        // ---------- 外观 ----------
        section_label(ui, t("外观"));
        let mut tm = self.theme_mode;
        let ((), seg_r) = ui.row().w_fill().children_with_response(|ui| {
            ui.segmented(&mut tm).w_fill().children(|g| {
                g.item(ThemeMode::System, t("跟随系统"));
                g.item(ThemeMode::Light, t("浅色"));
                g.item(ThemeMode::Dark, t("深色"));
            });
        });
        hand(ui, &seg_r);
        if tm != self.theme_mode {
            self.theme_mode = tm;
            self.applied_appearance = None;
            ui.request_repaint();
        }
        ui.text(t("强调色")).text_sm().muted();
        // 跟随系统 + 6 个预设色 + 调色板按钮：同一行排开，不换行
        ui.row().w_fill().items_center().gap(8).children(|ui| {
            let th = ui.theme();
            let sys = self.accent == Accent::System;
            let b = ui.button(t("跟随系统")).small();
            let b = if sys { b.primary() } else { b.outline() };
            let sys_btn = b
                .tooltip(t("用「设置 → 个性化 → 颜色」里选的那个色"))
                .response();
            hand(ui, &sys_btn);
            if sys_btn.clicked() {
                self.accent = Accent::System;
                self.applied_accent = None;
            }
            // 色板：6 个常用强调色
            for v in ACCENT_SWATCHES {
                let active = self.accent == Accent::Rgb(v);
                let style = Style::row()
                    .size(22, 22)
                    .rounded(11)
                    .bg(Color::hex(v))
                    .when(active, |s| s.ring(2, th.foreground));
                let ((), resp) = ui
                    .container(style)
                    .hover(move |s| s.ring(2, th.foreground.alpha(0.35)))
                    .children_with_response(|_| {});
                if resp.hovered() {
                    ui.set_cursor(CursorIcon::Pointer);
                }
                if resp.clicked() {
                    self.accent = Accent::Rgb(v);
                    self.applied_accent = None;
                }
            }
            ui.spacer();
            let mut c = match self.accent {
                Accent::Rgb(v) => Color::hex(v),
                Accent::System => th.accent,
            };
            let presets: [Color; 6] = [
                Color::hex(ACCENT_SWATCHES[0]),
                Color::hex(ACCENT_SWATCHES[1]),
                Color::hex(ACCENT_SWATCHES[2]),
                Color::hex(ACCENT_SWATCHES[3]),
                Color::hex(ACCENT_SWATCHES[4]),
                Color::hex(ACCENT_SWATCHES[5]),
            ];
            let cp = ui.color_picker(&mut c).presets(&presets).response();
            hand(ui, &cp);
            if cp.changed() {
                self.accent = Accent::Rgb(rgb_u32(c));
                self.applied_accent = None;
            }
        });

        ui.text(t("界面字体")).text_sm().muted();
        self.font_picker(ui);
        ui.separator();

        // ---------- 处理 ----------
        section_label(ui, t("处理"));
        slider_row(ui, t("并发数"), &mut self.settings.concurrency, 1..=16, "");
        ui.separator();

        // ---------- 更多 ----------
        section_label(ui, t("更多"));
        ui.text(t("界面语言")).text_sm().muted();
        let mut lc = self.lang_choice;
        let ((), seg_r) = ui.row().w_fill().children_with_response(|ui| {
            ui.segmented(&mut lc).w_fill().children(|g| {
                g.item(LangChoice::System, LangChoice::System.label());
                g.item(LangChoice::Zh, LangChoice::Zh.label());
                g.item(LangChoice::ZhTw, LangChoice::ZhTw.label());
                g.item(LangChoice::En, LangChoice::En.label());
            });
        });
        hand(ui, &seg_r);
        if lc != self.lang_choice {
            self.lang_choice = lc;
            i18n::set_lang(lc.resolve(i18n::system_lang()));
            self.applied_locale = None;
            self.flush_settings();
            ui.request_repaint();
        }
        ui.separator();

        // ---------- 维护 ----------
        section_label(ui, t("维护"));
        let path = persist::config_path();
        ui.row().w_fill().items_center().gap(8).children(|ui| {
            ui.text(t("配置文件")).text_sm().muted();
            ui.spacer();
            let open_cfg_btn = ui.button(t("打开目录")).small().ghost().response();
            hand(ui, &open_cfg_btn);
            if open_cfg_btn.clicked() {
                if let Some(dir) = path.parent() {
                    let _ = std::fs::create_dir_all(dir);
                    open_in_explorer(dir);
                }
            }
        });
        ui.text(path.display().to_string()).text_sm().muted().truncate();
        hint(ui, t("当前参数与外观都记在这里"));
        ui.row().w_fill().items_center().gap(8).children(|ui| {
            let reset_btn = ui.button(t("恢复初始设置")).outline().response();
            hand(ui, &reset_btn);
            if reset_btn.clicked() {
                self.reset_dialog_open = true;
                self.settings_open = false;
                *close = true;
                ui.open_dialog("reset_all");
            }
            ui.text(t("参数与外观回到出厂，自定义预设保留"))
                .text_sm()
                .muted()
                .truncate();
        });
    }

    fn reset_confirm_dialog(&mut self, ui: &mut Ui<'_>) {
        if !self.reset_dialog_open {
            return;
        }
        let confirmed = ui
            .alert_dialog("reset_all", t("恢复初始设置"))
            .description(t("参数与外观会回到出厂状态，自定义预设保留。确定要恢复吗？"))
            .cancel(t("取消"))
            .confirm(t("恢复"))
            .confirmed();
        if confirmed {
            self.reset_dialog_open = false;
            self.reset_everything();
        } else if ui.dialog_dismissed("reset_all") {
            self.reset_dialog_open = false;
        }
    }

    fn about_dialog(&mut self, ui: &mut Ui<'_>) {
        if self.about_open && !ui.is_dialog_open("about") {
            ui.open_dialog("about");
        }
        let out_dir = self.out_dir_now();
        let cfg = persist::config_path();
        let exe_dir = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.to_path_buf()))
            .unwrap_or_else(|| PathBuf::from("."));
        let mut close = false;
        let _ = ui
            .sheet("about")
            .title(t("关于 SpryPic · 轻捷"))
            .size(SHEET_W)
            .children(|ui| {
                ui.scroll().fill().children(|ui| {
                    ui.column().w_fill().gap(10).children(|ui| {
                ui.text(tf("版本 {}", &[&env!("CARGO_PKG_VERSION")])).font_semibold();
                ui.text(t("纯原生渲染，没有 Electron / WebView，不联网、不上传。"))
                    .text_sm()
                    .muted();
                ui.row().gap(6).items_center().children(|ui| {
                    ui.text(t("作者：")).text_sm().muted();
                    let link = ui.button("Leesing").link().response();
                    hand(ui, &link);
                    if link.clicked() {
                        open_url("https://github.com/Leesing");
                    }
                });
                ui.row().gap(6).items_center().children(|ui| {
                    ui.text(t("GitHub 开源仓库：")).text_sm().muted();
                    let link = ui
                        .button("https://github.com/Leesing/spry-pic")
                        .link()
                        .response();
                    hand(ui, &link);
                    if link.clicked() {
                        open_url("https://github.com/Leesing/spry-pic");
                    }
                });
                ui.separator();
                ui.text(t("自检 · 写入位置")).font_semibold();
                let rows = [
                    (t("配置"), cfg.clone(), false),
                    (t("输出"), out_dir.clone(), true),
                    (t("程序"), exe_dir.clone(), true),
                ];
                for (label, path, is_dir) in rows {
                    let ok = if is_dir {
                        probe_dir_writable(&path)
                    } else {
                        persist::writable(&path)
                    };
                    ui.row().w_fill().items_center().gap(8).children(|ui| {
                        ui.text(label).text_sm().muted().w(40);
                        ui.text(path.display().to_string())
                            .text_sm()
                            .muted()
                            .truncate();
                        if ok {
                            ui.badge(t("可写")).success();
                        } else {
                            ui.badge(t("不可写")).danger();
                        }
                    });
                }
                    });
                });
                ui.row().w_fill().justify_end().children(|ui| {
                    let close_btn = ui.button(t("关闭")).outline().response();
                    hand(ui, &close_btn);
                    if close_btn.clicked() {
                        close = true;
                    }
                });
            });
        if close || ui.dialog_dismissed("about") {
            if ui.is_dialog_open("about") {
                ui.close_dialog("about");
            }
            self.about_open = false;
        }
    }

    fn close_confirm_dialog(&mut self, ui: &mut Ui<'_>) {
        if !self.close_confirm {
            return;
        }
        // 关闭请求来自窗口事件（没有 Ui 句柄），这里补一次 open_dialog 把弹窗亮出来
        if !ui.is_dialog_open("close_confirm") {
            ui.open_dialog("close_confirm");
        }
        let total = self.checked_count();
        let done = self.done_count();
        let desc = tf(
            "已完成 {} / {}，还有 {} 张没处理完。现在退出会中断这批任务；已完成的结果已经保存。要退出还是继续处理？",
            &[&done, &total, &total.saturating_sub(done)],
        );
        let confirmed = ui
            .alert_dialog("close_confirm", t("正在处理中"))
            .description(desc)
            .cancel(t("继续处理"))
            .confirm(t("退出程序"))
            .danger()
            .confirmed();
        if confirmed {
            if let Some(pool) = self.pool.as_ref() {
                pool.cancel();
            }
            self.allow_close = true;
            self.close_confirm = false;
            self.flush_settings();
            self.save_session();
            ui.close_window();
        } else if ui.dialog_dismissed("close_confirm") {
            self.close_confirm = false;
            // 原来在跑就恢复；本来就是用户自己暂停的，保持暂停
            if self.close_was_running {
                self.resume_run();
            }
        }
    }
}

// ================================================================ 参数面板卡片（自由函数）

/// 参数卡片标题栏的图标：CPUI 内置图标，或自绘（尺寸调整 = 四个 45° 指向中心的箭头）。
#[derive(Clone, Copy)]
enum CardIcon {
    Named(IconName),
    ResizeArrows,
}

/// 自绘「尺寸调整」图标：四个 45° 指向中心的箭头。
/// 按 cpui-icons 规格画（24×24 网格、2 单位描边、圆头圆角），画在 16px 画布里。
fn draw_resize_arrows(ui: &mut Ui<'_>, color: Color) {
    let s = 16.0 / 24.0;
    ui.canvas(16.0, 16.0).paint(|p| {
        let style = cpui::StrokeStyle::new(2.0 * s)
            .cap(cpui::LineCap::Round)
            .join(cpui::LineJoin::Round);
        for &(sx, sy) in &[(-1.0f32, -1.0f32), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)] {
            // 箭杆从四角指向中心，箭头两翼朝角的方向张开（别越过中心）
            let cx = 12.0 + sx * 2.0;
            let cy = 12.0 + sy * 2.0;
            let sx0 = 12.0 + sx * 8.4;
            let sy0 = 12.0 + sy * 8.4;
            let mut shaft = cpui::Path::new();
            shaft.move_to(sx0 * s, sy0 * s);
            shaft.line_to(cx * s, cy * s);
            p.stroke_path(&shaft, style, color);
            let mut head = cpui::Path::new();
            head.move_to((cx + sx * 4.0) * s, cy * s);
            head.line_to(cx * s, cy * s);
            head.line_to(cx * s, (cy + sy * 4.0) * s);
            p.stroke_path(&head, style, color);
        }
    });
}

fn card_header(
    ui: &mut Ui<'_>,
    icon: CardIcon,
    title: &str,
    summary: &str,
    switch: Option<&mut bool>,
    open: bool,
) -> (bool, bool) {
    let th = ui.theme();
    let mut switched = false;
    let ((), resp) = ui
        .row()
        .w_fill()
        .items_center()
        .gap(8)
        .children_with_response(|ui| {
            match icon {
                CardIcon::Named(name) => {
                    ui.icon(name).size(16).text_color(th.accent);
                }
                CardIcon::ResizeArrows => draw_resize_arrows(ui, th.accent),
            }
            ui.text(title).font_semibold();
            if !summary.is_empty() {
                ui.text(summary).text_sm().muted().truncate();
            }
            ui.spacer();
            if let Some(sw) = switch {
                if compact_switch(ui, sw) {
                    switched = true;
                }
            }
            ui.icon(if open {
                IconName::ChevronUp
            } else {
                IconName::ChevronDown
            })
            .size(14)
            .text_color(th.muted_foreground);
        });
    hand(ui, &resp);
    (resp.clicked(), switched)
}

/// 队列行「处理中」动态图标：按 CPUI IconName::Loader 的几何（半径 9 / 描边 2，24 网格）
/// 每帧旋转绘制；cpui 的 Icon 组件本身不支持旋转，所以用 canvas 复刻同一形状并转起来。
fn loader_spin(ui: &mut Ui<'_>, th: Theme) {
    let rot = ui.elapsed().as_secs_f32() * 4.4;
    let accent = th.accent;
    ui.canvas(20.0, 20.0).paint(|p| {
        let mut path = cpui::Path::new();
        // IconName::Loader 是 -90°→210° 的 300° 圆弧，这里整体绕圆心旋转
        path.arc(
            (10.0, 10.0),
            7.5,
            rot - std::f32::consts::FRAC_PI_2,
            rot + 210.0_f32.to_radians(),
        );
        p.stroke_path(
            &path,
            cpui::StrokeStyle::new(20.0 * 2.0 / 24.0).cap(cpui::LineCap::Round),
            accent,
        );
    });
    // 动画：有处理中的行时每帧重绘
    ui.request_repaint();
}

/// 系统字体族下拉：空串表示「默认」项。设置页界面字体与文字水印字体共用。
fn family_picker(
    ui: &mut Ui<'_>,
    cur: &mut String,
    filter: &mut String,
    families: &mut Option<Vec<String>>,
    default_label: &str,
) {
    let shown = if cur.trim().is_empty() {
        String::from(default_label)
    } else {
        cur.clone()
    };
    let resp = ui
        .button(shown)
        .outline()
        .w_fill()
        .icon_end(IconName::ChevronUpDown)
        .response();
    hand(ui, &resp);
    let mut picked: Option<String> = None;
    ui.popover(&resp).w(300).children(|ui| {
        ui.text_input(&mut *filter)
            .small()
            .w_fill()
            .placeholder(t("搜索字体"));
        let q = filter.trim().to_lowercase();
        let fams = families
            .get_or_insert_with(|| fontlist::family_names(fontlist::system()))
            .clone();
        let mut names: Vec<String> = vec![String::new()];
        for fam in fams {
            if q.is_empty() || fam.to_lowercase().contains(&q) {
                names.push(fam);
            }
        }
        let th = ui.theme();
        ui.list(names.len()).row_height(28).h(240).show(|ui, i| {
            let name = names[i].clone();
            let label = if name.is_empty() {
                String::from(default_label)
            } else {
                name.clone()
            };
            let on = cur.trim() == name;
            let bg = if on {
                th.accent.alpha(0.10)
            } else {
                Color::hex(0x000000).alpha(0.0)
            };
            let hover_bg = if on {
                th.accent.alpha(0.16)
            } else {
                th.foreground.alpha(0.08)
            };
            let ((), r) = ui
                .container(
                    Style::row()
                        .fill()
                        .h(28)
                        .px(8)
                        .items_center()
                        .rounded(th.radius)
                        .bg(bg),
                )
                .hover(move |s| s.bg(hover_bg))
                .children_with_response(|ui| {
                    ui.text(label).truncate();
                });
            if r.hovered() {
                ui.set_cursor(CursorIcon::Pointer);
            }
            if r.clicked() {
                picked = Some(name);
            }
        });
    });
    if let Some(name) = picked {
        *cur = name;
        ui.close_popover();
    }
}

/// 鼠标悬停在可点击控件上时显示手型光标（CPUI 默认不给 Button / Slider 等设手型）
fn hand(ui: &mut Ui<'_>, r: &Response) {
    if r.hovered() {
        ui.set_cursor(CursorIcon::Pointer);
    }
}

/// 空标签开关在 CPUI 里会为「空文字」多留一个 LABEL_GAP（8 px），轨道看起来比滑条末端
/// 内缩 8 px；用固定 36 px 宽的容器包住（轨道正好 36），让轨道右缘与内容右缘对齐。
fn compact_switch(ui: &mut Ui<'_>, on: &mut bool) -> bool {
    let mut changed = false;
    let ((), resp) = ui
        .container(Style::row().w(36).h(20))
        .children_with_response(|ui| {
            if ui.switch(on, "").changed() {
                changed = true;
            }
        });
    hand(ui, &resp);
    changed
}

/// 一行开关：左侧文字、右侧胶囊开关（开关右边不再跟文字）
fn switch_row(ui: &mut Ui<'_>, label: &str, on: &mut bool, tip: &str) {
    let ((), resp) = ui
        .row()
        .w_fill()
        .items_center()
        .children_with_response(|ui| {
            ui.text(label).text_sm().muted();
            ui.spacer();
            compact_switch(ui, on);
        });
    hand(ui, &resp);
    if !tip.is_empty() {
        ui.tooltip(&resp, tip);
    }
}

/// 主按钮是否显示为「重新压缩 / 重新处理 / 重新加水印」：
/// 只有在当前勾选里已有处理结果，或整批已经跑完（且勾选里没有新的待处理项）时才显示。
fn is_restart_ready(phase: Phase, has_out: bool, has_pending_checked: bool) -> bool {
    let busy = matches!(phase, Phase::Running | Phase::Paused);
    !busy && (has_out || (phase == Phase::Done && !has_pending_checked))
}

/// 右侧面板的说明 / 注释小字：比正文小一号，避免和控件标签抢注意力
fn hint(ui: &mut Ui<'_>, text: impl std::fmt::Display) {
    ui.text(text).text_size(11.0).muted();
}

/// 锁定宽高比例时：由宽按选中图比例算高（四舍五入，限制在输入框范围）
fn linked_height(w: u32, orig_w: u32, orig_h: u32) -> u32 {
    let v = (w as f64 * orig_h.max(1) as f64 / orig_w.max(1) as f64).round();
    v.clamp(16.0, 20000.0) as u32
}

/// 锁定宽高比例时：由高按选中图比例算宽
fn linked_width(h: u32, orig_w: u32, orig_h: u32) -> u32 {
    let v = (h as f64 * orig_w.max(1) as f64 / orig_h.max(1) as f64).round();
    v.clamp(16.0, 20000.0) as u32
}

fn slider_row(ui: &mut Ui<'_>, label: &str, value: &mut u32, range: RangeInclusive<u32>, unit: &str) {
    ui.row().w_fill().items_center().children(|ui| {
        ui.text(label).text_sm().muted();
        ui.spacer();
        let txt = if unit.is_empty() {
            format!("{}", *value)
        } else {
            format!("{} {}", *value, unit)
        };
        ui.badge(txt).primary();
    });
    let r = ui.slider(&mut *value, range).step(1).w_fill().response();
    hand(ui, &r);
}

fn stat_block(ui: &mut Ui<'_>, label: &str, value: &str, badge: Option<&str>, dim: bool) {
    ui.column().gap(0).children(|ui| {
        ui.text(label).text_sm().muted();
        ui.row().gap(6).items_center().children(|ui| {
            if dim {
                ui.text(value).font_bold().text_size(15).muted();
            } else {
                ui.text(value).font_bold().text_size(15);
            }
            if let Some(b) = badge {
                ui.badge(b).success();
            }
        });
    });
}

fn section_label(ui: &mut Ui<'_>, text: &str) {
    ui.text(text).text_sm().muted().font_semibold();
}

fn compress_card(
    ui: &mut Ui<'_>,
    s: &mut Settings,
    open: &mut bool,
    store: &mut persist::Store,
    act: &mut PanelActions,
) {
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

    ui.card().w_fill().gap(8).children(|ui| {
        let was_wm_only = s.wm_only;
        let open_now = if s.wm_only { false } else { *open };
        let mut comp_on = !s.wm_only;
        let (toggled, _switched) = card_header(
            ui,
            CardIcon::Named(IconName::Zap),
            t("压缩"),
            &comp_summary,
            Some(&mut comp_on),
            open_now,
        );
        // 开关：关 = 只加水印（水印未开时顺手打开，避免「什么都不做」）
        if comp_on != !s.wm_only {
            s.wm_only = !comp_on;
            if s.wm_only {
                s.wm_on = true;
            }
        }
        if !was_wm_only && !s.wm_only && toggled {
            *open = !*open;
        }
        if was_wm_only && !s.wm_only {
            *open = true;
        }
        let body_open = *open && !s.wm_only;
        let fade = ui.animate("card_body", if body_open { 1.0 } else { 0.0 });
        if fade <= 0.02 {
            return;
        }
        ui.container(Style::column().w_fill().gap(8).opacity(fade))
            .children(|ui| {
        // ---------- 预设 ----------
        let prof = Profile::of(s);
        let builtin = persist::builtin_presets();
        let mut opts: Vec<(usize, String)> = vec![(0usize, String::from(t("自定义参数")))];
        let mut matched = 0usize;
        for (i, p) in builtin.iter().enumerate() {
            opts.push((i + 1, p.name.clone()));
            if p.profile == prof {
                matched = i + 1;
            }
        }
        let base = 1 + builtin.len();
        for (j, p) in store.custom.iter().enumerate() {
            opts.push((base + j, p.name.clone()));
            if p.profile == prof && matched == 0 {
                matched = base + j;
            }
        }
        ui.row().w_fill().items_center().children(|ui| {
            ui.text(t("预设")).text_sm().muted().font_semibold();
            ui.spacer();
            let save_preset_btn = ui
                .button(t("存为预设"))
                .small()
                .ghost()
                .tooltip(t("把当前这套参数存下来，下次一键套用"))
                .response();
            hand(ui, &save_preset_btn);
            if save_preset_btn.clicked() {
                act.open_save_dialog = true;
            }
        });
        let mut pick = matched;
        let sel_resp = ui.select(&mut pick, &opts).w_fill().response();
        hand(ui, &sel_resp);
        if pick != matched && pick != 0 {
            let p = if pick <= builtin.len() {
                &builtin[pick - 1]
            } else {
                &store.custom[pick - base]
            };
            act.picked_preset = Some((p.name.clone(), p.profile.clone()));
        }
        hint(ui, prof.summary());
        if matched >= base {
            let name = store.custom[matched - base].name.clone();
            let del_btn = ui.button(t("删除这个预设")).small().ghost().response();
            hand(ui, &del_btn);
            if del_btn.clicked() {
                act.delete_preset = Some(name);
            }
        }

        // ---------- 压缩等级 ----------
        section_label(ui, t("压缩等级"));
        let by_quality = s.mode != CompressMode::TargetSize;
        let mut pick_q = if by_quality { 0u8 } else { 1u8 };
        let ((), seg_r) = ui.row().w_fill().children_with_response(|ui| {
            ui.segmented(&mut pick_q).w_fill().children(|g| {
                g.item(0u8, t("指定质量"));
                g.item(1u8, t("目标体积"));
            });
        });
        hand(ui, &seg_r);
        if pick_q == 0 && !by_quality {
            s.mode = CompressMode::Smaller;
        } else if pick_q == 1 && by_quality {
            s.mode = CompressMode::TargetSize;
        }

        if s.mode != CompressMode::TargetSize {
            let png_out = s.format == OutFormat::Png;
            ui.row().w_fill().items_center().children(|ui| {
                ui.text(if png_out { t("色数") } else { t("质量") })
                    .text_sm()
                    .muted();
                ui.spacer();
                ui.badge(format_args!("{}", s.quality)).primary();
            });
            let qual_r = ui.slider(&mut s.quality, 10..=100).step(1).w_fill().response();
            hand(ui, &qual_r);
            ui.row().w_fill().gap(6).children(|ui| {
                for v in [45u8, 68, 78, 90, 100] {
                    let active = (s.quality as i16 - v as i16).abs() <= 3;
                    let b = ui.button(format_args!("{v}")).small();
                    let b = if active { b.primary() } else { b.outline() };
                    let r = b.w_fill().response();
                    hand(ui, &r);
                    if r.clicked() {
                        s.quality = v;
                    }
                }
            });
        } else {
            ui.row().w_fill().items_center().gap(8).children(|ui| {
                ui.text(t("目标")).text_sm().muted();
                ui.spacer();
                ui.number_input(&mut s.target_kb, 20..=5000)
                    .step(10)
                    .w(120);
                ui.text("KB").text_sm().muted();
            });
            hint(
                ui,
                t("先压进预算（PNG 先量化、其它先调质量），装不下才缩长宽"),
            );
        }

        // ---------- 输出格式 ----------
        section_label(ui, t("输出格式"));
        let mut fmt_idx = match s.format {
            OutFormat::Jpeg => 1usize,
            OutFormat::Png => 2,
            OutFormat::Webp => 3,
            OutFormat::Avif => 4,
            _ => 0,
        };
        let fopts = [
            (0usize, t("保持原格式")),
            (1usize, "JPEG"),
            (2usize, "PNG"),
            (3usize, "WebP"),
            (4usize, "AVIF"),
        ];
        let fmt_resp = ui
            .select(&mut fmt_idx, &fopts)
            .w_fill()
            .tooltip(format_desc(s.format))
            .response();
        hand(ui, &fmt_resp);
        s.format = match fmt_idx {
            1 => OutFormat::Jpeg,
            2 => OutFormat::Png,
            3 => OutFormat::Webp,
            4 => OutFormat::Avif,
            _ => OutFormat::Keep,
        };
            });
    });
}

fn resize_card(
    ui: &mut Ui<'_>,
    s: &mut Settings,
    open: &mut bool,
    items: &[QueueItem],
    selected: usize,
    focused: &mut bool,
) {
    let resize_summary = if !s.resize_on {
        String::from(t("未启用"))
    } else {
        match s.resize_mode {
            ResizeMode::Pixels => match s.px_mode {
                PxMode::Contain => tf("{}×{} 内", &[&s.width, &s.height]),
                PxMode::Width => tf("宽 {}", &[&s.width]),
                PxMode::Height => tf("高 {}", &[&s.height]),
                PxMode::Exact => format!("{}×{}", s.width, s.height),
            },
            ResizeMode::Percent => format!("{}%", s.percent),
            ResizeMode::LongEdge => tf("长边 {}", &[&s.long_edge]),
        }
    };
    ui.card().w_fill().gap(8).children(|ui| {
        let was = s.resize_on;
        let open_now = if s.resize_on { *open } else { false };
        let (toggled, _) = card_header(
            ui,
            CardIcon::ResizeArrows,
            t("尺寸调整"),
            &resize_summary,
            Some(&mut s.resize_on),
            open_now,
        );
        if s.resize_on && !was {
            *open = true;
        }
        if toggled && s.resize_on {
            *open = !*open;
        }
        let body_open = *open && s.resize_on;
        let fade = ui.animate("card_body", if body_open { 1.0 } else { 0.0 });
        if fade <= 0.02 {
            return;
        }
        ui.container(Style::column().w_fill().gap(8).opacity(fade))
            .children(|ui| {
        let cur = size_mode_of(s);
        let mut pick = cur;
        let opts = [
            (SizeMode::Percent, t("按百分比")),
            (SizeMode::LongEdge, t("按最长边")),
            (SizeMode::Width, t("指定宽度")),
            (SizeMode::Height, t("指定高度")),
            (SizeMode::Exact, t("自定义宽 × 高")),
        ];
        let sel_resp = ui.select(&mut pick, &opts).w_fill().response();
        hand(ui, &sel_resp);
        if pick != cur {
            apply_size_mode(s, pick);
        }
        let cur = size_mode_of(s);

        match cur {
            SizeMode::Percent => {
                slider_row(ui, t("缩放比例"), &mut s.percent, 5..=200, "%");
                ui.row().w_fill().gap(6).children(|ui| {
                    for v in [25u32, 50, 75] {
                        let b = ui.button(format_args!("{v}%")).small();
                        let b = if s.percent == v { b.primary() } else { b.outline() };
                        let r = b.w_fill().response();
                        hand(ui, &r);
                        if r.clicked() {
                            s.percent = v;
                        }
                    }
                });
            }
            SizeMode::LongEdge => {
                ui.row().w_fill().items_center().gap(8).children(|ui| {
                    ui.text(t("px 最长边")).text_sm().muted();
                    ui.spacer();
                    let e = ui
                        .number_input(&mut s.long_edge, 16..=20000)
                        .step(10)
                        .w(110);
                    *focused |= e.response().focused();
                });
                ui.row().w_fill().gap(6).children(|ui| {
                    for v in [720u32, 1080, 1440, 2160, 2560] {
                        let b = ui.button(format_args!("{v}")).small();
                        let b = if s.long_edge == v { b.primary() } else { b.outline() };
                        let r = b.w_fill().response();
                        hand(ui, &r);
                        if r.clicked() {
                            s.long_edge = v;
                        }
                    }
                });
            }
            SizeMode::Width | SizeMode::Height => {
                let is_w = cur == SizeMode::Width;
                ui.row().w_fill().items_center().gap(8).children(|ui| {
                    ui.text(if is_w { t("px 宽") } else { t("px 高") })
                        .text_sm()
                        .muted();
                    ui.spacer();
                    if is_w {
                        let e = ui
                            .number_input(&mut s.width, 16..=20000)
                            .step(10)
                            .w(110);
                        *focused |= e.response().focused();
                    } else {
                        let e = ui
                            .number_input(&mut s.height, 16..=20000)
                            .step(10)
                            .w(110);
                        *focused |= e.response().focused();
                    }
                });
                ui.row().w_fill().gap(6).children(|ui| {
                    for v in [1280u32, 1920, 2560, 3840] {
                        let active = if is_w { s.width == v } else { s.height == v };
                        let b = ui.button(format_args!("{v}")).small();
                        let b = if active { b.primary() } else { b.outline() };
                        let r = b.w_fill().response();
                        hand(ui, &r);
                        if r.clicked() {
                            if is_w {
                                s.width = v;
                            } else {
                                s.height = v;
                            }
                        }
                    }
                });
            }
            SizeMode::Exact => {
                let sel_dims = items
                    .get(selected)
                    .and_then(|i| i.dims)
                    .filter(|&(w, h)| w > 0 && h > 0);
                let lock_now = s.px_mode == PxMode::Contain;
                let mut w_changed = false;
                let mut h_changed = false;
                // 宽高各占一行（小窗口 / 英文界面下也不会把第二个输入框挤出卡片）
                ui.row().w_fill().items_center().gap(8).children(|ui| {
                    ui.text(t("宽")).text_sm().muted();
                    ui.spacer();
                    let e = ui
                        .number_input(&mut s.width, 16..=20000)
                        .step(10)
                        .small()
                        .w_fill();
                    let r = e.response();
                    *focused |= r.focused();
                    w_changed = r.changed();
                });
                ui.row().w_fill().items_center().gap(8).children(|ui| {
                    ui.text(t("高")).text_sm().muted();
                    ui.spacer();
                    let e = ui
                        .number_input(&mut s.height, 16..=20000)
                        .step(10)
                        .small()
                        .w_fill();
                    let r = e.response();
                    *focused |= r.focused();
                    h_changed = r.changed();
                });
                // 锁定比例：按选中图片的宽高比联动另一项（改宽算高、改高算宽）
                if lock_now {
                    if let Some((ow, oh)) = sel_dims {
                        if w_changed && !h_changed {
                            s.height = linked_height(s.width, ow, oh);
                        } else if h_changed && !w_changed {
                            s.width = linked_width(s.height, ow, oh);
                        }
                    }
                }
                let mut lock = s.px_mode == PxMode::Contain;
                let was_lock = lock;
                switch_row(
                    ui,
                    t("锁定宽高比例"),
                    &mut lock,
                    t("按选中图片的宽高比联动宽 / 高；其它比例的图片等比放入这个框"),
                );
                if lock != was_lock {
                    s.px_mode = if lock { PxMode::Contain } else { PxMode::Exact };
                    if lock {
                        if let Some((ow, oh)) = sel_dims {
                            s.height = linked_height(s.width, ow, oh);
                        }
                    }
                }
                if s.px_mode == PxMode::Contain {
                    if let Some((ow, oh)) = sel_dims {
                        hint(
                            ui,
                            tf(
                                "按选中图 {}×{} 的比例联动宽高；其它比例的图片等比放入这个框",
                                &[&ow, &oh],
                            ),
                        );
                    }
                }
            }
        }

        switch_row(
            ui,
            t("不放大图片"),
            &mut s.no_upscale,
            t("原图小于目标尺寸时保持原样"),
        );

        // 换算预览：用选中图算，队列其它图按各自比例
        if let Some((w, h)) = items.get(selected).and_then(|i| i.dims) {
            match target_dims(s, w, h) {
                Some(d) if d.changed_from(w, h) => {
                    let accent = ui.theme().accent;
                    ui.text(format_args!("{}×{} → {}×{}", w, h, d.w, d.h))
                        .text_sm()
                        .text_color(accent);
                }
                Some(d) => {
                    let mut line = tf("{}×{} → 不变", &[&w, &h]);
                    if d.kept_original {
                        line.push_str(t("（原图更小，保持原样）"));
                    }
                    hint(ui, line);
                }
                None => {}
            }
        }
        // 整批统计
        let (scaled, same, kept) = resize_stats(items, s);
        if scaled + same > 0 {
            let mut line = tf("队列 {} 张会缩放", &[&scaled]);
            if same > 0 {
                line.push_str(&tf("，{} 张已是目标尺寸", &[&same]));
            }
            if kept > 0 {
                line.push_str(&tf("，{} 张保持原样", &[&kept]));
            }
            hint(ui, line);
        }
            });
    });
}

#[allow(clippy::too_many_arguments)]
fn watermark_card(
    ui: &mut Ui<'_>,
    s: &mut Settings,
    open: &mut bool,
    wm_img_touched: &mut bool,
    kind_ask_at: &mut Option<Instant>,
    kind_dialog_open: bool,
    act: &mut PanelActions,
    focused: &mut bool,
    font_families: &mut Option<Vec<String>>,
    font_filter: &mut String,
) {
    let th = ui.theme();
    let pos_all = [
        t("左上"),
        t("上"),
        t("右上"),
        t("左"),
        t("居中"),
        t("右"),
        t("左下"),
        t("下"),
        t("右下"),
    ];
    let wm_pos_txt = pos_all
        .get(s.wm_pos.min(8) as usize)
        .copied()
        .unwrap_or("");
    let wm_summary = if !s.wm_on {
        String::from(t("未启用"))
    } else {
        let kind = if s.wm_kind == 1 {
            t("图片水印")
        } else {
            t("文字水印")
        };
        tf("{} · {}", &[&kind, &wm_pos_txt])
    };

    ui.card().w_fill().gap(8).children(|ui| {
        let open_now = if s.wm_on { *open } else { false };
        let (toggled, _) = card_header(
            ui,
            CardIcon::Named(IconName::Droplet),
            t("水印"),
            &wm_summary,
            Some(&mut s.wm_on),
            open_now,
        );
        if !s.wm_on {
            s.wm_only = false;
        }
        if toggled && s.wm_on {
            *open = !*open;
        }
        let body_open = *open && s.wm_on;
        let fade = ui.animate("card_body", if body_open { 1.0 } else { 0.0 });
        if fade <= 0.02 {
            return;
        }
        ui.container(Style::column().w_fill().gap(8).opacity(fade))
            .children(|ui| {
        // 文字 / 图片：点「图片」且还没选图时，先让胶囊滑过去，再延迟弹系统对话框；
        // 取消选择就滑回「文字」（由 ui() 里的延迟定时器和 file_dialog_outcome 统一处理）
        let pending = kind_ask_at.is_some() || kind_dialog_open;
        let mut kind = if pending { 1u32 } else { s.wm_kind.min(1) };
        let ((), seg_r) = ui.row().w_fill().children_with_response(|ui| {
            ui.segmented(&mut kind).w_fill().children(|g| {
                g.item(0u32, t("文字"));
                g.item(1u32, t("图片"));
            });
        });
        hand(ui, &seg_r);
        if pending {
            if kind == 0 && kind_ask_at.is_some() {
                *kind_ask_at = None;
            }
        } else if kind == 1 && s.wm_kind != 1 {
            if s.wm_image.trim().is_empty() {
                *kind_ask_at = Some(Instant::now());
            } else {
                s.wm_kind = 1;
            }
        } else if kind == 0 && s.wm_kind == 1 {
            s.wm_kind = 0;
        }

        if s.wm_kind == 0 {
            let text_bad = s.wm_text.trim().is_empty();
            ui.row().w_fill().items_center().gap(8).children(|ui| {
                ui.text(t("文字")).text_sm().muted().w(30);
                let e = ui
                    .text_input(&mut s.wm_text)
                    .w_fill()
                    .placeholder("SpryPic");
                *focused |= e.response().focused();
            });
            if text_bad {
                ui.text(t("水印文字不能为空（可用 {name} {date}）"))
                    .text_sm()
                    .text_color(th.danger);
            }
            ui.row().w_fill().items_center().gap(8).children(|ui| {
                ui.text(t("字体")).text_sm().muted().w(30);
                family_picker(
                    ui,
                    &mut s.wm_font,
                    font_filter,
                    font_families,
                    t("默认（微软雅黑 UI）"),
                );
            });
            slider_row(ui, t("字号"), &mut s.wm_size, 1..=20, "%");
            ui.row().w_fill().items_center().gap(8).children(|ui| {
                ui.text(t("颜色")).text_sm().muted();
                ui.spacer();
                let mut c = Color::hex(s.wm_color & 0xFFFFFF);
                let cp = ui.color_picker(&mut c).response();
                hand(ui, &cp);
                if cp.changed() {
                    s.wm_color = rgb_u32(c);
                }
            });
        } else {
            let path_now = s.wm_image.trim().to_string();
            let path_bad = path_now.is_empty();
            let path_missing =
                !path_bad && image::image_dimensions(Path::new(&path_now)).is_err();
            ui.row().w_fill().items_center().gap(6).children(|ui| {
                let e = ui
                    .text_input(&mut s.wm_image)
                    .w_fill()
                    .placeholder(t("未选择水印图片"));
                *focused |= e.response().focused();
                let pick_btn = ui.button(t("选择")).outline().response();
                hand(ui, &pick_btn);
                if pick_btn.clicked() {
                    ui.show_file_dialog(
                        "wm_image",
                        FileDialog::open_file().filter(
                            t("图片"),
                            &["png", "jpg", "jpeg", "webp", "bmp", "gif"],
                        ),
                    );
                }
            });
            if path_bad {
                ui.text(t("还没选择水印图片")).text_sm().text_color(th.danger);
            } else if path_missing {
                ui.text(t("水印图片不存在或无法读取，请重新选择"))
                    .text_sm()
                    .text_color(th.danger);
            }
            let label = if *wm_img_touched || s.wm_img_scale != 100 {
                t("宽度占比")
            } else {
                t("宽度占比（原始大小）")
            };
            let before = s.wm_img_scale;
            slider_row(ui, label, &mut s.wm_img_scale, 1..=300, "%");
            if s.wm_img_scale != before {
                *wm_img_touched = true;
            }
        }

        slider_row(ui, t("不透明度"), &mut s.wm_opacity, 5..=100, "%");
        slider_row(ui, t("旋转"), &mut s.wm_angle, 0..=90, "°");

        // 位置：九宫格
        let mut pos_idx = (s.wm_pos as usize).min(8);
        let popts: Vec<(usize, &str)> = pos_all
            .iter()
            .enumerate()
            .map(|(i, n)| (i, *n))
            .collect();
        ui.row().w_fill().items_center().children(|ui| {
            ui.text(t("位置")).text_sm().muted();
            ui.spacer();
            let pos_resp = ui.select(&mut pos_idx, &popts).w(150).response();
            hand(ui, &pos_resp);
        });
        s.wm_pos = pos_idx as u32;

        slider_row(ui, t("边距"), &mut s.wm_margin, 0..=20, "%");
        switch_row(ui, t("平铺"), &mut s.wm_tile, "");
        if s.wm_tile {
            slider_row(ui, t("间距"), &mut s.wm_gap, 0..=300, "%");
        }
        let _ = act;
            });
    });
}

#[allow(clippy::too_many_arguments)]
fn output_card(
    ui: &mut Ui<'_>,
    s: &mut Settings,
    open: &mut bool,
    items: &[QueueItem],
    selected: usize,
    checked_n: usize,
    _dir_now: &Path,
    writable: bool,
    out_ask_at: &mut Option<Instant>,
    out_dialog_open: bool,
    act: &mut PanelActions,
    focused: &mut bool,
) {
    let th = ui.theme();
    let same_dir = is_same_dir(&s.out_dir);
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

    ui.card().w_fill().gap(8).children(|ui| {
        let (toggled, _) = card_header(
            ui,
            CardIcon::Named(IconName::Save),
            t("输出"),
            &out_summary,
            None,
            *open,
        );
        if toggled {
            *open = !*open;
        }
        let body_open = *open;
        let fade = ui.animate("card_body", if body_open { 1.0 } else { 0.0 });
        if fade <= 0.02 {
            return;
        }
        ui.container(Style::column().w_fill().gap(8).opacity(fade))
            .children(|ui| {
        // ---------- 保存位置：说明在左、胶囊开关在右（同一行） ----------
        let same = is_same_dir(&s.out_dir);
        let pending = out_ask_at.is_some() || out_dialog_open;
        // 点到「指定文件夹」：胶囊先滑到位，稍后（鼠标松开后）再弹系统文件夹框；
        // 选好才切过去，取消就滑回「原文件夹」，可以再次点击
        let mut pick = if pending || !same { 1u8 } else { 0u8 };
        ui.row().w_fill().items_center().gap(8).children(|ui| {
            ui.text(t("保存位置")).text_sm().muted().font_semibold();
            ui.spacer();
            let ((), seg_r) = ui.row().w(210).children_with_response(|ui| {
                ui.segmented(&mut pick).w_fill().children(|g| {
                    g.item(0u8, t("原文件夹"));
                    g.item(1u8, t("指定文件夹"));
                });
            });
            hand(ui, &seg_r);
        });
        if pick == 1 && same && !pending {
            *out_ask_at = Some(Instant::now());
        } else if pick == 0 && (pending || !same) {
            if out_ask_at.is_some() {
                *out_ask_at = None;
            }
            if !same {
                s.out_dir = String::from(OUT_SAME_DIR);
                act.clear_out_probe = true;
            }
        }
        let same = is_same_dir(&s.out_dir);
        if !same {
            ui.row().w_fill().gap(6).children(|ui| {
                let e = ui.text_input(&mut s.out_dir).small().w_fill();
                *focused |= e.response().focused();
                let out_pick_btn = ui
                    .button(t("选择"))
                    .small()
                    .outline()
                    .icon(IconName::FolderOpen)
                    .response();
                hand(ui, &out_pick_btn);
                if out_pick_btn.clicked() {
                    ui.show_file_dialog("out_dir", FileDialog::open_folder());
                }
            });
        }
        if !writable {
            ui.alert(t("这个位置写不进去（受控文件夹访问 / 权限），压缩会失败")).danger();
            ui.row().w_fill().items_center().gap(8).children(|ui| {
                let exe_dir_btn = ui
                    .button(t("改到程序目录"))
                    .small()
                    .outline()
                    .tooltip(t("在程序旁边建一个「输出」文件夹，那个位置通常允许写"))
                    .response();
                hand(ui, &exe_dir_btn);
                if exe_dir_btn.clicked() {
                    act.choose_exe_dir = true;
                }
                ui.text(t("或在安全中心允许本程序")).text_sm().muted().truncate();
            });
        }

        // ---------- 重命名格式 ----------
        section_label(ui, t("重命名格式"));
        let e = ui
            .text_input(&mut s.name_template)
            .small()
            .w_fill()
            .placeholder("{name}{suffix}");
        *focused |= e.response().focused();
        let tokens: [(&str, &str); 7] = [
            ("{name}", t("原文件名（不含扩展名）")),
            ("{suffix}", t("后缀输入框里的内容，如 _min")),
            ("{index}", t("批次序号，位数随队列规模自动扩展")),
            ("{date}", t("源文件修改日期，形如 20241214")),
            ("{width}", t("缩放后的宽度（像素）")),
            ("{height}", t("缩放后的高度（像素）")),
            ("{foldername}", t("源文件所在文件夹名")),
        ];
        ui.flow().w_fill().gap(6).children(|ui| {
            for (tok, tip) in tokens {
                let on = s.name_template.contains(tok);
                let b = ui.button(tok).small();
                let b = if on { b.primary() } else { b.outline() };
                let r = b.tooltip(tip).response();
                hand(ui, &r);
                if r.clicked() {
                    if on {
                        s.name_template = s.name_template.replace(tok, "");
                    } else {
                        s.name_template.push_str(tok);
                    }
                }
            }
        });

        // ---------- 后缀 ----------
        ui.row().w_fill().items_center().gap(8).children(|ui| {
            ui.text(t("后缀")).text_sm().muted().w(30);
            let e = ui
                .text_input(&mut s.suffix)
                .small()
                .w(110)
                .placeholder("_min");
            let r = e.response();
            if r.changed() {
                act.suffix_edited = true;
            }
            *focused |= r.focused();
        });
        let shown = sample_name_elided(s, items.get(selected), checked_n, 34);
        hint(ui, format_args!("{} {}", t("例："), shown));

        // ---------- 重名时 ----------
        let mut c_idx = match s.conflict {
            Conflict::Overwrite => 1usize,
            Conflict::Skip => 2,
            Conflict::Suffix => 0,
        };
        let copts = [
            (0usize, t("加后缀另存")),
            (1usize, t("覆盖原图")),
            (2usize, t("跳过同名")),
        ];
        ui.row().w_fill().items_center().gap(8).children(|ui| {
            ui.text(t("重名时")).text_sm().muted().font_semibold();
            ui.spacer();
            let c_resp = ui.select(&mut c_idx, &copts).w(160).response();
            hand(ui, &c_resp);
        });
        s.conflict = match c_idx {
            1 => Conflict::Overwrite,
            2 => Conflict::Skip,
            _ => Conflict::Suffix,
        };
        if s.conflict == Conflict::Overwrite {
            ui.alert(t(
                "源文件会被直接改写，没有撤销。这项不会被记住，下次打开自动回到「加后缀另存」。",
            ))
            .title(t("正在覆盖原图"))
            .danger();
        }
        let _ = th;
            });
    });
}

fn other_card(ui: &mut Ui<'_>, s: &mut Settings, open: &mut bool, focused: &mut bool) {
    ui.card().w_fill().gap(8).children(|ui| {
        let (toggled, _) = card_header(
            ui,
            CardIcon::Named(IconName::Wrench),
            t("其他"),
            "",
            None,
            *open,
        );
        if toggled {
            *open = !*open;
        }
        let body_open = *open;
        let fade = ui.animate("card_body", if body_open { 1.0 } else { 0.0 });
        if fade <= 0.02 {
            return;
        }
        ui.container(Style::column().w_fill().gap(8).opacity(fade))
            .children(|ui| {
        let exif_tip = format!(
            "{}\n{}",
            t("相机、镜头、时间、GPS 原样带走，方向和宽高按新尺寸改。"),
            t("注意：GPS 位置也会保留，对外发图前想清楚。")
        );
        switch_row(ui, t("保留 EXIF"), &mut s.keep_exif, &exif_tip);
        let jl_tip = format!(
            "{}\n{}",
            t("只重编霍夫曼表与扫描脚本，像素逐字节不变；仅对未缩放、未加水印、输出仍为 JPEG 的图片生效"),
            t("目标体积模式、加水印或缩放时按常规压缩处理")
        );
        switch_row(ui, t("JPEG 无损重压"), &mut s.jpeg_lossless, &jl_tip);
        let mut effort = s.png_effort.min(2);
        let ((), effort_resp) = ui
            .row()
            .w_fill()
            .items_center()
            .gap(8)
            .children_with_response(|ui| {
                ui.text(t("PNG 压缩强度")).text_sm().muted();
                ui.spacer();
                ui.segmented(&mut effort).children(|g| {
                    g.item(0u8, t("快速"));
                    g.item(1u8, t("标准"));
                    g.item(2u8, t("极致"));
                });
            });
        ui.tooltip(
            &effort_resp,
            t("只影响 PNG 用 oxipng 重压时的耗时与体积：快速更快，极致更小但更慢（像素不变）"),
        );
        s.png_effort = effort;
        slider_row(ui, t("并发数"), &mut s.concurrency, 1..=16, "");
        let _ = focused;
            });
    });
}

// ================================================================ App

impl App for SpryApp {
    fn ui(&mut self, ui: &mut Ui<'_>) {
        if self.warmup > 0 {
            self.warmup -= 1;
            ui.request_repaint();
        }
        self.sync_appearance(ui);

        // 首帧：后台线程的 Waker 要等第一帧从 Ui 拿
        if self.waker.is_none() {
            let w = ui.waker();
            let (worker, rx) = Worker::new(w.clone());
            self.thumbs = Some(worker);
            self.thumb_rx = Some(rx);
            self.waker = Some(w);
        }

        if let Some(msg) = self.startup_toast.take() {
            self.notify(msg, ToastTone::Warning);
        }

        // 命令行传入的图片：首帧入队，带 --auto 就直接开压
        if !self.pending_args.is_empty() {
            let paths = std::mem::take(&mut self.pending_args);
            self.add_files(paths);
            if let Some(notice) = self.pending_notice.take() {
                self.notify(notice, ToastTone::Warning);
            }
            if self.auto_start {
                self.auto_start = false;
                self.start();
            }
        }

        self.poll_thumbs();
        self.poll_pool();

        // 文件对话框结果
        if let Some(paths) = ui.file_dialog_result("add_files") {
            let paths = paths.to_vec();
            self.add_files(paths);
        }
        if let Some(paths) = ui.file_dialog_result("add_folder") {
            let paths = paths.to_vec();
            self.add_files(paths);
        }
        if let Some(outcome) = ui.file_dialog_outcome("out_dir") {
            let chosen = match outcome {
                cpui::FileDialogOutcome::Chosen(paths) => paths.first().cloned(),
                _ => None,
            };
            if let Some(p) = chosen {
                self.settings.out_dir = p.display().to_string();
                self.out_probe = None;
            }
            self.out_dir_dialog_open = false;
            self.out_dir_ask_at = None;
        }
        if let Some(outcome) = ui.file_dialog_outcome("wm_kind") {
            let chosen = match outcome {
                cpui::FileDialogOutcome::Chosen(paths) => paths.first().cloned(),
                _ => None,
            };
            if let Some(p) = chosen {
                self.settings.wm_image = p.display().to_string();
                self.settings.wm_img_scale = 100;
                self.wm_img_touched = false;
                self.settings.wm_kind = 1;
            } else if self.wm_kind_switching {
                // 取消选择：滑回「文字」
                self.settings.wm_kind = 0;
            }
            self.wm_kind_dialog_open = false;
            self.wm_kind_ask_at = None;
            self.wm_kind_switching = false;
        }
        if let Some(paths) = ui.file_dialog_result("wm_image") {
            if let Some(p) = paths.first() {
                self.settings.wm_image = p.display().to_string();
                self.settings.wm_img_scale = 100;
                self.wm_img_touched = false;
                self.settings.wm_kind = 1;
            }
        }

        // 拖放进来的文件 / 文件夹
        let dropped: Vec<PathBuf> = ui.dropped_files().to_vec();
        if !dropped.is_empty() {
            self.add_files(dropped);
        }

        // 预览全屏：Esc 退出
        if self.preview_full && (self.items.is_empty() || ui.key_pressed(Key::Escape)) {
            self.preview_full = false;
        }

        // 空格：开始 / 暂停 / 继续（输入框聚焦、有对话框时不抢）；
        // 预览缩放：1 = 1:1 原始像素，0 = 适应窗口
        let modal = self.settings_open
            || self.about_open
            || self.save_dialog.is_some()
            || self.close_confirm
            || self.reset_dialog_open;
        if ui.key_pressed(Key::Space) && !self.text_focused && !modal {
            match self.phase {
                Phase::Running => self.pause_run(),
                Phase::Paused => self.resume_run(),
                _ => {
                    if self.checked_count() > 0 {
                        self.start();
                    }
                }
            }
        }
        if !self.text_focused && !modal {
            let typed = ui.input().text.clone();
            if typed.contains('1') {
                self.preview.show_actual_pixels();
            }
            if typed.contains('0') {
                self.preview.fit_to_window();
            }
        }

        // 预览同步：每帧同步（切图 / 改水印参数都实时反映；水印预览由后台 latest-wins 线程跟手重算）
        self.sync_preview();

        // 窗口几何：非最大化时记住位置与大小（下次打开回到原处）
        if self.warmup == 0 {
            let maximized_now = ui.window_maximized();
            if maximized_now != self.last_max {
                self.last_max = maximized_now;
            }
            if !maximized_now {
                if let Some(p) = ui.window_position() {
                    if self
                        .last_pos
                        .map_or(true, |q| (q.0 - p.0).abs() > 0.5 || (q.1 - p.1).abs() > 0.5)
                    {
                        self.last_pos = Some((p.0.round(), p.1.round()));
                    }
                }
                let (w, h) = ui.window_size();
                if w >= 640.0
                    && h >= 480.0
                    && self
                        .last_size
                        .map_or(true, |q| (q.0 - w).abs() > 0.5 || (q.1 - h).abs() > 0.5)
                {
                    self.last_size = Some((w.round(), h.round()));
                }
            }
        }

        self.autosave_tick();

        // 浮层提示（CPUI 原生 Toast）：放在预览区底部居中（左右让开侧栏、下方让开状态栏）
        let (toast_l, toast_r) = if self.preview_full {
            (0.0, 0.0)
        } else if self.settings_open || self.about_open {
            // 右侧 Sheet 面板打开时，预览可见区只剩「队列栏 ↔ 面板左缘」之间
            (SIDE_W, SHEET_W + 8.0)
        } else {
            (SIDE_W, SETTINGS_W)
        };
        ui.set_toast_position(ToastPosition::BottomCenter);
        ui.set_toast_insets(Edges {
            left: toast_l,
            right: toast_r,
            top: 0.0,
            bottom: STATUS_H + 14.0,
        });
        if let Some((msg, tone, key)) = self.pending_toast.take() {
            let long = matches!(tone, ToastTone::Danger | ToastTone::Warning);
            let toast = ui
                .toast(msg)
                .key(key)
                .duration(Duration::from_millis(if long { 5200 } else { 4200 }));
            match tone {
                ToastTone::Success => {
                    toast.success();
                }
                ToastTone::Warning => {
                    toast.warning();
                }
                ToastTone::Danger => {
                    toast.danger();
                }
                ToastTone::Info => {
                    toast.primary();
                }
            }
        }

        let th = ui.theme();
        ui.column().fill().bg(th.background).children(|ui| {
            self.titlebar(ui);
            ui.separator();
            if self.preview_full {
                self.center_panel(ui);
            } else {
                ui.row().fill().children(|ui| {
                    self.queue_panel(ui);
                    ui.vertical_separator();
                    self.center_panel(ui);
                    ui.vertical_separator();
                    self.settings_panel(ui);
                });
                self.status_bar(ui);
            }
        });

        // 延迟弹框：等胶囊动画走完、鼠标松开后再弹系统文件对话框
        // （CPUI 只在有事件时出帧，等待期间要主动请求重绘，到点才会触发）
        if self.out_dir_ask_at.is_some() || self.wm_kind_ask_at.is_some() {
            ui.request_repaint();
        }
        if let Some(t0) = self.out_dir_ask_at {
            if t0.elapsed() >= Duration::from_millis(220) && !ui.input().down && !self.out_dir_dialog_open {
                self.out_dir_ask_at = None;
                self.out_dir_dialog_open = true;
                ui.show_file_dialog("out_dir", FileDialog::open_folder());
            }
        }
        if let Some(t0) = self.wm_kind_ask_at {
            if t0.elapsed() >= Duration::from_millis(220) && !ui.input().down && !self.wm_kind_dialog_open {
                self.wm_kind_ask_at = None;
                self.wm_kind_dialog_open = true;
                self.wm_kind_switching = true;
                ui.show_file_dialog(
                    "wm_kind",
                    FileDialog::open_file().filter(
                        t("图片"),
                        &["png", "jpg", "jpeg", "webp", "bmp", "gif"],
                    ),
                );
            }
        }

        // 模态对话框（放在布局之后，盖在主界面之上）
        self.save_preset_dialog(ui);
        self.settings_dialog(ui);
        self.about_dialog(ui);
        self.reset_confirm_dialog(ui);
        self.close_confirm_dialog(ui);

        // 拖放悬停提示
        if ui.files_hovering() {
            ui.overlay(Place::Fill)
                .bg(th.background.alpha(0.92))
                .children(|ui| {
                    ui.empty(t("拖入图片或文件夹"))
                        .icon(IconName::Download)
                        .description(t("或点击选择文件"));
                });
        }

        // 基线采样：跑满帧数后写出帧耗时并退出
        if let Some(b) = self.bench.as_mut() {
            if b.tick(ui) {
                ui.quit();
            }
        }

        // 有未落盘的参数改动：保持重绘，等防抖到点
        if self.dirty_at.is_some() {
            ui.request_repaint();
        }
    }

    fn close_requested(&mut self, _window: Window) -> bool {
        // 关窗前把没落盘的改动写掉（防抖期间直接关窗也不会丢）
        self.flush_settings();
        self.save_session();
        // 正在处理（或已暂停但仍有一批没做完）：先拦下这次关闭，暂停后台并弹确认
        if matches!(self.phase, Phase::Running | Phase::Paused) && !self.allow_close {
            if !self.close_confirm {
                self.close_was_running = self.phase == Phase::Running;
                if let Some(pool) = self.pool.as_ref() {
                    pool.pause(true);
                }
                self.phase = Phase::Paused;
                self.close_confirm = true;
            }
            return false;
        }
        true
    }

    fn paint(&mut self, tag: u32, frame: &mut Frame<'_>, rect: Rect) {
        if tag == preview::TAG {
            self.preview.paint(frame, rect);
        }
    }
}

// ---------------------------------------------------------------- 命令行

fn parse_cli(settings: &mut Settings) -> Cli {
    let mut pending: Vec<PathBuf> = Vec::new();
    let mut auto_start = false;
    let mut overrides = false;
    let mut scan = ScanCut::default();

    let mut args = std::env::args_os().skip(1);
    while let Some(arg) = args.next() {
        let text = arg.to_string_lossy().to_string();
        match text.as_str() {
            "--auto" => {
                auto_start = true;
                continue;
            }
            "--resize-width" => {
                if let Some(v) = args.next().and_then(|v| v.to_string_lossy().parse().ok()) {
                    settings.resize_on = true;
                    settings.resize_mode = ResizeMode::Pixels;
                    settings.px_mode = PxMode::Width;
                    settings.width = v;
                    overrides = true;
                }
                continue;
            }
            "--resize-long-edge" => {
                if let Some(v) = args.next().and_then(|v| v.to_string_lossy().parse().ok()) {
                    settings.resize_on = true;
                    settings.resize_mode = ResizeMode::LongEdge;
                    settings.long_edge = v;
                    overrides = true;
                }
                continue;
            }
            "--out" => {
                if let Some(v) = args.next() {
                    settings.out_dir = v.to_string_lossy().to_string();
                    overrides = true;
                }
                continue;
            }
            "--quality" => {
                if let Some(v) = args.next().and_then(|v| v.to_string_lossy().parse::<u32>().ok()) {
                    settings.quality = v.clamp(1, 100) as u8;
                    overrides = true;
                }
                continue;
            }
            "--mode" => {
                if let Some(v) = args.next() {
                    match v.to_string_lossy().as_ref() {
                        "keep_detail" | "keep-detail" => settings.mode = CompressMode::KeepDetail,
                        "smaller" => settings.mode = CompressMode::Smaller,
                        "target_size" | "target-size" | "target" => {
                            settings.mode = CompressMode::TargetSize
                        }
                        _ => {}
                    }
                    overrides = true;
                }
                continue;
            }
            "--target-kb" => {
                if let Some(v) = args.next().and_then(|v| v.to_string_lossy().parse::<u32>().ok()) {
                    settings.target_kb = v.clamp(1, 1_000_000);
                    overrides = true;
                }
                continue;
            }
            "--format" => {
                if let Some(v) = args.next() {
                    match v.to_string_lossy().to_lowercase().as_str() {
                        "keep" | "original" => settings.format = OutFormat::Keep,
                        "jpeg" | "jpg" => settings.format = OutFormat::Jpeg,
                        "png" => settings.format = OutFormat::Png,
                        "webp" => settings.format = OutFormat::Webp,
                        "avif" => settings.format = OutFormat::Avif,
                        _ => {}
                    }
                    overrides = true;
                }
                continue;
            }
            "--suffix" => {
                if let Some(v) = args.next() {
                    settings.suffix = clean_suffix(&v.to_string_lossy());
                    overrides = true;
                }
                continue;
            }
            "--jpeg-lossless" => {
                settings.jpeg_lossless = true;
                overrides = true;
                continue;
            }
            "--png-effort" => {
                if let Some(v) = args.next().and_then(|v| v.to_string_lossy().parse::<u32>().ok()) {
                    settings.png_effort = v.min(2) as u8;
                    overrides = true;
                }
                continue;
            }
            "--report" => {
                // 无窗口批处理由 main() 预先识别并处理，这里只吞掉参数值
                let _ = args.next();
                continue;
            }
            _ => {}
        }
        let path = PathBuf::from(arg);
        if path.is_dir() {
            scan.merge(collect_images(&path, &mut pending, 0));
        } else if is_supported(&path) {
            pending.push(path);
        }
    }
    let notice = scan.notice();
    Cli {
        pending,
        auto_start,
        notice,
        overrides,
    }
}

// ---------------------------------------------------------------- 小工具

fn size_mode_of(s: &Settings) -> SizeMode {
    match (s.resize_mode, s.px_mode) {
        (ResizeMode::Percent, _) => SizeMode::Percent,
        (ResizeMode::LongEdge, _) => SizeMode::LongEdge,
        (ResizeMode::Pixels, PxMode::Width) => SizeMode::Width,
        (ResizeMode::Pixels, PxMode::Height) => SizeMode::Height,
        (ResizeMode::Pixels, PxMode::Contain) => SizeMode::Exact,
        (ResizeMode::Pixels, PxMode::Exact) => SizeMode::Exact,
    }
}

fn apply_size_mode(s: &mut Settings, m: SizeMode) {
    match m {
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
            if s.px_mode != PxMode::Contain {
                s.px_mode = PxMode::Exact;
            }
        }
    }
}

/// 统计队列在给定尺寸设置下的结果：会缩放的、已经是目标尺寸的、因不放大而保持的
fn resize_stats(items: &[QueueItem], s: &Settings) -> (usize, usize, usize) {
    let (mut scaled, mut same, mut kept) = (0, 0, 0);
    for item in items.iter().filter(|i| i.checked) {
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

fn rgb_u32(c: Color) -> u32 {
    let r = (c.r.clamp(0.0, 1.0) * 255.0).round() as u32;
    let g = (c.g.clamp(0.0, 1.0) * 255.0).round() as u32;
    let b = (c.b.clamp(0.0, 1.0) * 255.0).round() as u32;
    ((r & 0xFF) << 16) | ((g & 0xFF) << 8) | (b & 0xFF)
}

/// 自绘「排序与筛选」图标（对齐 egui 版）：左半边向下箭头，右半边三条由长到短的横线。
/// 按 cpui-icons 的规格画（24×24 网格、2 单位描边、圆头圆角），光栅化到 64px 做抗锯齿。
fn sort_filter_bitmap(color: Color) -> Option<Bitmap> {
    const N: u32 = 64;
    const GRID: f32 = 24.0;
    let s = N as f32 / GRID;
    // 坐标取自 egui 版的 16 网格，放大 1.8 倍居中到 cpui-icons 的 24 网格（在按钮小图标位里更饱满）
    let unit = |x: f32| (x - 8.0) * 1.8 + 12.0;
    let segs: [((f32, f32), (f32, f32)); 6] = [
        // 左：向下箭头（竖杆 + 箭头两翼）
        ((unit(4.2), unit(3.2)), (unit(4.2), unit(11.2))),
        ((unit(2.2), unit(9.2)), (unit(4.2), unit(12.4))),
        ((unit(4.2), unit(12.4)), (unit(6.2), unit(9.2))),
        // 右：三条由长到短的横线
        ((unit(8.0), unit(4.2)), (unit(14.0), unit(4.2))),
        ((unit(8.0), unit(8.0)), (unit(12.4), unit(8.0))),
        ((unit(8.0), unit(11.8)), (unit(10.8), unit(11.8))),
    ];
    let half = 1.15; // 描边约 2.3 单位 → 小尺寸下更清楚
    let (cr, cg, cb) = (
        (color.r.clamp(0.0, 1.0) * 255.0).round() as u8,
        (color.g.clamp(0.0, 1.0) * 255.0).round() as u8,
        (color.b.clamp(0.0, 1.0) * 255.0).round() as u8,
    );
    let mut px = vec![0u8; (N * N * 4) as usize];
    for y in 0..N {
        for x in 0..N {
            let fx = (x as f32 + 0.5) / s;
            let fy = (y as f32 + 0.5) / s;
            let mut best = f32::MAX;
            for &((ax, ay), (bx, by)) in &segs {
                let (dx, dy) = (bx - ax, by - ay);
                let len2 = dx * dx + dy * dy;
                let t = if len2 > 0.0 {
                    (((fx - ax) * dx + (fy - ay) * dy) / len2).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let (qx, qy) = (ax + dx * t, ay + dy * t);
                let d = ((fx - qx).powi(2) + (fy - qy).powi(2)).sqrt();
                if d < best {
                    best = d;
                }
            }
            let cov = (((half - best) * s) + 0.5).clamp(0.0, 1.0);
            if cov > 0.0 {
                let i = ((y * N + x) * 4) as usize;
                px[i] = cr;
                px[i + 1] = cg;
                px[i + 2] = cb;
                px[i + 3] = (cov * 255.0).round() as u8;
            }
        }
    }
    Bitmap::from_rgba(N, N, px)
}

fn decode_icon() -> Option<Bitmap> {
    const PNG: &[u8] = include_bytes!("../assets/icon.png");
    let img = image::load_from_memory(PNG).ok()?.to_rgba8();
    let (w, h) = (img.width(), img.height());
    Bitmap::from_rgba(w, h, img.into_raw())
}

fn is_same_dir(s: &str) -> bool {
    let d = s.trim();
    d.is_empty() || d == OUT_SAME_DIR
}

fn format_desc(f: OutFormat) -> &'static str {
    match f {
        OutFormat::Keep => t("跟随原图格式：JPEG 仍是 JPEG，PNG 仍是 PNG"),
        OutFormat::Jpeg => t("JPEG 体积小、兼容性最好，适合照片"),
        OutFormat::Png => t("PNG 无损 + 透明通道，适合图标、截图"),
        OutFormat::Webp => t("WebP 比 JPEG 小 25%~35%，现代软件都支持"),
        OutFormat::Avif => t("AVIF 体积最小（比 JPEG 小一半左右），编码较慢，现代浏览器/系统相册支持"),
    }
}

/// 影响画面结果的参数指纹：只用于判断「磁盘上那份输出是否还代表当前设置」。
fn settings_rev(s: &Settings) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (s.mode as u8, s.target_kb, s.format as u8, s.quality).hash(&mut h);
    (
        s.resize_on,
        s.resize_mode as u8,
        s.px_mode as u8,
        s.width,
        s.height,
        s.percent,
        s.long_edge,
        s.no_upscale,
        s.sharpen,
    )
        .hash(&mut h);
    (
        s.keep_exif,
        s.jpeg_lossless,
        s.png_effort,
        s.wm_on,
        s.wm_only,
        s.wm_kind,
        s.wm_size,
        s.wm_opacity,
        s.wm_pos,
        s.wm_margin,
        s.wm_tile,
        s.wm_gap,
    )
        .hash(&mut h);
    (s.wm_img_scale, s.wm_color, s.wm_angle).hash(&mut h);
    s.wm_text.hash(&mut h);
    s.wm_font.hash(&mut h);
    s.wm_image.hash(&mut h);
    h.finish()
}

/// 节省比例转文案：正数表示变小（-40%），负数表示反而变大（+5%）
fn ratio_text(ratio: f32) -> String {
    let pct = ratio * 100.0;
    if pct >= 0.0 {
        format!("-{pct:.0}%")
    } else {
        format!("+{:.0}%", -pct)
    }
}

/// 队列规模 → {index} 的位数：最少 2 位；<100 → 2 位，≥100 → 3 位，≥1000 → 4 位…
fn digits_for(n: usize) -> usize {
    let mut d = 2;
    let mut cap = 100usize;
    while n >= cap && d < 8 {
        d += 1;
        cap *= 10;
    }
    d
}

/// 模板示例用到的各占位符替换值（不含 {name}）
fn sample_parts(
    s: &Settings,
    item: Option<&QueueItem>,
    count: usize,
) -> (String, String, String, String, String, String, String) {
    let stem = item
        .map(|i| {
            i.name
                .rsplit_once('.')
                .map(|(a, _)| a.to_string())
                .unwrap_or_else(|| i.name.clone())
        })
        .unwrap_or_else(|| String::from("corpus-001"));
    let folder = item
        .and_then(|i| i.path.as_ref())
        .and_then(|p| p.parent())
        .and_then(|p| p.file_name())
        .map(|x| x.to_string_lossy().to_string())
        .unwrap_or_else(|| String::from("pics"));
    let (w, h) = item.and_then(|i| i.dims).unwrap_or((1920, 1080));
    let index = format!("{:0width$}", 1usize, width = digits_for(count.max(1)));
    (
        stem,
        folder,
        index,
        String::from("20241214"),
        w.to_string(),
        h.to_string(),
        clean_suffix(&s.suffix),
    )
}

fn sanitize_name(out: &str) -> String {
    let cleaned: String = out
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            c => c,
        })
        .collect();
    cleaned.trim().trim_matches('.').to_string()
}

/// 模板示例：用当前选中图（没有就用占位值）算出「实际会生成的文件名」
#[allow(dead_code)]
fn sample_name(s: &Settings, item: Option<&QueueItem>, count: usize) -> String {
    let (stem, folder, index, date, w, h, suffix) = sample_parts(s, item, count);
    let mut out = s.name_template.clone();
    out = out.replace("{name}", &stem);
    out = out.replace("{suffix}", &suffix);
    out = out.replace("{index}", &index);
    out = out.replace("{date}", &date);
    out = out.replace("{width}", &w);
    out = out.replace("{height}", &h);
    out = out.replace("{foldername}", &folder);
    let cleaned = sanitize_name(&out);
    if cleaned.is_empty() {
        stem
    } else {
        format!("{cleaned}{}", ext_for_sample(s))
    }
}

/// 模板示例（长文件名时优先截断 {name}，让模板里的后缀 / 序号等始终可见）：
/// 总长不超过 `max_chars`（含扩展名）；非 {name} 部分原样保留，只压缩原名。
fn sample_name_elided(
    s: &Settings,
    item: Option<&QueueItem>,
    count: usize,
    max_chars: usize,
) -> String {
    let (stem, folder, index, date, w, h, suffix) = sample_parts(s, item, count);
    let ext = ext_for_sample(s);
    let mut rest = s.name_template.clone();
    rest = rest.replace("{suffix}", &suffix);
    rest = rest.replace("{index}", &index);
    rest = rest.replace("{date}", &date);
    rest = rest.replace("{width}", &w);
    rest = rest.replace("{height}", &h);
    rest = rest.replace("{foldername}", &folder);
    let rest_len = rest.replace("{name}", "").chars().count();
    let budget = max_chars.saturating_sub(rest_len + ext.chars().count());
    let stem_shown = if stem.chars().count() <= budget {
        stem.clone()
    } else if budget <= 1 {
        String::from("…")
    } else {
        let head: String = stem.chars().take(budget - 1).collect();
        format!("{head}…")
    };
    let out = rest.replace("{name}", &stem_shown);
    let cleaned = sanitize_name(&out);
    if cleaned.is_empty() {
        stem_shown
    } else {
        format!("{cleaned}{ext}")
    }
}

fn ext_for_sample(s: &Settings) -> &'static str {
    match s.format {
        OutFormat::Jpeg => ".jpg",
        OutFormat::Png => ".png",
        OutFormat::Webp => ".webp",
        OutFormat::Avif => ".avif",
        _ => ".jpg",
    }
}

fn is_supported(path: &Path) -> bool {
    matches!(
        path.extension()
            .map(|e| e.to_string_lossy().to_lowercase())
            .unwrap_or_default()
            .as_str(),
        "jpg" | "jpeg" | "jpe" | "jfif" | "png" | "webp" | "gif" | "bmp" | "tif" | "tiff" | "ico"
    )
}

const SCAN_MAX_FILES: usize = 500;
const SCAN_MAX_DEPTH: usize = 4;

#[derive(Default, Clone, Copy)]
struct ScanCut {
    count: bool,
    depth: bool,
}

impl ScanCut {
    fn merge(&mut self, other: Self) {
        self.count |= other.count;
        self.depth |= other.depth;
    }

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
            if out.len() >= SCAN_MAX_FILES {
                cut.count = true;
                return cut;
            }
            out.push(path);
        }
    }
    cut
}

/// 用系统默认浏览器打开外部链接（关于页的作者主页 / 仓库地址）
fn open_url(url: &str) {
    #[cfg(target_os = "windows")]
    {
        use windows_sys::Win32::UI::Shell::ShellExecuteW;
        let verb: Vec<u16> = "open\0".encode_utf16().collect();
        let file: Vec<u16> = url.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                verb.as_ptr(),
                file.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                1,
            );
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = url;
    }
}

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

/// 界面字体：选过系统字体族就把它排在内置字体前面；汉字字形按界面语言选（简 / 繁 / 英）
fn build_fonts(store: &persist::Store) -> FontSet {
    let mut fonts = FontSet::default();
    let name = store.font.trim();
    if !name.is_empty() {
        fonts.ui.insert(0, FontSpec::Name(name.to_string()));
    }
    let lang = store.lang.resolve(i18n::system_lang());
    fonts.cjk_language = Some(String::from(match lang {
        Lang::ZhTw => "zh-TW",
        Lang::En => "en",
        _ => "zh-CN",
    }));
    fonts
}

/// 强调色上的文字 / 圆点颜色：按感知亮度二选一（亮底黑字、暗底白字）。
/// 不用 CPUI 的 WCAG 对比度判定：中等亮度的品牌蓝 / 紫 / 绿按它都会选黑，观感发闷。
fn accent_fg(c: Color) -> Color {
    let yiq = 0.299 * c.r + 0.587 * c.g + 0.114 * c.b;
    if yiq > 0.60 {
        Color::hex(0x000000)
    } else {
        Color::hex(0xffffff)
    }
}

/// 相对亮度（WCAG 2.x），用于判断前景/背景对比够不够。
pub(crate) fn rel_lum(c: Color) -> f32 {
    let ch = |v: f32| {
        let v = v.clamp(0.0, 1.0);
        if v <= 0.03928 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * ch(c.r) + 0.7152 * ch(c.g) + 0.0722 * ch(c.b)
}

/// 两色对比度（1～21）。
pub(crate) fn contrast_ratio(a: Color, b: Color) -> f32 {
    let (la, lb) = (rel_lum(a), rel_lum(b));
    let (hi, lo) = if la > lb { (la, lb) } else { (lb, la) };
    (hi + 0.05) / (lo + 0.05)
}

/// 固定底色上的墨色：白字够用（≥3:1）就用白，否则选对比更高的黑/白。
fn ink_on(bg: Color) -> Color {
    let (w, k) = (Color::hex(0xffffff), Color::hex(0x000000));
    if contrast_ratio(w, bg) >= 3.0 || contrast_ratio(w, bg) >= contrast_ratio(k, bg) {
        w
    } else {
        k
    }
}

/// 深色主题底子：CPUI `Theme::dark()` 的 `muted`（#27272a）与 `surface`（#1f1f23）几乎同色，
/// 而 Slider 未填充轨道用的正是 `muted` → 深色下滑条几乎看不见。这里抬亮 `muted` 让轨道可见。
fn dark_theme() -> Theme {
    let mut th = Theme::dark();
    th.muted = Color::hex(0x40404a);
    // 开关圆点默认关闭态纯白（switch_thumb_off）、开启态用 accent_foreground：
    // 深色下两种状态都统一用黑色圆点（浅色主题保持默认白点），白点在深色轨道里太扎眼
    th.switch_thumb_off = Color::hex(0x000000);
    th
}

/// 用户自选强调色在深色底上太暗时（如深蓝 / 深紫），沿「向白混」提亮到至少 3:1，
/// 否则主按钮、开关轨道、滑条已填充段都会融进深色背景。够亮就原样返回。
fn accent_for_dark(c: Color) -> Color {
    let bg = dark_theme().surface;
    if contrast_ratio(c, bg) >= 3.0 {
        return c;
    }
    let white = Color::hex(0xffffff);
    for i in 1..=25 {
        let m = c.mix(white, (i as f32 * 0.04).min(1.0));
        if contrast_ratio(m, bg) >= 3.0 {
            return m;
        }
    }
    white
}

/// 浅色底上太亮的强调色（如亮黄）同样压暗一点，保证按钮边界与滑块填充看得见。
fn accent_for_light(c: Color) -> Color {
    let bg = Theme::light().surface;
    if contrast_ratio(c, bg) >= 2.2 {
        return c;
    }
    let black = Color::hex(0x000000);
    for i in 1..=25 {
        let m = c.mix(black, (i as f32 * 0.04).min(1.0));
        if contrast_ratio(m, bg) >= 2.2 {
            return m;
        }
    }
    black
}

fn caption_button(ui: &mut Ui<'_>, icon: IconName, tip: &str, is_close: bool) -> bool {
    let th = ui.theme();
    let dark = th.is_dark();
    let hovered = ui.local(("cap_hover", tip), || false);
    let (hover_bg, active_bg) = if is_close {
        (Color::hex(0xC42B1C), Color::hex(0xB22A1F))
    } else if dark {
        (
            Color::hex(0xFFFFFF).alpha(0.10),
            Color::hex(0xFFFFFF).alpha(0.06),
        )
    } else {
        (
            Color::hex(0x000000).alpha(0.06),
            Color::hex(0x000000).alpha(0.10),
        )
    };
    let fg = if is_close && hovered {
        Color::hex(0xFFFFFF)
    } else {
        th.foreground
    };
    let style = Style::row()
        .size(CAPTION_W, CAPTION_H)
        .center()
        .bg(Color::hex(0x000000).alpha(0.0));
    let ((), resp) = ui
        .container(style)
        .hover(move |s| s.bg(hover_bg))
        .active(move |s| s.bg(active_bg))
        .children_with_response(|ui| {
            ui.icon(icon).size(13).text_color(fg);
        });
    ui.local_mut(("cap_hover", tip), || false, |h| *h = resp.hovered());
    if resp.hovered() {
        ui.set_cursor(CursorIcon::Default);
    }
    resp.clicked()
}

// ---------------------------------------------------------------- 无窗口批处理（基准/对比脚本用）

/// 扫描命令行里的 `--report <path>`：出现即进入无窗口批处理模式，不建窗口、不读写用户配置。
fn report_arg() -> Option<PathBuf> {
    let mut args = std::env::args_os().skip(1);
    while let Some(a) = args.next() {
        if a.to_string_lossy() == "--report" {
            return args.next().map(PathBuf::from);
        }
    }
    None
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

fn run_headless(pending: &[PathBuf], settings: &Settings, report: &Path) {
    let mut text = String::new();
    for (i, src) in pending.iter().enumerate() {
        let src_bytes = std::fs::metadata(src).map(|m| m.len()).unwrap_or(0);
        let res = encode::run_at(src, settings, i + 1);
        let line = match res {
            Ok(o) => {
                let note = match &o.note {
                    Some(n) => format!("\"{}\"", json_escape(n)),
                    None => String::from("null"),
                };
                let colors = match o.colors {
                    Some(c) => c.to_string(),
                    None => String::from("null"),
                };
                format!(
                    "{{\"ok\":true,\"src\":\"{}\",\"out\":\"{}\",\"src_bytes\":{},\"out_bytes\":{},\"out_dims\":[{},{}],\"quality\":{},\"colors\":{},\"ms\":{},\"skipped\":{},\"kept\":{},\"note\":{}}}",
                    json_escape(&src.display().to_string()),
                    json_escape(&o.out_path.display().to_string()),
                    src_bytes,
                    o.out_size,
                    o.out_dims.0,
                    o.out_dims.1,
                    o.quality,
                    colors,
                    o.ms,
                    o.skipped,
                    o.kept,
                    note
                )
            }
            Err(e) => format!(
                "{{\"ok\":false,\"src\":\"{}\",\"src_bytes\":{},\"error\":\"{}\"}}",
                json_escape(&src.display().to_string()),
                src_bytes,
                json_escape(&e)
            ),
        };
        text.push_str(&line);
        text.push('\n');
    }
    if let Some(dir) = report.parent() {
        if !dir.as_os_str().is_empty() {
            let _ = std::fs::create_dir_all(dir);
        }
    }
    let _ = std::fs::write(report, text);
}

fn main() -> Result<(), cpui::Error> {
    // 基准/对比脚本：`--report <out.jsonl>` 走无窗口批处理，直接编码完退出
    if let Some(report) = report_arg() {
        let mut settings = Settings::default();
        let cli = parse_cli(&mut settings);
        run_headless(&cli.pending, &settings, &report);
        return Ok(());
    }
    let bench = bench::Bench::from_env();
    if bench.is_none() && !focus_existing_instance() {
        return Ok(());
    }
    let store = if bench.is_some() {
        persist::Store::default()
    } else {
        persist::load()
    };
    let icon = decode_icon();
    let mut options = Options::new("SpryPic")
        .size(1320.0, 820.0)
        .min_size(1040.0, 640.0)
        .decorations(false)
        .fonts(build_fonts(&store));
    match (store.win_pos, store.win_size) {
        (Some((x, y)), Some((w, h))) => {
            options = options.position(x, y).size(w.max(1040.0), h.max(640.0));
        }
        _ => {
            options = options.centered();
        }
    }
    if store.win_max {
        options = options.maximized(true);
    }
    if let Some(i) = &icon {
        options = options.icon(i.clone());
    }
    cpui::run(options, SpryApp::new(icon, store, bench))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restart_button_only_when_checked_has_results_or_batch_finished() {
        // 勾选的都已处理完 → 重新压缩
        assert!(is_restart_ready(Phase::Done, true, false));
        // 收尾后勾选里只有新的待处理（旧的完成项未勾选）→ 初始文案
        assert!(!is_restart_ready(Phase::Done, false, true));
        // 收尾后没有任何待处理（例如全是失败可重试）→ 重新压缩
        assert!(is_restart_ready(Phase::Done, false, false));
        // 运行 / 暂停中不显示
        assert!(!is_restart_ready(Phase::Running, true, false));
        assert!(!is_restart_ready(Phase::Paused, true, false));
        // 空闲未跑过 → 初始文案
        assert!(!is_restart_ready(Phase::Idle, false, true));
    }

    #[test]
    fn locked_size_links_other_side_by_selected_image_ratio() {
        // 3840×2160（16:9）：宽 1580 → 高 889；高 1080 → 宽 1920
        assert_eq!(linked_height(1580, 3840, 2160), 889);
        assert_eq!(linked_width(1080, 3840, 2160), 1920);
        // 4:3 竖图 3000×4000：宽 900 → 高 1200
        assert_eq!(linked_height(900, 3000, 4000), 1200);
        // 范围夹在输入框 16..=20000
        assert_eq!(linked_height(20000, 3000, 4000), 20000);
        assert_eq!(linked_width(10, 3000, 4000), 16);
    }

    #[test]
    fn index_digits_scale_with_checked_count() {
        assert_eq!(digits_for(0), 2);
        assert_eq!(digits_for(9), 2);
        assert_eq!(digits_for(99), 2);
        assert_eq!(digits_for(100), 3);
        assert_eq!(digits_for(999), 3);
        assert_eq!(digits_for(1000), 4);
        assert_eq!(digits_for(10000), 5);
    }

    #[test]
    fn sample_elides_name_first() {
        let mut s = Settings::default();
        s.name_template = String::from("{name}{suffix}");
        s.suffix = String::from("_min");
        let long = format!("{}.jpg", "a".repeat(80));
        let item = QueueItem::new(long, None, 100);
        let shown = sample_name_elided(&s, Some(&item), 5, 34);
        assert!(shown.chars().count() <= 34, "too long: {shown}");
        assert!(
            shown.ends_with("…_min.jpg"),
            "template tail should stay visible: {shown}"
        );

        // {index} 位数跟着勾选数量走：120 张 → 3 位
        let mut s2 = Settings::default();
        s2.name_template = String::from("{name}_{index}");
        let item2 = QueueItem::new(String::from("cat.jpg"), None, 100);
        let shown2 = sample_name_elided(&s2, Some(&item2), 120, 34);
        assert!(shown2.starts_with("cat_001"), "unexpected: {shown2}");
    }

    #[test]
    fn accent_foreground_picks_readable_ink() {
        let white = Color::hex(0xffffff);
        let black = Color::hex(0x000000);
        // 色板 6 个主色都是「深底」，用白字 / 白点
        for v in ACCENT_SWATCHES {
            assert_eq!(accent_fg(Color::hex(v)), white, "swatch {v:#08x}");
        }
        // 浅色（亮黄 / 浅绿 / 浅蓝）用黑字
        for v in [0xFFD400u32, 0xFDE047, 0x86EFAC, 0x93C5FD] {
            assert_eq!(accent_fg(Color::hex(v)), black, "light {v:#08x}");
        }
    }

    /// 深色模式下开关圆点 / 主按钮文字统一黑色，浅色模式仍按感知亮度选白/黑
    #[test]
    fn dark_theme_accent_ink_is_black() {
        let black = Color::hex(0x000000);
        let white = Color::hex(0xffffff);
        // 复刻 sync_appearance 的深色构造（with_accent 之后显式覆盖前景为黑）
        for v in ACCENT_SWATCHES {
            let mut dark = dark_theme().with_accent(accent_for_dark(Color::hex(v)));
            dark.accent_foreground = black;
            assert_eq!(dark.accent_foreground, black, "swatch {v:#08x}");
            // 背景（胶囊轨道）必须亮到黑点/黑字看得清
            assert!(contrast_ratio(dark.accent, black) >= 4.0, "swatch {v:#08x} 黑字对比不足");
        }
        let mut default_dark = dark_theme();
        default_dark.accent_foreground = black;
        assert!(contrast_ratio(default_dark.accent, black) >= 4.0);
        // 关闭态圆点统一黑色，且与关闭轨道（border_strong）分得清；浅色主题保持默认白
        assert_eq!(dark_theme().switch_thumb_off, black, "深色关闭态圆点应为黑色");
        assert!(contrast_ratio(dark_theme().switch_thumb_off, dark_theme().border_strong) >= 2.0);
        assert_eq!(Theme::light().switch_thumb_off, white);
        // 浅色主题不变：预设色仍是白字
        let light = Theme::light().with_accent(accent_for_light(Color::hex(0x2F6BFF)));
        assert_eq!(accent_fg(light.accent), white);
    }

    /// 深色模式下：过暗的强调色要提亮到看得见、预设色保持原样、亮色压暗不会误伤
    #[test]
    fn dark_accent_is_lifted_before_use() {
        let surface = dark_theme().surface;
        // 深海军蓝在深色底上几乎隐身 → 提亮后对比度 ≥ 3:1，色相不变（仍然偏蓝）
        let navy = Color::hex(0x1E3A8A);
        assert!(contrast_ratio(navy, surface) < 2.2);
        let lifted = accent_for_dark(navy);
        assert!(contrast_ratio(lifted, surface) >= 3.0, "lifted={lifted:?}");
        assert!(lifted.b > lifted.r, "提亮后仍应是蓝色");
        // 饱和预设色本身够亮，原样返回
        for v in ACCENT_SWATCHES {
            assert_eq!(accent_for_dark(Color::hex(v)), Color::hex(v), "swatch {v:#08x}");
        }
        // 浅色模式下亮黄会被压暗到看得见；正常色不动
        assert!(contrast_ratio(accent_for_light(Color::hex(0xFDE047)), Theme::light().surface) >= 2.2);
        assert_eq!(accent_for_light(Color::hex(0x2F6BFF)), Color::hex(0x2F6BFF));
    }

    /// CPUI 深色主题的 muted 与 surface 近似同色，滑条轨道看不见；我们的深色主题要拉开差距
    #[test]
    fn dark_slider_track_is_visible() {
        let th = dark_theme();
        assert!(
            contrast_ratio(th.muted, th.surface) >= 1.4,
            "Slider 轨道用的 muted 对比度只有 {:.2}",
            contrast_ratio(th.muted, th.surface)
        );
        assert!(contrast_ratio(th.muted, Theme::dark().surface) > contrast_ratio(Theme::dark().muted, Theme::dark().surface));
    }

    /// 固定底色的角标墨色：白底黑字；深色成功绿配黑字（白字对比不足 3:1）
    #[test]
    fn corner_tag_ink_stays_readable_in_dark() {
        let white = Color::hex(0xffffff);
        let black = Color::hex(0x000000);
        assert_eq!(ink_on(white), black);
        assert_eq!(ink_on(Theme::light().success), white, "浅色成功绿保留白字");
        assert_eq!(ink_on(Theme::dark().success), black, "深色成功绿改黑字");
    }
}
