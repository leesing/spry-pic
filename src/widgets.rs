//! 自绘小部件：主按钮、幽灵按钮、标签胶囊、分段控件、对比视图、进度条。
//!
//! 全部用 painter 手绘，不依赖 Frame 的边距/圆角 API，
//! 这样 egui 升级时不容易编译失败。

use eframe::egui::{
    self, Align, Align2, Color32, CursorIcon, Layout, Pos2, Rect, Response, Sense, Stroke,
    StrokeKind, TextureHandle, Ui, Vec2,
};

// ---------------- 控件尺寸令牌（见 docs/UI-SPEC.md）----------------
const H_CONTROL: f32 = 32.0;
const H_CONTROL_SM: f32 = 28.0;
pub const SP1: f32 = 4.0;
pub const SP2: f32 = 8.0;
pub const SP3: f32 = 12.0;
pub const SP4: f32 = 16.0;
pub const R_SM: f32 = 6.0;
pub const R_MD: f32 = 8.0;
pub const R_LG: f32 = 12.0;

use crate::i18n::{t, tf};
use crate::icons::Icon;
use crate::theme::{self, Palette};

pub const RADIUS: f32 = 8.0;

/// 居中画一行文字：字号取整、落点对齐整像素，不然边缘会被重采样糊掉
fn centered_text(ui: &Ui, rect: Rect, galley: &std::sync::Arc<egui::Galley>, fallback: Color32) {
    let pos = Pos2::new(
        rect.center().x - galley.size().x / 2.0,
        rect.center().y - galley.size().y / 2.0,
    );
    ui.painter()
        .galley(crate::theme::snap(ui.ctx(), pos), galley.clone(), fallback);
}

/// 图标 + 文字整体居中。
///
/// 分开画的话图标和文字各按各的居中，挤在一起还不对称：
/// 先量出文字宽度，再把「图标 + 间距 + 文字」当成一整块摆到正中间。
fn icon_text(
    ui: &Ui,
    rect: Rect,
    icon: Option<Icon>,
    galley: &std::sync::Arc<egui::Galley>,
    icon_size: f32,
    gap: f32,
    fg: Color32,
    dy: f32,
) {
    icon_text_off(ui, rect, icon, galley, icon_size, gap, fg, dy, 0.0)
}

/// 同上，但图标可以再单独上下偏移：不同字形的光学中心不一样
#[allow(clippy::too_many_arguments)]
fn icon_text_off(
    ui: &Ui,
    rect: Rect,
    icon: Option<Icon>,
    galley: &std::sync::Arc<egui::Galley>,
    icon_size: f32,
    gap: f32,
    fg: Color32,
    dy: f32,
    icon_dy: f32,
) {
    let icon_w = if icon.is_some() { icon_size + gap } else { 0.0 };
    let total = icon_w + galley.size().x;
    let x0 = rect.center().x - total / 2.0;
    let cy = rect.center().y + dy;
    if let Some(ic) = icon {
        ic.paint_centered(
            ui.painter(),
            Pos2::new(x0 + icon_size / 2.0, cy + icon_dy),
            icon_size,
            fg,
        );
    }
    let pos = Pos2::new(x0 + icon_w, cy - galley.size().y / 2.0);
    ui.painter()
        .galley(crate::theme::snap(ui.ctx(), pos), galley.clone(), fg);
}

/// 两色线性插值（theme::mix 不对外，这里单独留一份给动画和弹窗标题条用）
pub fn blend(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let f = |x: u8, y: u8| (x as f32 * (1.0 - t) + y as f32 * t).round() as u8;
    Color32::from_rgb(f(a.r(), b.r()), f(a.g(), b.g()), f(a.b(), b.b()))
}

pub fn primary_button(ui: &mut Ui, label: &str, width: f32, p: Palette, enabled: bool) -> Response {
    primary_button_icon(ui, label, None, width, p, enabled)
}

/// 主按钮（可带图标）：圆角矩形 + 一层很淡的投影，浮在状态栏上比纯色块有层级
pub fn primary_button_icon(
    ui: &mut Ui,
    label: &str,
    icon: Option<Icon>,
    width: f32,
    p: Palette,
    enabled: bool,
) -> Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, H_CONTROL), Sense::click());
    let bg = if !enabled {
        p.input_bg
    } else if resp.is_pointer_button_down_on() {
        p.accent.gamma_multiply(0.82)
    } else if resp.hovered() {
        p.accent.gamma_multiply(1.08)
    } else {
        p.accent
    };
    let fg = if enabled { Color32::WHITE } else { p.text_dim };
    if enabled {
        // 投影往下偏 2px、外扩 1px：浅色底上能看出按钮是"浮"着的
        ui.painter().rect_filled(
            rect.translate(Vec2::new(0.0, 2.0)).expand(1.0),
            RADIUS,
            Color32::from_black_alpha(if resp.hovered() { 32 } else { 20 }),
        );
    }
    ui.painter().rect_filled(rect, RADIUS, bg);
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_owned(), theme::bold_font(14.0), fg);
    icon_text(ui, rect, icon, &galley, 13.0, 7.0, fg, 0.0);
    if enabled && resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp
}

/// 描边按钮：和主按钮配对用（「打开输出目录」），白底 + 1px 边
pub fn outline_button(
    ui: &mut Ui,
    label: &str,
    icon: Option<Icon>,
    width: f32,
    p: Palette,
) -> Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, H_CONTROL), Sense::click());
    let bg = if resp.is_pointer_button_down_on() {
        p.active
    } else if resp.hovered() {
        p.hover
    } else {
        p.panel
    };
    ui.painter().rect_filled(rect, RADIUS, bg);
    ui.painter().rect_stroke(
        rect,
        RADIUS,
        Stroke::new(
            1.0,
            if resp.hovered() {
                p.text_dim
            } else {
                p.stroke
            },
        ),
        StrokeKind::Inside,
    );
    let fg = if resp.hovered() { p.text } else { p.text_dim };
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_owned(), theme::bold_font(14.0), fg);
    icon_text(ui, rect, icon, &galley, 14.0, 7.0, fg, 0.0);
    if resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    focus_ring(ui, &resp, rect, RADIUS, p);
    resp
}

/// 队列上方的「添加」按钮：淡强调色底 + 左侧加号，比幽灵按钮更显眼。
///
/// 加号用矢量图标而不是并进文字（"+ 加片"）：加号在字体里的粗细和位置
/// 跟字号走，和旁边两个按钮的图标对不齐。
pub fn add_button(ui: &mut Ui, label: &str, width: f32, p: Palette) -> Response {
    add_button_core(ui, label, Icon::Plus, width, p, true)
}

/// 白底添加按钮（深色主题下是深色底）：队列里的次要添加动作
pub fn add_button_plain(ui: &mut Ui, label: &str, width: f32, p: Palette) -> Response {
    add_button_core(ui, label, Icon::Plus, width, p, false)
}

/// 带自定义图标的添加按钮（添加文件夹用文件夹线稿图标）
pub fn add_button_icon(ui: &mut Ui, label: &str, icon: Icon, width: f32, p: Palette) -> Response {
    add_button_core(ui, label, icon, width, p, true)
}

fn add_button_core(
    ui: &mut Ui,
    label: &str,
    icon: Icon,
    width: f32,
    p: Palette,
    accent_style: bool,
) -> Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, H_CONTROL), Sense::click());
    let (bg, border, fg) = if accent_style {
        let bg = if resp.is_pointer_button_down_on() {
            p.accent.gamma_multiply(0.28)
        } else if resp.hovered() {
            p.accent.gamma_multiply(0.2)
        } else {
            p.accent.gamma_multiply(0.11)
        };
        (bg, p.accent.gamma_multiply(0.4), p.accent)
    } else {
        let bg = if resp.is_pointer_button_down_on() {
            p.active
        } else if resp.hovered() {
            p.hover
        } else {
            p.panel
        };
        let border = if resp.hovered() {
            p.accent.gamma_multiply(0.45)
        } else {
            p.stroke
        };
        (bg, border, p.text)
    };
    ui.painter().rect_filled(rect, RADIUS, bg);
    ui.painter()
        .rect_stroke(rect, RADIUS, Stroke::new(1.0, border), StrokeKind::Inside);

    let galley = ui
        .painter()
        .layout_no_wrap(label.to_owned(), theme::bold_font(14.0), fg);
    // 文字整体上移 1px；图标下移 2px 让光学中心对齐文字
    icon_text_off(ui, rect, Some(icon), &galley, 13.0, 6.0, fg, -1.0, 2.0);
    if resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    focus_ring(ui, &resp, rect, RADIUS, p);
    resp
}

/// 次要按钮：无底色，悬停才浮现
pub fn ghost_button(ui: &mut Ui, label: &str, width: f32, p: Palette) -> Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, 32.0), Sense::click());
    if resp.hovered() {
        ui.painter().rect_filled(rect, RADIUS, p.hover);
    }
    let fg = if resp.hovered() { p.text } else { p.text_dim };
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_owned(), theme::font(13.0), fg);
    centered_text(ui, rect, &galley, fg);
    if resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    resp
}

/// 文本胶囊（无图标）

/// 拉丁字体（不含中文面）：数字、尺寸、百分比这类内容用它更整齐
pub fn latin_font(size: f32) -> egui::FontId {
    egui::FontId::new(
        crate::theme::quantize_size(size),
        egui::FontFamily::Name("latin".into()),
    )
}


/// 胶囊标签（拉丁字体）：预览标题里的尺寸、分割百分比用它
pub fn chip_latin(ui: &mut Ui, text: &str, fg: Color32, bg: Color32) -> Response {
    let galley = ui.painter().layout_no_wrap(text.to_owned(), latin_font(12.0), fg);
    let size = Vec2::new(galley.size().x + 18.0, 22.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::hover());
    ui.painter().rect_filled(rect, 11.0, bg);
    centered_text(ui, rect, &galley, fg);
    resp
}

pub fn chip(ui: &mut Ui, text: &str, fg: Color32, bg: Color32) -> Response {
    badge(ui, None, text, fg, bg)
}

/// 徽章：全圆角胶囊，可以带一个矢量图标（✓ 完成 / ⚠ 失败）。
///
/// 胶囊半径取高度的一半（11），和分段控件、预设胶囊是同一套圆角语言：
/// 之前按 6px 圆角画，在一行里和胶囊按钮并排就像两个时代的东西。
pub fn badge(ui: &mut Ui, icon: Option<Icon>, text: &str, fg: Color32, bg: Color32) -> Response {
    // 格式徽标固定用内嵌的 Bookman Old Style Bold，和界面字体设置无关
    let face = egui::FontId::new(theme::quantize_size(13.0), egui::FontFamily::Name("bookman".into()));
    let galley = ui.painter().layout_no_wrap(text.to_owned(), face, fg);
    let icon_w = if icon.is_some() { 12.0 + 4.0 } else { 0.0 };
    let size = Vec2::new(galley.size().x + icon_w + 18.0, 22.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::hover());
    ui.painter().rect_filled(rect, 11.0, bg);
    icon_text(ui, rect, icon, &galley, 12.0, 4.0, fg, 0.0);
    resp
}

/// 图片格式徽章：每种格式一种色，扫一眼就知道这批图里混了几种格式

/// 状态圆点：纯图标，不带文字
/// 完成 = 绿色圆 + 对号；失败 = 红圆 + 感叹；跳过 = 橙圆 + 感叹；处理中 = 主色实心点；待处理 = 空心圆

/// 键盘焦点环：2px 主题色描边，画在控件外侧
pub fn focus_ring(ui: &Ui, resp: &Response, rect: Rect, radius: f32, p: Palette) {
    if resp.has_focus() {
        ui.painter().rect_stroke(
            rect.expand(1.5),
            radius,
            Stroke::new(2.0, p.accent.gamma_multiply(0.9)),
            StrokeKind::Outside,
        );
    }
}


/// 定高行容器：同一行里的标签、输入框、按钮都按中心线对齐。
/// 直接写 ui.horizontal 时 TextEdit / DragValue 内部有 margin，
/// 文字会比旁边的 label 低一两像素——这是面板里「文字不在一条线」的根因。
pub fn hrow(ui: &mut Ui, height: f32, add: impl FnOnce(&mut Ui)) {
    ui.allocate_ui_with_layout(
        egui::Vec2::new(ui.available_width(), height),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            add(ui);
        },
    );
}

/// 单行输入框：统一内边距 + 垂直居中，和同行标签对齐
pub fn line_edit(text: &mut String, width: f32) -> egui::TextEdit<'_> {
    egui::TextEdit::singleline(text)
        .desired_width(width)
        .vertical_align(egui::Align::Center)
        .margin(egui::Margin::symmetric(6, 5))
}


/// 下划线式选项卡：文字 + 激活时底下一道 2.5px 主题色横线。
/// 和胶囊式分段控件区分开，免得被当成普通参数。
pub fn tab_button(ui: &mut Ui, label: &str, active: bool, p: Palette) -> Response {
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_owned(), crate::theme::bold_font(14.0), if active { p.text } else { p.text_dim });
    let w = galley.size().x + 28.0;
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, 38.0), Sense::click());
    let fg = if active { p.text } else if resp.hovered() { p.text } else { p.text_dim };
    ui.painter().galley(
        Pos2::new(rect.left() + 14.0, rect.center().y - galley.size().y * 0.5),
        galley,
        fg,
    );
    let y = rect.bottom() - 3.0;
    if active {
        ui.painter().hline(
            rect.left() + 10.0..=rect.right() - 10.0,
            y,
            Stroke::new(2.5, p.accent),
        );
    } else if resp.hovered() {
        ui.painter().hline(
            rect.left() + 10.0..=rect.right() - 10.0,
            y,
            Stroke::new(2.0, p.accent.gamma_multiply(0.35)),
        );
    }
    if resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    resp
}

pub fn status_dot(ui: &mut Ui, fg: Color32, bg: Color32, icon: Option<Icon>) -> Response {
    let size = Vec2::splat(20.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::hover());
    let c = rect.center();
    // 外圈：淡底 + 同色描边，浅色/深色底上都立得住
    ui.painter().circle_filled(c, 9.5, bg);
    ui.painter()
        .circle_stroke(c, 9.5, Stroke::new(1.2, fg.gamma_multiply(0.85)));
    match icon {
        Some(ic) => {
            let r = Rect::from_center_size(c, Vec2::splat(11.0));
            ic.paint(ui.painter(), r, fg);
        }
        None => {
            ui.painter().circle_filled(c, 3.0, fg);
        }
    }
    resp
}


/// 输出格式的一句话说明（下拉框下面那行小字）
pub fn format_desc(f: crate::model::OutFormat) -> &'static str {
    use crate::model::OutFormat as F;
    match f {
        F::Keep => t("跟随原图格式：JPEG 仍是 JPEG，PNG 仍是 PNG"),
        F::Jpeg => t("JPEG 体积小、兼容性最好，适合照片"),
        F::Png => t("PNG 无损 + 透明通道，适合图标、截图"),
        F::Webp => t("WebP 比 JPEG 小 25%~35%，现代软件都支持"),
        F::Avif => t("AVIF 体积最小，目前还没接入编码器"),
    }
}


/// 定宽徽标：文字居中，宽度固定后同一列里的徽标边缘能对齐
pub fn badge_sized(
    ui: &mut Ui,
    text: &str,
    fg: Color32,
    bg: Color32,
    width: f32,
) -> Response {
    let size = Vec2::new(width, 22.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::hover());
    ui.painter().rect_filled(rect, 11.0, bg);
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_owned(), theme::font(12.0), fg);
    centered_text(ui, rect, &galley, fg);
    resp
}

/// 定宽格式徽标（Bookman 字面）
pub fn format_badge_sized(ui: &mut Ui, ext: &str, width: f32, p: Palette) -> Response {
    let (fg, bg) = format_colors(ext, p);
    let face = egui::FontId::new(
        theme::quantize_size(12.0),
        egui::FontFamily::Name("bookman".into()),
    );
    let size = Vec2::new(width, 22.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::hover());
    ui.painter().rect_filled(rect, 11.0, bg);
    let galley = ui
        .painter()
        .layout_no_wrap(ext.to_uppercase(), face, fg);
    centered_text(ui, rect, &galley, fg);
    resp
}

pub fn format_badge(ui: &mut Ui, ext: &str, p: Palette) -> Response {
    let (fg, bg) = format_colors(ext, p);
    badge(ui, None, &ext.to_uppercase(), fg, bg)
}

/// 格式 → (前景色, 淡底色)。底色是该色的低透明度版本，深浅主题下都能压住。
pub fn format_colors(ext: &str, p: Palette) -> (Color32, Color32) {
    let base = match ext.trim_start_matches('.').to_ascii_lowercase().as_str() {
        "jpg" | "jpeg" | "jpe" | "jfif" => Color32::from_rgb(0xC8, 0x7B, 0x1E),
        "png" => Color32::from_rgb(0x6E, 0x4F, 0xE8),
        "webp" => Color32::from_rgb(0x11, 0x8A, 0x63),
        "gif" => Color32::from_rgb(0xC2, 0x33, 0x39),
        "tif" | "tiff" => Color32::from_rgb(0x0B, 0x7E, 0xA0),
        "ico" | "bmp" => p.text_dim,
        _ => p.text_dim,
    };
    let fg = if p.bg.r() > 128 {
        base
    } else {
        // 深色底上同色系的字会发闷，提亮一档
        blend(base, Color32::WHITE, 0.22)
    };
    (fg, fg.gamma_multiply(if p.bg.r() > 128 { 0.15 } else { 0.2 }))
}

/// 小号预设胶囊：点一下直接把常用数值填进去
pub fn preset_sized(ui: &mut Ui, label: &str, active: bool, width: f32, p: Palette) -> Response {
    let galley = ui.painter().layout_no_wrap(
        label.to_owned(),
        theme::font(12.0),
        p.text_dim,
    );
    let size = Vec2::new(width.max(galley.size().x + 18.0).min(width), 26.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    let bg = if active {
        p.accent.gamma_multiply(0.14)
    } else if resp.hovered() {
        p.hover
    } else {
        p.input_bg
    };
    ui.painter().rect_filled(rect, RADIUS, bg);
    ui.painter().rect_stroke(
        rect,
        RADIUS,
        Stroke::new(
            1.0,
            if active {
                p.accent
            } else if resp.hovered() {
                p.stroke
            } else {
                p.stroke.gamma_multiply(0.85)
            },
        ),
        StrokeKind::Inside,
    );
    let fg = if active {
        p.accent
    } else if resp.hovered() {
        p.text
    } else {
        p.text_dim
    };
    let galley = ui.painter().layout_no_wrap(label.to_owned(), theme::font(12.0), fg);
    centered_text(ui, rect, &galley, fg);
    if resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    resp
}
pub fn preset(ui: &mut Ui, label: &str, active: bool, p: Palette) -> Response {
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_owned(), theme::font(12.0), p.text_dim);
    preset_sized(ui, label, active, galley.size().x + 18.0, p)
}


/// 分段控件：一条胶囊轨道 + 高亮当前项
pub fn segmented<T: PartialEq + Copy>(
    ui: &mut Ui,
    current: T,
    options: &[(T, &str)],
    p: Palette,
) -> Option<T> {
    let width = ui.available_width();
    segmented_sized(ui, current, options, width, 32.0, p)
}

/// 固定尺寸版本：塞进标题栏/一行里的时候用。
///
/// 高亮块会在选项之间**滑动**过去（`animate_value_with_time`）：切分段时
/// 眼睛能跟上"从哪一格滑到哪一格"，比瞬间跳过去少一次重新找位置。
pub fn segmented_sized<T: PartialEq + Copy>(
    ui: &mut Ui,
    current: T,
    options: &[(T, &str)],
    width: f32,
    height: f32,
    p: Palette,
) -> Option<T> {
    if options.is_empty() {
        return None;
    }
    let cell_w = width / options.len() as f32;
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, height), Sense::hover());
    let r = 8.0;
    ui.painter().rect_filled(rect, r, p.input_bg);
    ui.painter().rect_stroke(
        rect,
        r,
        Stroke::new(1.0, p.stroke),
        StrokeKind::Inside,
    );

    // 同屏可能有好几组分段控件（主题、语言、压缩方式…）：id 不能只靠标签文字/序号，
    // 否则两组首项都叫「跟随系统」时交互区与高亮动画 id 会撞车（点一组另一组跟着动）。
    // 用控件自身矩形的位置 + 选项数做 group，天然区分不同实例。
    let group = (rect.left().to_bits(), rect.top().to_bits(), options.len());
    let mut clicked = None;
    let mut cells = Vec::with_capacity(options.len());
    for (i, (val, label)) in options.iter().enumerate() {
        let cell = Rect::from_min_size(
            Pos2::new(rect.left() + i as f32 * cell_w, rect.top()),
            Vec2::new(cell_w, height),
        );
        let resp = ui.interact(cell, ui.scope_id().with(("seg-cell", group, i)), Sense::click());
        if resp.clicked() {
            clicked = Some(*val);
        }
        cells.push((cell, resp, *val, *label));
    }

    // 悬停：只在没选中的格子上浮一层浅底，不动选中态
    for (cell, resp, val, _) in &cells {
        if resp.hovered() && *val != current {
            ui.painter()
                .rect_filled(cell.shrink2(Vec2::new(2.0, 2.0)), r - 2.0, p.hover);
        }
    }

    if let Some(idx) = options.iter().position(|(v, _)| *v == current) {
        let id = ui.scope_id().with(("seg-highlight", group));
        let pos = ui
            .ctx()
            .animate_value_with_time(id, idx as f32, 0.14);
        let pill = Rect::from_min_size(
            Pos2::new(rect.left() + pos * cell_w + 2.0, rect.top() + 2.0),
            Vec2::new(cell_w - 4.0, height - 4.0),
        );
        ui.painter().rect_filled(pill, 6.0, p.panel);
        ui.painter().rect_stroke(
            pill,
            r - 2.0,
            Stroke::new(1.0, p.stroke),
            StrokeKind::Inside,
        );
    }

    for (cell, _, val, label) in &cells {
        let sel = *val == current;
        let fg = if sel { p.text } else { p.text_dim };
        let font = if sel {
            theme::bold_font(13.0)
        } else {
            theme::font(13.0)
        };
        let galley = ui.painter().layout_no_wrap((*label).to_owned(), font, fg);
        centered_text(ui, *cell, &galley, fg);
    }
    for (_, resp, _, _) in &cells {
        if resp.hovered() {
            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
            break;
        }
    }
    clicked
}

// ---------------------------------------------------------------- 标题栏

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum WinButton {
    Minimize,
    Maximize,
    Restore,
    Close,
}

/// 标题栏右上角的系统按钮，尺寸与画法对齐 Windows 原生：
/// 46×46（吃掉整个标题栏高度）、无圆角、图标 10×10、线宽 1px、
/// 悬停只有一层半透明底色（关闭是红底白叉）。
///
/// 高度必须和标题栏一致：之前做成 32 高、靠上摆，齿轮按中心摆，
/// 结果齿轮和三个按钮的图标不在一条水平线上。
pub fn window_button(ui: &mut Ui, kind: WinButton, p: Palette) -> Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(46.0, 46.0), Sense::click());
    let close = kind == WinButton::Close;
    let light = p.bg.r() > 128;
    // Windows 用的是叠加在标题栏上的半透明色，不是纯色块
    let tint = |a: u8| {
        if light {
            Color32::from_black_alpha(a)
        } else {
            Color32::from_white_alpha(a)
        }
    };

    if resp.is_pointer_button_down_on() {
        ui.painter().rect_filled(
            rect,
            0.0,
            if close {
                Color32::from_rgb(0xB0, 0x22, 0x18)
            } else {
                tint(0x1F)
            },
        );
    } else if resp.hovered() {
        ui.painter().rect_filled(
            rect,
            0.0,
            if close {
                Color32::from_rgb(0xC4, 0x2B, 0x1C)
            } else {
                tint(0x12)
            },
        );
    }

    let fg = if close && resp.hovered() {
        Color32::WHITE
    } else {
        p.text
    };
    let c = rect.center();
    let s = 5.0;
    let stroke = Stroke::new(1.0, fg);

    match kind {
        WinButton::Minimize => {
            ui.painter()
                .line_segment([Pos2::new(c.x - s, c.y), Pos2::new(c.x + s, c.y)], stroke);
        }
        WinButton::Maximize => {
            ui.painter().rect_stroke(
                Rect::from_center_size(c, Vec2::splat(s * 2.0)),
                0.0,
                stroke,
                StrokeKind::Middle,
            );
        }
        WinButton::Restore => {
            // 后框右上角露一小段，前框盖在上面——和系统还原图标一致
            let back = Rect::from_min_size(
                Pos2::new(c.x - s + 2.0, c.y - s),
                Vec2::new(s * 2.0 - 2.0, s * 2.0 - 2.0),
            );
            let front = Rect::from_min_size(
                Pos2::new(c.x - s, c.y - s + 2.0),
                Vec2::new(s * 2.0 - 2.0, s * 2.0 - 2.0),
            );
            ui.painter().line_segment(
                [back.left_top(), back.right_top()],
                stroke,
            );
            ui.painter()
                .line_segment([back.right_top(), back.right_bottom()], stroke);
            ui.painter().line_segment([back.right_bottom(), back.left_bottom()], stroke);
            ui.painter().rect_filled(front, 0.0, p.panel);
            ui.painter()
                .rect_stroke(front, 0.0, stroke, StrokeKind::Middle);
        }
        WinButton::Close => {
            for (a, b) in [
                (Pos2::new(c.x - s, c.y - s), Pos2::new(c.x + s, c.y + s)),
                (Pos2::new(c.x + s, c.y - s), Pos2::new(c.x - s, c.y + s)),
            ] {
                ui.painter().line_segment([a, b], stroke);
            }
        }
    }

    resp
}

/// 应用标志：圆角方块底 + 相框 + 上下两个向内的箭头（压缩）。
///
/// 图形在 64×64 网格上设计，`docs/logo.svg` 是同一份几何的矢量源，
/// 这里按比例手绘是为了让颜色跟着强调色走（SVG 文件本身没法动态换色）。
/// 应用 logo：直接用 assets/icon-256.png 贴图，和 exe 图标保证一致。
pub fn logo(ui: &egui::Ui, rect: Rect) {
    use std::sync::OnceLock;
    static TEX: OnceLock<egui::TextureHandle> = OnceLock::new();
    let tex = TEX.get_or_init(|| {
        const PNG: &[u8] = include_bytes!("../assets/icon-256.png");
        let img = image::load_from_memory(PNG).expect("icon asset failed to decode").to_rgba8();
        let (w, h) = (img.width(), img.height());
        let color =
            egui::ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &img);
        // 带 mipmap 的线性采样：26px 的标题栏图标从 256px 缩下来才不锯齿
        let opts = egui::TextureOptions {
            magnification: egui::TextureFilter::Linear,
            minification: egui::TextureFilter::Linear,
            wrap_mode: egui::TextureWrapMode::ClampToEdge,
            mipmap_mode: Some(egui::TextureFilter::Linear),
        };
        ui.ctx().load_texture("app-logo", color, opts)
    });
    let uv = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
    ui.painter().image(tex.id(), rect, uv, Color32::WHITE);
}
/// 标题栏上的图标按钮（关于）：和齿轮同一套悬停底色，图标用矢量库里现成的
pub fn icon_button(
    ui: &mut Ui,
    id: &str,
    center: Pos2,
    size: f32,
    icon: Icon,
    active: bool,
    p: Palette,
) -> Response {
    let rect = Rect::from_center_size(center, Vec2::splat(size));
    let resp = ui.interact(rect, ui.scope_id().with(id), Sense::click());
    if resp.hovered() || active {
        ui.painter().rect_filled(
            rect,
            RADIUS,
            if active { p.active } else { p.hover },
        );
    }
    let fg = if resp.hovered() || active {
        p.text
    } else {
        p.text_dim
    };
    icon.paint_centered(
        ui.painter(),
        crate::theme::snap(ui.ctx(), rect.center()),
        size * 0.52,
        fg,
    );
    if resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    resp
}

/// 齿轮按钮（打开设置页）。`active` 时底色常亮，表示设置页正开着。
///
/// 早些时候是「一圈放射状短线 + 空心圆」，八根短线从圆心散出去，
/// 看着就是个太阳——被误认成深浅色切换。现在改成宽底梯形齿 + 厚轮缘 + 中孔，
/// 小尺寸下也认得出是齿轮。
pub fn gear_button(ui: &mut Ui, center: Pos2, size: f32, active: bool, p: Palette) -> Response {
    let rect = Rect::from_center_size(center, Vec2::splat(size));
    let resp = ui.interact(rect, ui.scope_id().with("gear"), Sense::click());
    if resp.hovered() || active {
        ui.painter().rect_filled(
            rect,
            RADIUS,
            if active { p.active } else { p.hover },
        );
    }
    let c = crate::theme::snap(ui.ctx(), rect.center());
    let fg = if resp.hovered() || active {
        p.text
    } else {
        p.text_dim
    };

    const TEETH: usize = 8;
    let pt = |ang: f32, r: f32| Pos2::new(c.x + ang.cos() * r, c.y + ang.sin() * r);
    let mut shapes = Vec::with_capacity(TEETH + 1);
    for i in 0..TEETH {
        let a = std::f32::consts::TAU * i as f32 / TEETH as f32;
        // 齿根宽、齿顶窄的梯形，和真正的齿轮一个形状；齿要够长够宽，
        // 只有 1px 的话 8 颗齿会和轮缘连成一圈，看着就是个圆环
        shapes.push(egui::Shape::convex_polygon(
            vec![
                pt(a - 0.33, 5.6),
                pt(a - 0.22, 8.6),
                pt(a + 0.22, 8.6),
                pt(a + 0.33, 5.6),
            ],
            fg,
            Stroke::NONE,
        ));
    }
    ui.painter().extend(shapes);
    // 轮缘（外沿 6.1 接上齿根）+ 中孔（内沿 3.9 留空）
    ui.painter().circle_stroke(c, 5.0, Stroke::new(2.2, fg));
    if resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    resp
}

/// 「自定义颜色」入口：实色彩虹圆环，点开是自己的取色面板。
///
/// 不用 egui 自带的 `color_edit_button_srgb`：它弹出来是「U8 📋 R G B」这种
/// 开发者面板，而且 📋 在本机字体里没有字形，会画成方块。
pub fn rainbow_button(ui: &mut Ui, current: Option<Color32>, p: Palette) -> Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(24.0), Sense::click());
    let c = crate::theme::snap(ui.ctx(), rect.center());
    let r = 9.0;
    let mut mesh = egui::Mesh::default();
    const N: usize = 48;
    for i in 0..N {
        let a0 = std::f32::consts::TAU * i as f32 / N as f32;
        let a1 = std::f32::consts::TAU * (i + 1) as f32 / N as f32;
        let hue = (i as f32 + 0.5) / N as f32;
        let mid = crate::theme::hue_color(hue);
        let base = mesh.vertices.len() as u32;
        mesh.vertices.push(egui::epaint::Vertex {
            pos: c,
            uv: egui::epaint::WHITE_UV,
            color: mid,
        });
        mesh.vertices.push(egui::epaint::Vertex {
            pos: Pos2::new(c.x + a0.cos() * r, c.y + a0.sin() * r),
            uv: egui::epaint::WHITE_UV,
            color: crate::theme::hue_color(i as f32 / N as f32),
        });
        mesh.vertices.push(egui::epaint::Vertex {
            pos: Pos2::new(c.x + a1.cos() * r, c.y + a1.sin() * r),
            uv: egui::epaint::WHITE_UV,
            color: crate::theme::hue_color((i + 1) as f32 / N as f32),
        });
        mesh.indices.extend([base, base + 1, base + 2]);
    }
    ui.painter().add(egui::Shape::mesh(mesh));

    // 选中自定义色时，外圈套一道当前的色
    if let Some(cur) = current {
        ui.painter().circle_stroke(c, 11.5, Stroke::new(2.0, cur));
    } else if resp.hovered() {
        ui.painter().circle_stroke(c, 11.5, Stroke::new(1.0, p.stroke));
    }
    if resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    resp
}

/// 圆形色块，用作强调色候选
pub fn swatch(ui: &mut Ui, color: Color32, selected: bool, p: Palette) -> Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(24.0), Sense::click());
    let c = rect.center();
    ui.painter().circle_filled(c, 9.0, color);
    if selected {
        ui.painter().circle_stroke(c, 11.5, Stroke::new(2.0, p.text));
    } else if resp.hovered() {
        ui.painter().circle_stroke(c, 11.5, Stroke::new(1.0, p.stroke));
    }
    if resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    resp
}

/// 棋盘格背景，用来暗示透明区域
fn checkerboard(painter: &egui::Painter, rect: Rect, p: Palette, cell: f32) {
    let base = if p.bg.r() > 128 {
        Color32::from_rgb(0xEC, 0xEE, 0xF2)
    } else {
        Color32::from_rgb(0x1A, 0x1E, 0x26)
    };
    let alt = if p.bg.r() > 128 {
        Color32::from_rgb(0xDD, 0xE0, 0xE6)
    } else {
        Color32::from_rgb(0x22, 0x27, 0x31)
    };
    painter.rect_filled(rect, RADIUS, base);
    let mut y = rect.top();
    let mut row = 0;
    while y < rect.bottom() {
        let mut x = rect.left() + if row % 2 == 0 { 0.0 } else { cell };
        while x < rect.right() {
            let r = Rect::from_min_max(
                Pos2::new(x, y),
                Pos2::new((x + cell).min(rect.right()), (y + cell).min(rect.bottom())),
            );
            painter.rect_filled(r, 0.0, alt);
            x += cell * 2.0;
        }
        y += cell;
        row += 1;
    }
}

/// 前后对比视图：拖动分割线看原图/结果
pub fn compare_view(
    ui: &mut Ui,
    orig: Option<&TextureHandle>,
    out: Option<&TextureHandle>,
    orig_size: Option<(u32, u32)>,
    split: &mut f32,
    zoom: &mut f32,
    pan: &mut Vec2,
    // 只加水印模式：显示单张（右侧贴图），不出对比线、角标
    single: bool,
    // 处理中：禁掉缩放 / 拖动
    interactive: bool,
    // 处理中（还没出第一张结果）：整体压暗 + 转圈
    busy: bool,
    // 左右角标（label, value）；None 表示不画
    left_tag: Option<(&str, &str)>,
    right_tag: Option<(&str, &str)>,
    // 右侧角标用绿色强调（压缩后）
    right_good: bool,
    p: Palette,
) -> Response {
    let avail = Vec2::new(
        ui.available_width().max(1.0),
        ui.available_height().max(1.0),
    );
    let (rect, resp) = ui.allocate_exact_size(avail, Sense::click_and_drag());
    // 预览区底色
    ui.painter().rect_filled(rect, RADIUS, p.bg);

    match (orig, orig_size) {
        (Some(tex), Some((w, h))) => {
            // 等比装入，留 24px 内边距；再乘缩放、加平移
            let inner = rect.shrink(24.0);
            let base = (inner.width() / w as f32).min(inner.height() / h as f32);
            let scale = base * *zoom;
            let size = Vec2::new(w as f32 * scale, h as f32 * scale);
            let img_rect = Rect::from_center_size(inner.center() + *pan, size);

            // 图片和手柄都只在预览区内部绘制
            let prev_clip = ui.clip_rect();
            ui.set_clip_rect(rect);

            // 棋盘格只铺在图片范围内，提示透明区域
            checkerboard(ui.painter(), img_rect, p, 12.0);

            let x = img_rect.left() + img_rect.width() * *split;
            let full_uv = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
            let right = out.unwrap_or(tex);

            if single {
                // 只加水印：整张显示（右侧贴图本身就是带水印的原图）
                ui.painter()
                    .image(right.id(), img_rect, full_uv, Color32::WHITE);
            } else {
            // 左：原图
            ui.painter().image(
                tex.id(),
                Rect::from_min_max(img_rect.min, Pos2::new(x, img_rect.max.y)),
                Rect::from_min_max(full_uv.min, Pos2::new(*split, 1.0)),
                Color32::WHITE,
            );
            // 右：编码结果（还没有结果时先显示原图）
            ui.painter().image(
                right.id(),
                Rect::from_min_max(Pos2::new(x, img_rect.min.y), img_rect.max),
                Rect::from_min_max(Pos2::new(*split, 0.0), full_uv.max),
                Color32::WHITE,
            );

            // 角标：原始 <体积> / 压缩后 <体积>（设计稿样式）
            if let Some((l, v)) = left_tag {
                corner_tag(
                    ui.painter(),
                    img_rect,
                    false,
                    l,
                    v,
                    p.text,
                    p.text_dim,
                    Color32::from_rgba_unmultiplied(255, 255, 255, 238),
                );
            }
            if let Some((l, v)) = right_tag {
                if right_good {
                    corner_tag(
                        ui.painter(),
                        img_rect,
                        true,
                        l,
                        v,
                        Color32::WHITE,
                        Color32::from_white_alpha(235),
                        p.good,
                    );
                } else {
                    corner_tag(
                        ui.painter(),
                        img_rect,
                        true,
                        l,
                        v,
                        p.text,
                        p.text_dim,
                        Color32::from_rgba_unmultiplied(255, 255, 255, 238),
                    );
                }
            }

            // 分割线 + 手柄（按设计稿：细白线 + 白色圆盘 + 两个小尖括号）
            let c = Pos2::new(x, img_rect.center().y);
            ui.painter()
                .vline(x, img_rect.y_range(), Stroke::new(3.0, Color32::from_black_alpha(24)));
            ui.painter()
                .vline(x, img_rect.y_range(), Stroke::new(1.6, Color32::WHITE));

            // 手柄：36px 白色圆盘 + 外发光投影 + 深色细描边（浅色图片上也看得清）
            for (r, a) in [(24.0, 10u8), (22.0, 16), (20.5, 26), (19.5, 40)] {
                ui.painter().circle_filled(c, r, Color32::from_black_alpha(a));
            }
            ui.painter().circle_filled(c, 18.0, Color32::WHITE);
            ui.painter()
                .circle_stroke(c, 18.0, Stroke::new(1.4, Color32::from_black_alpha(70)));
            ui.painter()
                .circle_stroke(c, 16.6, Stroke::new(0.8, Color32::from_black_alpha(30)));
            let arrow = Stroke::new(2.1, Color32::from_rgb(0x47, 0x55, 0x69));
            for dir in [-1.0f32, 1.0] {
                let tip = Pos2::new(c.x + 7.2 * dir, c.y);
                let a1 = Pos2::new(c.x + 2.9 * dir, c.y - 5.4);
                let a2 = Pos2::new(c.x + 2.9 * dir, c.y + 5.4);
                ui.painter().add(egui::Shape::line(vec![a1, tip, a2], arrow));
            }
            } // end !single

            ui.set_clip_rect(prev_clip);

            // ---- 缩放 / 平移 ----
            let zoomed = *zoom > 1.001;
            if interactive && resp.hovered() {
                let scroll = ui.input(|i| i.smooth_scroll_delta.y);
                if scroll.abs() > 0.01 {
                    let old = *zoom;
                    let next = (old * (1.0 + scroll * 0.0018)).clamp(1.0, 8.0);
                    if (next - old).abs() > f32::EPSILON {
                        // 以光标为锚点：缩放前后，光标下的图点保持不动
                        if let Some(pos) = ui.input(|i| i.pointer.hover_pos()) {
                            let rel = pos - inner.center();
                            *pan += rel * (1.0 - next / old);
                        }
                        *zoom = next;
                        ui.ctx().request_repaint();
                    }
                }
            }
            if interactive && resp.double_clicked() {
                *zoom = 1.0;
                *pan = Vec2::ZERO;
            }
            if *zoom <= 1.001 {
                *zoom = 1.0;
                *pan = Vec2::ZERO;
            } else {
                // 别让图被拖出视野：留 40% 余量
                let limit = (size - inner.size()).max(Vec2::ZERO) * 0.5 + inner.size() * 0.4;
                pan.x = pan.x.clamp(-limit.x, limit.x);
                pan.y = pan.y.clamp(-limit.y, limit.y);
            }

            if interactive && resp.dragged() {
                if zoomed {
                    *pan += resp.drag_delta();
                } else if !single {
                    if let Some(pos) = resp.interact_pointer_pos() {
                        *split = ((pos.x - img_rect.left()) / img_rect.width()).clamp(0.0, 1.0);
                    }
                }
            }
            if interactive && (resp.hovered() || resp.dragged()) {
                if zoomed {
                    ui.ctx().set_cursor_icon(CursorIcon::Grab);
                } else if !single {
                    ui.ctx().set_cursor_icon(CursorIcon::ResizeHorizontal);
                }
            }

            // ---- 底部操作提示（居中）----
            let tip = if busy {
                String::from(t("处理中…"))
            } else if *zoom > 1.001 {
                tf(
                    "滚轮缩放 · 拖动平移 · {}×  ·  双击复位",
                    &[&format!("{:.1}", *zoom)],
                )
            } else if single {
                String::from(t("滚轮缩放查看细节"))
            } else {
                String::from(t("滚轮缩放 · 拖动平移 · 拖动中间线对比"))
            };
            let galley = ui
                .painter()
                .layout_no_wrap(tip, theme::font(12.0), p.text);
            let pad = Vec2::new(12.0, 6.0);
            let tip_rect = Rect::from_center_size(
                Pos2::new(rect.center().x, rect.bottom() - 26.0),
                galley.size() + pad * 2.0,
            );
            ui.painter()
                .rect_filled(tip_rect, 10.0, p.panel_alt.gamma_multiply(0.92));
            ui.painter().rect_stroke(
                tip_rect,
                10.0,
                Stroke::new(1.0, p.stroke),
                StrokeKind::Inside,
            );
            ui.painter().galley(
                tip_rect.min + pad,
                galley,
                p.text_dim,
            );
        }
        _ => {}
    }

    if busy {
        // 处理还没出第一张结果：半透明遮罩 + 转圈
        ui.painter()
            .rect_filled(rect, RADIUS, Color32::from_black_alpha(80));
        let t = ui.input(|i| i.time) as f32;
        let c = rect.center();
        let r = 22.0;
        let rot = t * 4.0;
        let pts: Vec<Pos2> = (0..=28)
            .map(|i| {
                let a = rot + (i as f32 / 28.0) * std::f32::consts::TAU * 0.78;
                Pos2::new(c.x + r * a.cos(), c.y - 8.0 + r * a.sin())
            })
            .collect();
        ui.painter().add(egui::Shape::line(pts, Stroke::new(3.0, Color32::WHITE)));
        let g = ui.painter().layout_no_wrap(
            String::from(crate::i18n::t("处理中…")),
            theme::font(13.0),
            Color32::WHITE,
        );
        ui.painter().galley(
            Pos2::new(c.x - g.size().x * 0.5, c.y + 24.0),
            g,
            Color32::WHITE,
        );
        ui.ctx().request_repaint();
    }

    resp
}

/// 图片顶角的标签：浅色小字 label + 粗体 value（设计稿：原始 2.4 MB / 压缩后 610 KB）
fn corner_tag(
    painter: &egui::Painter,
    img_rect: Rect,
    right: bool,
    label: &str,
    value: &str,
    fg: Color32,
    label_fg: Color32,
    bg: Color32,
) {
    let lg = painter.layout_no_wrap(label.to_owned(), theme::font(12.0), label_fg);
    let vg = painter.layout_no_wrap(value.to_owned(), theme::bold_font(12.0), fg);
    let pad = Vec2::new(10.0, 5.0);
    let gap = 5.0;
    let lw = lg.size().x;
    let w = lw + if value.is_empty() { 0.0 } else { gap + vg.size().x };
    let h = lg.size().y.max(vg.size().y);
    let size = Vec2::new(w + pad.x * 2.0, h + pad.y * 2.0);
    let x = if right {
        img_rect.right() - 10.0 - size.x
    } else {
        img_rect.left() + 10.0
    };
    let rect = Rect::from_min_size(Pos2::new(x, img_rect.top() + 10.0), size);
    painter.rect_filled(rect, size.y * 0.5, bg);
    let ty = rect.center().y;
    painter.galley(
        Pos2::new(rect.left() + pad.x, ty - lg.size().y * 0.5),
        lg,
        label_fg,
    );
    if !value.is_empty() {
        painter.galley(
            Pos2::new(rect.left() + pad.x + lw + gap, ty - vg.size().y * 0.5),
            vg,
            fg,
        );
    }
}

/// 卡片外框：白底 + 1px 边 + 12 圆角（右侧参数区、分组用）
pub fn card<R>(ui: &mut Ui, p: Palette, add: impl FnOnce(&mut Ui) -> R) -> R {
    egui::Frame::new()
        .fill(p.panel)
        .stroke(Stroke::new(1.0, p.stroke))
        .corner_radius(12)
        .inner_margin(egui::Margin::symmetric(12, 10))
        .show(ui, |ui| add(ui))
        .inner
}

/// 截断到指定像素宽度（末尾加 …）
fn elide_to_width(
    painter: &egui::Painter,
    text: &str,
    font: egui::FontId,
    color: Color32,
    max_w: f32,
) -> std::sync::Arc<egui::Galley> {
    let mut t = text.to_owned();
    let mut g = painter.layout_no_wrap(t.clone(), font.clone(), color);
    if g.size().x <= max_w {
        return g;
    }
    let mut chars: Vec<char> = text.chars().collect();
    while chars.len() > 1 {
        chars.pop();
        let cand: String = chars.iter().collect::<String>() + "…";
        g = painter.layout_no_wrap(cand, font.clone(), color);
        if g.size().x <= max_w {
            return g;
        }
    }
    g
}

/// 卡片标题行：图标 + 标题 + 摘要 + [开关] + 折叠箭头；点行（开关除外）切换展开
pub fn card_header(
    ui: &mut Ui,
    icon: &TextureHandle,
    icon_color: Color32,
    title: &str,
    summary: &str,
    toggle: Option<&mut bool>,
    open: &mut bool,
    p: Palette,
) {
    let w = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(Vec2::new(w, 28.0), Sense::hover());
    let cy = rect.center().y;

    // 右侧：折叠箭头
    let chev_pos = Pos2::new(rect.right() - 8.0, cy);
    let chev = if *open {
        Icon::ChevronDown
    } else {
        Icon::ChevronRight
    };
    chev.paint_centered(ui.painter(), chev_pos, 14.0, p.text_dim);

    // 开关
    let mut sw_rect: Option<Rect> = None;
    if let Some(on) = toggle.as_ref() {
        let sw = Rect::from_min_size(
            Pos2::new(rect.right() - 22.0 - 34.0, cy - 9.0),
            Vec2::new(34.0, 18.0),
        );
        sw_rect = Some(sw);
        let t = ui.ctx().animate_bool_with_time(
            ui.id().with(("card-switch", title)),
            **on,
            0.12,
        );
        let off = blend(p.input_bg, p.text_dim.gamma_multiply(0.9), 0.55);
        let bg = blend(off, p.accent, t);
        ui.painter().rect_filled(sw, 9.0, bg);
        let kx = sw.left() + 9.0 + (sw.width() - 18.0) * t;
        ui.painter().circle_filled(Pos2::new(kx, cy), 7.0, p.panel);
    }

    // 摘要（右对齐到开关/箭头左侧，太长就省略）
    let right_limit = sw_rect
        .map(|r| r.left() - 10.0)
        .unwrap_or(rect.right() - 22.0);
    let title_g = ui
        .painter()
        .layout_no_wrap(title.to_owned(), theme::bold_font(14.0), p.text);
    let title_x = rect.left() + 26.0;
    let sum_max = (right_limit - title_x - title_g.size().x - 12.0).max(0.0);
    if sum_max > 12.0 {
        let g = elide_to_width(ui.painter(), summary, theme::font(12.0), p.text_dim, sum_max);
        let sx = right_limit - g.size().x;
        ui.painter()
            .galley(Pos2::new(sx, cy - g.size().y * 0.5 - 1.0), g, p.text_dim);
    }

    // 左侧：SVG 图标（贴图染色，颜色由调用方给）+ 标题
    // 图标 + 加粗标题这一组整体上移 2px：贴图是方盒，光按盒子居中时标题会看着偏下
    let icon_rect = Rect::from_center_size(
        Pos2::new(rect.left() + 9.0, cy - 1.0),
        Vec2::splat(18.0),
    );
    ui.painter().image(
        icon.id(),
        icon_rect,
        Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
        icon_color,
    );
    ui.painter().galley(
        Pos2::new(title_x, cy - title_g.size().y * 0.5 - 2.0),
        title_g,
        p.text,
    );

    // 交互：整行先占（下层），开关后注册（上层）；否则整行会把开关的点击吃掉
    let hdr = ui.interact(rect, ui.scope_id().with(("card-hdr", title)), Sense::click());
    let mut over_switch = false;
    if let Some(sw) = sw_rect {
        let r = ui.interact(sw, ui.scope_id().with(("card-tog", title)), Sense::click());
        if r.hovered() {
            over_switch = true;
            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
        }
        if r.clicked() {
            if let Some(on) = toggle {
                *on = !*on;
            }
        }
    }
    if hdr.clicked() && !over_switch {
        *open = !*open;
    }
    if hdr.hovered() && !over_switch {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
}

/// 折叠动画：状态变化时在 0.18s 内展开/收起
///
/// - 完全展开时正常布局，并把内容高度记进 `measured`；
/// - 动画过程中只按 `measured * anim` 揭示并裁剪，下一帧接着算；
/// - 完全收起不占位。
///
/// 注意：调用方把内容（含它前面的间距）放进 `add` 里，这样间距也一起动画。
pub fn animated_section(
    ui: &mut Ui,
    id: egui::Id,
    open: bool,
    measured: &mut f32,
    add: impl FnOnce(&mut Ui),
) {
    let anim = ui.ctx().animate_bool_with_time(id, open, 0.18);
    if anim <= 0.001 {
        return;
    }
    let w = ui.available_width();
    let top = ui.cursor().min;
    if anim > 0.999 {
        add(ui);
        let h = (ui.cursor().min.y - top.y).max(0.0);
        if h > 0.0 {
            *measured = h;
        }
        return;
    }
    let full = measured.max(24.0);
    let reveal = (full * anim).max(1.0);
    let saved_clip = ui.clip_rect();
    ui.set_clip_rect(Rect::from_min_size(top, Vec2::new(w, reveal.min(full))));
    ui.scope_builder(
        egui::UiBuilder::new()
            .max_rect(Rect::from_min_size(top, Vec2::new(w, full)))
            .layout(Layout::top_down(Align::Min)),
        |ui| {
            ui.set_width(w);
            ui.set_max_width(w);
            add(ui);
        },
    );
    ui.set_clip_rect(saved_clip);
    ui.advance_cursor_after_rect(Rect::from_min_size(top, Vec2::new(w, reveal)));
    ui.ctx().request_repaint();
}

/// 方形图标按钮（可带激活态）：预览工具条、队列工具栏用
pub fn icon_btn(ui: &mut Ui, icon: Icon, size: f32, active: bool, p: Palette) -> Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(size), Sense::click());
    if resp.hovered() || active {
        ui.painter().rect_filled(
            rect,
            6.0,
            if active { p.active } else { p.hover },
        );
    }
    let fg = if resp.hovered() || active {
        p.text
    } else {
        p.text_dim
    };
    icon.paint_centered(ui.painter(), rect.center(), size * 0.55, fg);
    if resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    resp
}

/// 小号幽灵按钮：队列栏顶部的「清空 / 反选 / 全选」
pub fn ghost_button_small(ui: &mut Ui, label: &str, p: Palette) -> Response {
    let g = ui
        .painter()
        .layout_no_wrap(label.to_owned(), theme::font(12.0), p.text_dim);
    let w = g.size().x + 14.0;
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, 24.0), Sense::click());
    if resp.hovered() {
        ui.painter().rect_filled(rect, 6.0, p.hover);
    }
    let fg = if resp.hovered() { p.text } else { p.text_dim };
    let g = ui
        .painter()
        .layout_no_wrap(label.to_owned(), theme::font(12.0), fg);
    ui.painter().galley(
        Pos2::new(
            rect.center().x - g.size().x * 0.5,
            rect.center().y - g.size().y * 0.5 + 1.0,
        ),
        g,
        fg,
    );
    if resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    resp
}

/// 大拖放区（设计稿「拖入图片或文件夹 / 或点击选择文件」）
pub fn drop_zone(ui: &mut Ui, width: f32, height: f32, large: bool, p: Palette) -> Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, height), Sense::click());
    let hovered = resp.hovered();
    let bg = if hovered { p.panel } else { p.input_bg };
    let radius = if large { 16.0 } else { R_LG };
    ui.painter().rect_filled(rect, radius, bg);
    ui.painter().rect_stroke(
        rect,
        radius,
        Stroke::new(
            1.0,
            if hovered {
                p.accent.gamma_multiply(0.55)
            } else {
                p.stroke
            },
        ),
        StrokeKind::Inside,
    );
    let g1 = ui.painter().layout_no_wrap(
        String::from(t("拖入图片或文件夹")),
        theme::bold_font(if large { 19.0 } else { 13.5 }),
        p.text,
    );
    let g2 = ui.painter().layout_no_wrap(
        String::from(t("或点击选择文件")),
        theme::font(if large { 14.0 } else { 12.0 }),
        p.text_dim,
    );
    let g3 = ui.painter().layout_no_wrap(
        String::from(t("支持 JPG / PNG / WebP / GIF / BMP / TIFF")),
        theme::font(if large { 13.0 } else { 12.0 }),
        p.text_dim,
    );
    let (gh1, gh2, gh3) = (g1.size().y, g2.size().y, g3.size().y);
    // 大号：图标放在一圈强调色浅底里；紧凑版直接画图标
    let (icon_block, gp1, gp2, gp3) = if large {
        (56.0, 14.0, 8.0, 10.0)
    } else {
        (22.0, 8.0, 4.0, 6.0)
    };
    let total = icon_block + gp1 + gh1 + gp2 + gh2 + gp3 + gh3;
    let mut y = rect.center().y - total * 0.5;
    let ic = Pos2::new(rect.center().x, y + icon_block * 0.5);
    if large {
        ui.painter()
            .circle_filled(ic, icon_block * 0.5, p.accent.gamma_multiply(0.12));
        Icon::Upload.paint_centered(ui.painter(), ic, 26.0, p.accent);
    } else {
        Icon::Upload.paint_centered(ui.painter(), ic, 20.0, p.accent);
    }
    y += icon_block + gp1;
    ui.painter().galley(
        Pos2::new(rect.center().x - g1.size().x * 0.5, y),
        g1,
        p.text,
    );
    y += gh1 + gp2;
    ui.painter().galley(
        Pos2::new(rect.center().x - g2.size().x * 0.5, y),
        g2,
        p.text_dim,
    );
    y += gh2 + gp3;
    ui.painter().galley(
        Pos2::new(rect.center().x - g3.size().x * 0.5, y),
        g3,
        p.text_dim,
    );
    if hovered {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    resp
}

/// 菜单行（排序/筛选弹层用）：文字 + 可选对勾
pub fn menu_row(ui: &mut Ui, label: &str, active: bool, p: Palette) -> Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 28.0), Sense::click());
    if resp.hovered() {
        ui.painter().rect_filled(rect, 6.0, p.hover);
    }
    let fg = if active { p.accent } else { p.text };
    let g = ui
        .painter()
        .layout_no_wrap(label.to_owned(), theme::font(13.0), fg);
    ui.painter().galley(
        Pos2::new(rect.left() + 8.0, rect.center().y - g.size().y * 0.5),
        g,
        fg,
    );
    if active {
        Icon::Check.paint_centered(
            ui.painter(),
            Pos2::new(rect.right() - 14.0, rect.center().y),
            11.0,
            p.accent,
        );
    }
    if resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    resp
}

/// 队列行左侧的勾选框。
///
/// 自己画而不用 `egui::Checkbox`：自带的那套带一个空 label，宽度/高度都是
/// `interact_size` 推出来的，在 68 高的行里会贴着顶边；这里固定在 18×18、
/// 由外层 `horizontal` 垂直居中。
pub fn check_box(ui: &mut Ui, checked: &mut bool, p: Palette) -> Response {
    // 小巧版：16px 命中区 / 14px 方框；未选中时只描淡边，悬停或选中才明显
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(16.0), Sense::click());
    if resp.clicked() {
        *checked = !*checked;
    }
    let r = Rect::from_center_size(rect.center(), Vec2::splat(14.0));
    let bg = if *checked {
        p.accent
    } else if resp.hovered() {
        p.hover
    } else {
        Color32::TRANSPARENT
    };
    ui.painter().rect_filled(r, 2.2, bg);
    ui.painter().rect_stroke(
        r,
        2.2,
        Stroke::new(
            1.0,
            if *checked {
                p.accent
            } else if resp.hovered() {
                p.text_dim
            } else {
                p.stroke.gamma_multiply(0.8)
            },
        ),
        StrokeKind::Inside,
    );
    if *checked {
        let c = r.center();
        ui.painter().add(egui::Shape::line(
            vec![
                Pos2::new(c.x - 3.0, c.y + 0.2),
                Pos2::new(c.x - 0.9, c.y + 2.5),
                Pos2::new(c.x + 3.2, c.y - 2.7),
            ],
            Stroke::new(1.6, Color32::WHITE),
        ));
    }
    // 勾选框保持箭头：整行是手型，指到勾选框上变回箭头，
    // 一眼能分清「选这张」和「打开这张」
    if resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::Default);
    }
    resp
}

/// 带文字的勾选框：盒子和队列行用同一套画法，文字也可点，整块算一个命中区。
///
/// 面板里的开关已经统一成 [`switch`]，这个留给后面「多选项」的场景
/// （比如导出时勾几个附加项），现在没有调用点。
///
/// 不用 `ui.checkbox`：原生那套勾选后填的是 `selection.bg_fill`——主题里那是
/// 一层很淡的强调色（0.14~0.22 与面板混合），勾又用强调色画，结果勾选框看着
/// 像没选中，和队列里实心强调色的勾选框完全不搭。
#[allow(dead_code)]
pub fn check(
    ui: &mut Ui,
    checked: &mut bool,
    label: &str,
    size: f32,
    p: Palette,
) -> Response {
    let enabled = ui.is_enabled();
    // 禁用态不要整块消失，只把强调色和文字压暗
    let pp = if enabled {
        p
    } else {
        Palette {
            accent: p.accent.gamma_multiply(0.4),
            stroke: p.stroke.gamma_multiply(0.6),
            text: p.text.gamma_multiply(0.45),
            text_dim: p.text_dim.gamma_multiply(0.6),
            hover: p.hover,
            ..p
        }
    };
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 7.0;
        let box_resp = check_box(ui, checked, pp);
        let galley = ui.painter().layout_no_wrap(
            label.to_owned(),
            theme::font(size),
            pp.text,
        );
        let (rect, text_resp) = ui.allocate_exact_size(galley.size(), Sense::click());
        let pos = Pos2::new(
            rect.center().x - galley.size().x / 2.0,
            rect.center().y - galley.size().y / 2.0,
        );
        ui.painter()
            .galley(crate::theme::snap(ui.ctx(), pos), galley, pp.text);
        if text_resp.clicked() {
            *checked = !*checked;
        }
        if text_resp.hovered() && enabled {
            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
        }
        box_resp.union(text_resp)
    })
    .inner
}

/// 自定义强调色：彩虹圆圈 + 自绘取色面板（SV 方块 + 色相条 + 十六进制）。
///
/// `open` / `hex` 由调用方持有，因为面板是浮在窗口上的一层 `Area`，
/// 不是 egui 的 menu，生命周期得自己管。
#[allow(clippy::too_many_arguments)]
pub fn accent_picker(
    ui: &mut Ui,
    color: &mut Color32,
    open: &mut bool,
    hex: &mut String,
    p: Palette,
) -> bool {
    let btn = rainbow_button(ui, if *open { None } else { Some(*color) }, p);
    if btn.clicked() {
        *open = !*open;
        if *open {
            *hex = format!("#{:02X}{:02X}{:02X}", color.r(), color.g(), color.b());
        }
    }
    // 彩虹圈本身已经暗示「任意色」，开着的时候描一圈当前色
    if *open {
        ui.painter()
            .circle_stroke(btn.rect.center(), 11.5, Stroke::new(2.0, *color));
    }

    if !*open {
        return false;
    }

    let ctx = ui.ctx().clone();
    let mut changed = false;
    let anchor = Pos2::new(btn.rect.left(), btn.rect.bottom() + 6.0);
    // 别让面板跑出窗口右边
    let max_x = ctx.content_rect().right() - 228.0;
    let pos = Pos2::new(anchor.x.min(max_x).max(ctx.content_rect().left() + 8.0), anchor.y);

    let area = egui::Area::new(egui::Id::unique("accent-picker"))
        .order(egui::Order::Foreground)
        .fixed_pos(pos)
        .show(&ctx, |ui| {
            egui::Frame::new()
                .fill(p.panel)
                .stroke(Stroke::new(1.0, p.stroke))
                .corner_radius(10)
                .inner_margin(egui::Margin::same(10))
                .show(ui, |ui| {
                    ui.set_width(196.0);
                    let (mut h, mut s, mut v) = crate::theme::rgb_hsv(*color);

                    // --- SV 方块 ---
                    let (sv_rect, sv_resp) =
                        ui.allocate_exact_size(Vec2::new(196.0, 104.0), Sense::click_and_drag());
                    let hue = crate::theme::hue_color(h);
                    let mut mesh = egui::Mesh::default();
                    for (pos, col) in [
                        (sv_rect.left_top(), Color32::WHITE),
                        (sv_rect.right_top(), hue),
                        (sv_rect.left_bottom(), Color32::BLACK),
                        (sv_rect.right_bottom(), Color32::BLACK),
                    ] {
                        mesh.vertices.push(egui::epaint::Vertex {
                            pos,
                            uv: egui::epaint::WHITE_UV,
                            color: col,
                        });
                    }
                    mesh.indices.extend([0, 1, 2, 1, 3, 2]);
                    ui.painter().add(egui::Shape::mesh(mesh));

                    if let Some(pos) = sv_resp.interact_pointer_pos() {
                        if sv_resp.clicked() || sv_resp.dragged() {
                            s = ((pos.x - sv_rect.left()) / sv_rect.width()).clamp(0.0, 1.0);
                            v = 1.0 - ((pos.y - sv_rect.top()) / sv_rect.height()).clamp(0.0, 1.0);
                            *color = crate::theme::hsv(h, s, v);
                            changed = true;
                        }
                    }
                    // 游标：白圈 + 黑边，深浅底上都看得见
                    let cur = Pos2::new(
                        sv_rect.left() + s * sv_rect.width(),
                        sv_rect.top() + (1.0 - v) * sv_rect.height(),
                    );
                    ui.painter().circle_stroke(cur, 5.0, Stroke::new(2.0, Color32::WHITE));
                    ui.painter().circle_stroke(cur, 6.5, Stroke::new(1.0, Color32::from_black_alpha(120)));

                    // --- 色相条 ---
                    ui.add_space(8.0);
                    let (h_rect, h_resp) =
                        ui.allocate_exact_size(Vec2::new(196.0, 12.0), Sense::click_and_drag());
                    const N: usize = 48;
                    let mut mesh = egui::Mesh::default();
                    for i in 0..=N {
                        let t = i as f32 / N as f32;
                        mesh.vertices.push(egui::epaint::Vertex {
                            pos: Pos2::new(h_rect.left() + t * h_rect.width(), h_rect.top()),
                            uv: egui::epaint::WHITE_UV,
                            color: crate::theme::hue_color(t),
                        });
                        mesh.vertices.push(egui::epaint::Vertex {
                            pos: Pos2::new(h_rect.left() + t * h_rect.width(), h_rect.bottom()),
                            uv: egui::epaint::WHITE_UV,
                            color: crate::theme::hue_color(t),
                        });
                    }
                    for i in 0..N {
                        let b = (i * 2) as u32;
                        mesh.indices
                            .extend([b, b + 1, b + 2, b + 1, b + 3, b + 2]);
                    }
                    ui.painter().add(egui::Shape::mesh(mesh));
                    // 色相条上的游标
                    let hx = h_rect.left() + h * h_rect.width();
                    ui.painter().rect_stroke(
                        Rect::from_min_max(
                            Pos2::new(hx - 2.0, h_rect.top() - 1.0),
                            Pos2::new(hx + 2.0, h_rect.bottom() + 1.0),
                        ),
                        1.0,
                        Stroke::new(2.0, Color32::WHITE),
                        StrokeKind::Middle,
                    );
                    if let Some(pos) = h_resp.interact_pointer_pos() {
                        if h_resp.clicked() || h_resp.dragged() {
                            h = ((pos.x - h_rect.left()) / h_rect.width()).clamp(0.0, 1.0);
                            *color = crate::theme::hsv(h, s, v);
                            changed = true;
                        }
                    }

                    // --- 十六进制 ---
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        ui.painter().rect_filled(
                            Rect::from_min_size(ui.cursor().min, Vec2::splat(18.0)),
                            4.0,
                            *color,
                        );
                        ui.add_space(22.0);
                        ui.label(
                            egui::RichText::new(t("十六进制"))
                                .size(12.0)
                                .color(p.text_dim),
                        );
                        let te = ui.add(
                            egui::TextEdit::singleline(hex)
                                .desired_width(94.0)
                                .char_limit(7)
                                .font(egui::TextStyle::Monospace),
                        );
                        if te.changed() {
                            if let Some(c) = crate::theme::parse_hex(hex) {
                                *color = c;
                                changed = true;
                            }
                        }
                    });
                });
        });

    // 点在外面就收起
    if ctx.input(|i| i.pointer.any_pressed()) {
        let inside = area.response.rect.expand(4.0);
        if let Some(pos) = ctx.input(|i| i.pointer.interact_pos()) {
            if !inside.contains(pos) && !btn.rect.contains(pos) {
                *open = false;
            }
        }
    }
    if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
        *open = false;
    }

    // 颜色一变就把十六进制框同步过来（正在输入时不打断）
    if changed && !ctx.memory(|m| m.focused().is_some()) {
        *hex = format!("#{:02X}{:02X}{:02X}", color.r(), color.g(), color.b());
    }
    changed
}

/// 带圈的 i：一句说明收进悬停，界面上只留一个记号。
///
/// 之前这里用 `⚠` 打头，雅黑没有 U+26A0 的字形，直接画成方块；
/// 而且一整行红字压在参数面板里，比提示本身更吵。
/// 现在面板里的说明都直接挂在控件悬停上，这个留作备用。
#[allow(dead_code)]
pub fn info_tip(ui: &mut Ui, text: &str, p: Palette) -> Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(16.0), Sense::click());
    let c = crate::theme::snap(ui.ctx(), rect.center());
    let fg = if resp.hovered() { p.text } else { p.text_dim };
    ui.painter()
        .circle_stroke(c, 6.5, Stroke::new(1.2, fg));
    // 圆点 + 竖线 = i（用文字画 "i" 会因为字体而有衬线，不如自己点两笔）
    ui.painter()
        .circle_filled(Pos2::new(c.x, c.y - 3.4), 1.0, fg);
    ui.painter().line_segment(
        [Pos2::new(c.x, c.y - 1.4), Pos2::new(c.x, c.y + 3.4)],
        Stroke::new(1.4, fg),
    );
    if resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::Help);
    }
    resp.on_hover_text(text)
}

/// 队列行左侧的缩略图：有纹理就画图，没有就画一个占位方块
pub fn thumbnail(ui: &mut Ui, tex: Option<&TextureHandle>, p: Palette, size: f32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    ui.painter().rect_filled(rect, 6.0, p.input_bg);
    match tex {
        Some(t) => {
            // 居中裁剪填充（cover）
            let s = t.resolution_vec2();
            let (tw, th) = (s.x.max(1.0), s.y.max(1.0));
            let scale = (size / tw).max(size / th);
            let drawn = Vec2::new(tw * scale, th * scale);
            let uv = Rect::from_center_size(
                Pos2::new(0.5, 0.5),
                Vec2::new((size / drawn.x).min(1.0), (size / drawn.y).min(1.0)),
            );
            // 走 Image 部件而不是 painter.image：后者不认圆角，
            // 图的直角会盖到圆角描边外面，四个角各露出一小块白
            egui::Image::from_texture(t)
                .uv(uv)
                .corner_radius(6)
                .fit_to_exact_size(Vec2::splat(size))
                .paint_at(ui, rect);
        }
        None => {
            // 还没有缩略图：画一个图片图标占位，比原先一个灰点 + 一道横线好认
            Icon::Image.paint_centered(
                ui.painter(),
                rect.center(),
                size * 0.56,
                p.stroke.gamma_multiply(1.6),
            );
        }
    }
    ui.painter()
        .rect_stroke(rect, 6.0, Stroke::new(1.0, p.stroke), StrokeKind::Inside);
}

// ---------------------------------------------------------------- 胶囊控件

/// 胶囊滑块：上一行「标签 …… 数值胶囊」，下面一条全圆角轨道 + 圆形手柄。
///
/// 不用 `egui::Slider`：它的轨道是方的、数值框嵌在轨道里，和胶囊风摆在一起
/// 就是两套语言；而且自带滑块的命中区只有轨道那几像素高，不好点。
/// 这里整块 44px 高都是命中区，按在哪儿都算。
pub fn capsule_slider(
    ui: &mut Ui,
    label: &str,
    value: &mut u32,
    range: std::ops::RangeInclusive<u32>,
    suffix: &str,
    p: Palette,
) -> Response {
    let (lo, hi) = (*range.start() as f32, *range.end() as f32);
    let (lo_i, hi_i) = (*range.start(), *range.end());
    let width = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, 44.0), Sense::click_and_drag());
    // 命中区只算滑轨那一条带子（带上 8px 余量）：点标签/空白不跳值
    let band = Rect::from_min_max(
        Pos2::new(rect.left(), rect.top() + 25.0),
        Pos2::new(rect.right(), rect.top() + 44.0),
    );
    let enabled = ui.is_enabled();

    let track = Rect::from_min_max(
        Pos2::new(rect.left() + 8.0, rect.top() + 33.0),
        Pos2::new(rect.right() - 8.0, rect.top() + 39.0),
    );

    // 数值胶囊：按最大值定宽，避免数值变化时左右抖动
    let max_g = ui.painter().layout_no_wrap(
        format!("{hi_i}{suffix}"),
        theme::bold_font(12.0),
        p.accent,
    );
    let pill = Rect::from_min_size(
        Pos2::new(rect.right() - max_g.size().x - 18.0, rect.top()),
        Vec2::new(max_g.size().x + 18.0, 21.0),
    );

    // 是否正在手动输入
    let edit_id = ui.id().with(("cs-edit", label));
    let buf_id = ui.id().with(("cs-buf", label));
    let editing = enabled && ui.memory(|m| m.data.get_temp::<bool>(edit_id).unwrap_or(false));

    // 拖滑块：只有按在带子里（或在拖动中）才算；指针在胶囊上不算
    if enabled && !editing {
        if let Some(pos) = resp.interact_pointer_pos() {
            let in_band = band.contains(pos);
            if !pill.contains(pos)
                && resp.is_pointer_button_down_on()
                && (in_band || resp.dragged())
            {
                let t = ((pos.x - track.left()) / track.width().max(1.0)).clamp(0.0, 1.0);
                *value = (lo + t * (hi - lo)).round().clamp(lo, hi) as u32;
            }
        }
    }
    let ratio = (((*value as f32) - lo) / (hi - lo).max(1.0)).clamp(0.0, 1.0);

    // 标签
    let lg = ui
        .painter()
        .layout_no_wrap(label.to_owned(), theme::font(13.0), p.text_dim);
    ui.painter().galley(
        crate::theme::snap(ui.ctx(), Pos2::new(rect.left(), rect.top() + 1.0)),
        lg,
        p.text_dim,
    );

    // 数值胶囊（右对齐）
    let vg = ui.painter().layout_no_wrap(
        format!("{value}{suffix}"),
        theme::bold_font(12.0),
        p.accent,
    );
    ui.painter()
        .rect_filled(pill, 10.5, p.accent.gamma_multiply(0.14));
    if !editing {
        centered_text(ui, pill, &vg, p.accent);
    }

    // 轨道 + 填充 + 手柄
    let track_bg = if enabled {
        p.input_bg
    } else {
        p.input_bg.gamma_multiply(0.6)
    };
    ui.painter().rect_filled(track, 3.0, track_bg);
    let fw = track.width() * ratio;
    if fw > 1.0 {
        ui.painter().rect_filled(
            Rect::from_min_size(track.min, Vec2::new(fw.max(6.0), track.height())),
            3.0,
            if enabled { p.accent } else { p.accent.gamma_multiply(0.5) },
        );
    }
    let hx = track.left() + fw;
    let hy = track.center().y;
    if enabled && (resp.hovered() || resp.is_pointer_button_down_on()) {
        ui.painter()
            .circle_filled(Pos2::new(hx, hy), 11.0, p.accent.gamma_multiply(0.16));
    }
    ui.painter().circle_filled(
        Pos2::new(hx, hy),
        7.0,
        if enabled { p.panel } else { p.panel_alt },
    );
    ui.painter()
        .circle_stroke(Pos2::new(hx, hy), 6.5, Stroke::new(2.0, if enabled { p.accent } else { p.stroke }));

    if !enabled {
        return resp;
    }

    // 编辑态：手绘在同一个小胶囊里（字体、大小、位置和平时完全一致，
    // 不换成 TextEdit，避免行高变化把滚动条顶出来）
    let mut editing_now = editing;
    if editing_now {
        let mut buf = ui
            .memory(|m| m.data.get_temp::<String>(buf_id))
            .unwrap_or_else(|| value.to_string());
        let mut replace = ui
            .memory(|m| m.data.get_temp::<bool>(ui.id().with(("cs-sel", label))))
            .unwrap_or(true);

        let mut commit = false;
        let mut cancel = false;
        let events = ui.input(|i| i.events.clone());
        for ev in events {
            match ev {
                egui::Event::Text(t) => {
                    for ch in t.chars() {
                        if ch.is_ascii_digit() {
                            if replace {
                                buf.clear();
                                replace = false;
                            }
                            if buf.len() < 6 {
                                buf.push(ch);
                            }
                        }
                    }
                }
                egui::Event::Key { key, pressed: true, .. } => match key {
                    egui::Key::Backspace => {
                        if replace {
                            buf.clear();
                            replace = false;
                        } else {
                            buf.pop();
                        }
                    }
                    egui::Key::Delete => {
                        buf.clear();
                        replace = false;
                    }
                    egui::Key::Enter => commit = true,
                    egui::Key::Escape => cancel = true,
                    _ => {}
                },
                _ => {}
            }
        }
        // 点击胶囊外面 = 失焦，自动提交
        let clicked_outside = ui.input(|i| i.pointer.any_click())
            && ui
                .input(|i| i.pointer.interact_pos())
                .map_or(false, |pp| !pill.contains(pp));

        if commit || clicked_outside {
            if let Ok(v) = buf.trim().parse::<u32>() {
                *value = v.clamp(lo_i, hi_i);
            }
            editing_now = false;
            ui.memory_mut(|m| {
                m.data.insert_temp(edit_id, false);
                m.data.remove_temp::<String>(buf_id);
                m.data.remove_temp::<bool>(ui.id().with(("cs-sel", label)));
            });
            ui.ctx().request_repaint();
        } else if cancel {
            editing_now = false;
            ui.memory_mut(|m| {
                m.data.insert_temp(edit_id, false);
                m.data.remove_temp::<String>(buf_id);
                m.data.remove_temp::<bool>(ui.id().with(("cs-sel", label)));
            });
            ui.ctx().request_repaint();
        } else {
            ui.memory_mut(|m| {
                m.data.insert_temp(buf_id, buf.clone());
                m.data
                    .insert_temp(ui.id().with(("cs-sel", label)), replace);
            });
            // 用和平时一样的字体/颜色画在胶囊里
            let bg = ui.painter().layout_no_wrap(
                if buf.is_empty() {
                    String::from(" ")
                } else {
                    buf.clone()
                },
                theme::bold_font(12.0),
                p.accent,
            );
            let tx = pill.center().x - bg.size().x * 0.5;
            let ty = pill.center().y - bg.size().y * 0.5;
            ui.painter()
                .rect_filled(pill, 10.5, p.accent.gamma_multiply(0.22));
            ui.painter()
                .galley(Pos2::new(tx, ty), bg.clone(), p.accent);
            // 闪烁光标
            let blink = (ui.input(|i| i.time) * 2.0).fract() < 0.5;
            if blink {
                let cx = tx + bg.size().x + 1.5;
                ui.painter().vline(
                    cx,
                    (pill.center().y - 6.0)..=(pill.center().y + 6.0),
                    Stroke::new(1.2, p.accent),
                );
            }
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(80));
            return resp;
        }
    }

    // 点数值胶囊 → 手动输入
    let pill_resp = ui.interact(pill, ui.id().with(("cs-pill", label)), Sense::click());
    if pill_resp.clicked() {
        ui.memory_mut(|m| {
            m.data.insert_temp(edit_id, true);
            m.data.insert_temp(buf_id, value.to_string());
            m.data
                .insert_temp(ui.id().with(("cs-sel", label)), true);
        });
        ui.ctx().request_repaint();
    }
    if pill_resp.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::Text);
    } else if resp.hovered() {
        let on_band = ui
            .input(|i| i.pointer.hover_pos())
            .map_or(false, |hp| band.contains(hp));
        if on_band || resp.dragged() {
            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
        }
    }
    resp
}

/// 开关：44×22 胶囊轨道 + 白色圆形滑块，整行都能点。
///
/// 开关（switch）比勾选框更适合「某项功能开/关」：状态是持续的，
/// 勾选框读起来更像「这次要不要包含它」。
pub fn switch(ui: &mut Ui, label: &str, on: &mut bool, p: Palette) -> Response {
    let enabled = ui.is_enabled();
    let text_color = if enabled { p.text } else { p.text.gamma_multiply(0.5) };
    let width = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, 28.0), Sense::click());
    if resp.clicked() && enabled {
        *on = !*on;
    }
    let lg = ui.painter().layout_no_wrap(label.to_owned(), theme::font(13.0), text_color);
    ui.painter().galley(
        crate::theme::snap(
            ui.ctx(),
            Pos2::new(rect.left(), rect.center().y - lg.size().y / 2.0),
        ),
        lg,
        text_color,
    );

    let t = ui
        .ctx()
        .animate_bool_with_time(ui.scope_id().with(("switch", label)), *on && enabled, 0.12);
    let track = Rect::from_center_size(
        Pos2::new(rect.right() - 22.0, rect.center().y),
        Vec2::new(44.0, 22.0),
    );
    // 关态不能用 p.stroke：浅色主题里那是一层几乎和白底同色的浅灰，
    // 轨道和白滑块一起消失。按「灰蓝」调一档，两种主题下都看得见
    let off = blend(p.input_bg, p.text_dim.gamma_multiply(0.9), 0.55);
    let bg = blend(off, p.accent, if enabled { t } else { 0.0 });
    ui.painter().rect_filled(track, 11.0, bg);
    let kx = track.left() + 11.0 + t * (44.0 - 22.0);
    let knob = if enabled { Color32::WHITE } else { p.panel_alt };
    ui.painter().circle_filled(Pos2::new(kx, track.center().y), 8.0, knob);
    // 滑块本身要有一道极淡的描边，压在浅色轨道上才不会糊成一个白点
    ui.painter().circle_stroke(
        Pos2::new(kx, track.center().y),
        8.0,
        Stroke::new(1.0, blend(off, Color32::BLACK, 0.18)),
    );
    if resp.hovered() && enabled {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    resp
}

/// 状态栏统计块：上面一行小灰标签，下面一行大号数字，数字后面可以跟一个小尾标。
///
/// 三段（累计节省 / 原始 / 输出）用同一套版式，读数时才不用来回找基线。
pub fn stat(
    ui: &mut Ui,
    label: &str,
    value: &str,
    tail: Option<(&str, Color32)>,
    value_color: Color32,
    p: Palette,
) {
    let lg = ui
        .painter()
        .layout_no_wrap(label.to_owned(), theme::font(12.0), p.text_dim);
    let vg = ui.painter().layout_no_wrap(
        value.to_owned(),
        theme::bold_font(18.0),
        value_color,
    );
    let tg = tail.map(|(t, _)| {
        ui.painter()
            .layout_no_wrap(t.to_owned(), theme::bold_font(12.0), p.text_dim)
    });
    let vw = vg.size().x;
    let tw = tg.as_ref().map(|g| g.size().x + 5.0).unwrap_or(0.0);
    let w = lg.size().x.max(vw + tw).max(62.0);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(w + 2.0, 42.0), Sense::hover());

    ui.painter().galley(
        crate::theme::snap(ui.ctx(), Pos2::new(rect.left(), rect.top() + 1.0)),
        lg,
        p.text_dim,
    );
    let vy = rect.bottom() - vg.size().y - 1.0;
    ui.painter().galley(
        crate::theme::snap(ui.ctx(), Pos2::new(rect.left(), vy)),
        vg,
        value_color,
    );
    if let (Some((_, col)), Some(g)) = (tail, tg) {
        let ty = rect.bottom() - g.size().y - 5.0;
        ui.painter().galley(
            crate::theme::snap(ui.ctx(), Pos2::new(rect.left() + vw + 5.0, ty)),
            g,
            col,
        );
    }
}

/// 状态栏的贯穿式进度胶囊（高度固定 8，全圆角）
pub fn progress_capsule(ui: &mut Ui, ratio: f32, p: Palette) -> Response {
    let width = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, 8.0), Sense::hover());
    // 轨道比面板底色深一档：浅色主题里 input_bg 几乎和白底同色，整条会看不见
    ui.painter()
        .rect_filled(rect, 4.0, blend(p.input_bg, p.text_dim, 0.16));
    let w = rect.width() * ratio.clamp(0.0, 1.0);
    if w > 1.0 {
        ui.painter().rect_filled(
            Rect::from_min_size(rect.min, Vec2::new(w.max(8.0), 8.0)),
            4.0,
            p.accent,
        );
    }
    resp
}

/// 队列行里的迷你进度条：显示「省掉了多少」，长度就是节省比例
pub fn mini_bar(painter: &egui::Painter, rect: Rect, ratio: f32, fg: Color32, bg: Color32) {
    let r = rect.height() / 2.0;
    painter.rect_filled(rect, r, bg);
    let w = rect.width() * ratio.clamp(0.0, 1.0);
    if w > 1.0 {
        painter.rect_filled(
            Rect::from_min_size(rect.min, Vec2::new(w.max(rect.height()), rect.height())),
            r,
            fg,
        );
    }
}
