//! 自绘矢量图标系统。
//!
//! 为什么不用字体图标（📂 ✓ ⚠ 👁 这些）：字形来自系统字体栈，码位在雅黑 /
//! Segoe UI Symbol 里时有时无——缺字就是一个方块；就算有，大小、粗细、基线
//! 也全跟着字体走，十几个图标能有四五个高度，摆在同一行里参差不齐。
//!
//! 这里的每个图标都在 16×16 的整数网格上定义，绘制时按实际边长等比缩放：
//!
//! - **坐标尽量落在 .5 上**。1px 的线画在半像素坐标上正好盖满一个物理像素；
//!   落在整数上会被抗锯齿摊到相邻两列，看着发灰——和文字那套「对齐整像素」
//!   是同一个道理，只不过线是居中的，得错开半格。
//! - **线宽跟着图标走**：16px 下 1.5px，缩到 12px 还有 1.1px，不会细到看不见。
//! - **只用 painter**，不引入图片资源：颜色能跟着强调色/深浅色变。

use eframe::egui::{Color32, Painter, Pos2, Rect, Shape, Stroke, Vec2};

/// 图标的设计网格尺寸。所有坐标都按这个数写，绘制时等比缩放。
const GRID: f32 = 16.0;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
// 图标库先备齐：有几个（↻ 👁 ✕ 🗑 ☀ ☾ 展开箭头）留给后面的队列操作
// 和主题切换，现在暂时还没有调用点
#[allow(dead_code)]
pub enum Icon {
    /// ▶ 开始压缩 / 重新压缩
    Play,
    /// ■ 停止
    Stop,
    /// ↻ 重新开始 / 换一批再压
    Restart,
    /// 📂 打开输出目录
    Folder,
    /// ✓ 完成 / 选中
    Check,
    /// ⚠ 失败 / 警示
    Alert,
    /// 👁 预览
    Eye,
    /// ✕ 关闭 / 移除
    Close,
    /// + 添加
    Plus,
    /// 清空 / 删除
    Trash,
    ChevronDown,
    ChevronRight,
    /// 图片占位（空状态、坏图）
    Image,
    /// ⓘ 说明
    Info,
    /// 齿轮（线性和 Info 同一套笔画）
    Settings,
    /// ☀ 浅色
    Sun,
    /// ☾ 深色
    Moon,
    /// ‹ 上一张
    ChevronLeft,
    /// ↑ 上传（空状态拖放区）
    Upload,
    /// ⛶ 预览全屏
    Expand,
    /// ⛶ 退出全屏
    Collapse,
    /// 排序 + 筛选（左：向下箭头；右：几条横线）
    SortFilter,
    /// 三条滑杆（压缩）
    Sliders,
    /// 尺寸调整（方框 + 对角箭头）
    Resize,
    /// 水滴（水印）
    Droplet,
    /// 四角框（压缩）
    Corners,
    /// 暂停（两根竖条）
    Pause,
}

impl Icon {
    /// 在 `rect` 内居中等比绘制。
    pub fn paint(self, painter: &Painter, rect: Rect, color: Color32) {
        let side = rect.width().min(rect.height());
        if side < 3.0 {
            return;
        }
        let g = side / GRID;
        let c = rect.center();
        let at = |x: f32, y: f32| {
            Pos2::new(
                c.x + (x - GRID / 2.0) * g,
                c.y + (y - GRID / 2.0) * g,
            )
        };
        let w = (1.5 * g).max(1.0);
        let st = Stroke::new(w, color);
        let thick = Stroke::new((w * 1.35).max(1.4), color);
        let fill = |pts: Vec<Pos2>| Shape::convex_polygon(pts, color, Stroke::NONE);

        match self {
            // 实心三角：播放键的通用形状，实心比描边在小尺寸下清楚得多
            Self::Play => {
                painter.add(fill(vec![
                    at(5.8, 3.6),
                    at(12.4, 8.0),
                    at(5.8, 12.4),
                ]));
            }
            Self::Stop => {
                painter.rect_filled(
                    Rect::from_min_max(at(4.6, 4.6), at(11.4, 11.4)),
                    1.4 * g,
                    color,
                );
            }
            // 顺时针旋转箭头：缺一个 40° 的缺口，缺口处放箭头
            Self::Restart => {
                let (cx, cy, r) = (8.0f32, 8.0f32, 5.0f32);
                let a0 = 290f32.to_radians();
                let a1 = 610f32.to_radians();
                let n = 28;
                let mut pts = Vec::with_capacity(n + 1);
                for i in 0..=n {
                    let a = a0 + (a1 - a0) * i as f32 / n as f32;
                    pts.push(at(cx + r * a.cos(), cy + r * a.sin()));
                }
                painter.add(Shape::line(pts, st));

                // 箭头沿切线方向：终点处的切向是 (-sin, cos)
                let tip = at(cx + r * a1.cos(), cy + r * a1.sin());
                let dir = Vec2::new(-a1.sin(), a1.cos()) * g;
                let nrm = Vec2::new(dir.y, -dir.x);
                let h = 2.1 * g;
                painter.add(fill(vec![
                    tip + dir * h,
                    tip - nrm * h * 0.78,
                    tip + nrm * h * 0.78,
                ]));
            }
            // 打开的文件夹：后侧的框线 + 前侧张开的翻盖
            Self::Folder => {
                painter.add(Shape::line(
                    vec![
                        at(2.2, 12.6),
                        at(2.2, 3.6),
                        at(6.0, 3.6),
                        at(7.6, 5.4),
                        at(13.0, 5.4),
                        at(13.0, 7.0),
                    ],
                    st,
                ));
                painter.add(Shape::line(
                    vec![
                        at(2.2, 12.6),
                        at(4.3, 7.4),
                        at(14.2, 7.4),
                        at(12.1, 12.6),
                    ],
                    st,
                ));
                painter.add(Shape::line_segment([at(2.2, 12.6), at(12.1, 12.6)], st));
            }
            Self::Check => {
                painter.add(Shape::line(
                    vec![at(3.6, 8.4), at(6.6, 11.6), at(12.6, 4.6)],
                    thick,
                ));
            }
            // 三角警示 + 感叹号
            Self::Alert => {
                painter.add(Shape::closed_line(
                    vec![at(8.0, 2.6), at(14.2, 13.0), at(1.8, 13.0)],
                    st,
                ));
                painter.add(Shape::line_segment([at(8.0, 6.4), at(8.0, 9.6)], thick));
                painter.circle_filled(at(8.0, 11.4), (0.95 * g).max(0.9), color);
            }
            // 眼睛：上下两段弧构成的梭形 + 实心瞳孔
            Self::Eye => {
                let n = 18;
                let mut pts = Vec::with_capacity(n * 2 + 2);
                for i in 0..=n {
                    let t = i as f32 / n as f32;
                    let x = 1.9 + t * 12.2;
                    pts.push(at(x, 8.0 - 3.5 * (t * std::f32::consts::PI).sin()));
                }
                for i in (0..=n).rev() {
                    let t = i as f32 / n as f32;
                    let x = 1.9 + t * 12.2;
                    pts.push(at(x, 8.0 + 3.5 * (t * std::f32::consts::PI).sin()));
                }
                painter.add(Shape::closed_line(pts, st));
                painter.circle_filled(at(8.0, 8.0), 1.9 * g, color);
            }
            Self::Close => {
                painter.add(Shape::line_segment([at(4.6, 4.6), at(11.4, 11.4)], st));
                painter.add(Shape::line_segment([at(11.4, 4.6), at(4.6, 11.4)], st));
            }
            Self::Plus => {
                painter.add(Shape::line_segment([at(8.0, 3.6), at(8.0, 12.4)], thick));
                painter.add(Shape::line_segment([at(3.6, 8.0), at(12.4, 8.0)], thick));
            }
            // 垃圾桶：盖子 + 提手 + 桶身 + 两道竖线
            Self::Trash => {
                painter.add(Shape::line_segment([at(2.8, 4.6), at(13.2, 4.6)], st));
                painter.add(Shape::line(
                    vec![at(6.2, 4.6), at(6.2, 2.8), at(9.8, 2.8), at(9.8, 4.6)],
                    st,
                ));
                painter.add(Shape::line(
                    vec![
                        at(4.3, 4.6),
                        at(4.9, 13.4),
                        at(11.1, 13.4),
                        at(11.7, 4.6),
                    ],
                    st,
                ));
                painter.add(Shape::line_segment([at(6.6, 6.8), at(6.9, 11.4)], st));
                painter.add(Shape::line_segment([at(9.4, 6.8), at(9.1, 11.4)], st));
            }
            Self::ChevronDown => {
                painter.add(Shape::line(
                    vec![at(4.6, 6.4), at(8.0, 9.9), at(11.4, 6.4)],
                    st,
                ));
            }
            Self::ChevronRight => {
                painter.add(Shape::line(
                    vec![at(6.4, 4.6), at(9.9, 8.0), at(6.4, 11.4)],
                    st,
                ));
            }
            // 图片占位：圆角框 + 太阳 + 两座山
            Self::Image => {
                painter.rect_stroke(
                    Rect::from_min_max(at(2.4, 3.6), at(13.6, 12.4)),
                    2.0 * g,
                    st,
                    eframe::egui::StrokeKind::Inside,
                );
                painter.circle_filled(at(5.9, 6.6), 1.05 * g, color);
                painter.add(Shape::line(
                    vec![
                        at(3.4, 11.6),
                        at(6.6, 8.4),
                        at(8.8, 10.6),
                        at(10.4, 9.0),
                        at(12.6, 11.6),
                    ],
                    st,
                ));
            }
            // 带圈的 i
            // 齿轮：一个圆环 + 八根短齿，线宽和 Info 一致
            Self::Settings => {
                painter.circle_stroke(c, 3.4 * g, st);
                for i in 0..8 {
                    let a = std::f32::consts::TAU * i as f32 / 8.0 + 0.3927;
                    let (si, co) = a.sin_cos();
                    painter.add(Shape::line_segment(
                        [
                            at(8.0 + co * 4.9, 8.0 + si * 4.9),
                            at(8.0 + co * 6.4, 8.0 + si * 6.4),
                        ],
                        thick,
                    ));
                }
            }
            Self::Info => {
                painter.circle_stroke(c, 6.0 * g, st);
                painter.circle_filled(at(8.0, 5.2), 0.95 * g, color);
                painter.add(Shape::line_segment([at(8.0, 7.6), at(8.0, 11.2)], thick));
            }
            // 太阳：一个圆 + 八根射线
            Self::Sun => {
                painter.circle_stroke(c, 3.1 * g, st);
                for i in 0..8 {
                    let a = std::f32::consts::TAU * i as f32 / 8.0;
                    let (s, co) = a.sin_cos();
                    painter.add(Shape::line_segment(
                        [
                            at(8.0 + co * 4.6, 8.0 + s * 4.6),
                            at(8.0 + co * 6.6, 8.0 + s * 6.6),
                        ],
                        st,
                    ));
                }
            }
            // 月亮：两段外弧夹出来的月牙（描边版）
            Self::Moon => {
                let n = 20;
                let mut pts = Vec::with_capacity(n * 2 + 2);
                let (ax, ay, r) = (7.6f32, 8.0f32, 5.2f32);
                let (bx, by) = (11.4f32, 8.0f32);
                for i in 0..=n {
                    let t = i as f32 / n as f32;
                    let a = (60.0 + t * 240.0f32).to_radians();
                    pts.push(at(ax + r * a.cos(), ay + r * a.sin()));
                }
                for i in (0..=n).rev() {
                    let t = i as f32 / n as f32;
                    let a = (60.0 + t * 240.0f32).to_radians();
                    pts.push(at(bx + r * a.cos(), by + r * a.sin()));
                }
                painter.add(Shape::closed_line(pts, st));
            }
            Self::ChevronLeft => {
                painter.add(Shape::line(
                    vec![at(9.6, 4.6), at(6.1, 8.0), at(9.6, 11.4)],
                    st,
                ));
            }
            Self::Upload => {
                // 上箭头 + 托盘
                painter.add(Shape::line_segment([at(8.0, 10.4), at(8.0, 3.4)], st));
                painter.add(Shape::line(
                    vec![at(5.1, 6.3), at(8.0, 3.3), at(10.9, 6.3)],
                    st,
                ));
                painter.add(Shape::line(
                    vec![at(2.8, 10.4), at(2.8, 13.2), at(13.2, 13.2), at(13.2, 10.4)],
                    st,
                ));
            }
            Self::Expand => {
                for (xs, ys) in [
                    ([3.0, 3.0, 6.4], [6.4, 3.0, 3.0]),
                    ([9.6, 13.0, 13.0], [3.0, 3.0, 6.4]),
                    ([3.0, 3.0, 6.4], [9.6, 13.0, 13.0]),
                    ([9.6, 13.0, 13.0], [13.0, 13.0, 9.6]),
                ] {
                    painter.add(Shape::line(
                        vec![at(xs[0], ys[0]), at(xs[1], ys[1]), at(xs[2], ys[2])],
                        st,
                    ));
                }
            }
            Self::Collapse => {
                for (xs, ys) in [
                    ([2.8, 6.3, 6.3], [6.4, 6.4, 3.0]),
                    ([9.7, 9.7, 13.2], [3.0, 6.4, 6.4]),
                    ([2.8, 6.3, 6.3], [9.6, 9.6, 13.0]),
                    ([9.7, 9.7, 13.2], [13.0, 9.6, 9.6]),
                ] {
                    painter.add(Shape::line(
                        vec![at(xs[0], ys[0]), at(xs[1], ys[1]), at(xs[2], ys[2])],
                        st,
                    ));
                }
            }
            Self::Sliders => {
                for (y, kx) in [(3.8f32, 5.6f32), (8.0, 10.6), (12.2, 4.6)] {
                    painter.add(Shape::line_segment([at(2.4, y), at(13.6, y)], st));
                    painter.circle_filled(at(kx, y), 1.45 * g, color);
                }
            }
            Self::Resize => {
                // 设计稿：圆角卡片 + 两条短横线
                painter.rect_stroke(
                    Rect::from_min_max(at(2.6, 3.4), at(13.4, 12.6)),
                    2.2 * g,
                    st,
                    eframe::egui::StrokeKind::Inside,
                );
                painter.add(Shape::line_segment([at(5.2, 7.1), at(10.8, 7.1)], st));
                painter.add(Shape::line_segment([at(5.2, 9.5), at(8.8, 9.5)], st));
            }
            Self::Droplet => {
                painter.circle_stroke(at(8.0, 10.0), 3.5 * g, st);
                painter.add(Shape::line(
                    vec![at(8.0, 2.4), at(4.9, 8.2)],
                    st,
                ));
                painter.add(Shape::line(
                    vec![at(8.0, 2.4), at(11.1, 8.2)],
                    st,
                ));
            }
            Self::SortFilter => {
                // 左：向下箭头；右：三条由长到短的横线
                painter.add(Shape::line_segment([at(4.2, 3.2), at(4.2, 11.2)], st));
                painter.add(Shape::line(
                    vec![at(2.2, 9.2), at(4.2, 12.4), at(6.2, 9.2)],
                    st,
                ));
                for (y, x1) in [(4.2f32, 14.0f32), (8.0, 12.4), (11.8, 10.8)] {
                    painter.add(Shape::line_segment([at(8.0, y), at(x1, y)], st));
                }
            }
            Self::Corners => {
                // 四个角的短折线（压缩）
                for (xs, ys) in [
                    ([3.2, 3.2, 7.0], [7.0, 3.2, 3.2]),
                    ([9.0, 12.8, 12.8], [3.2, 3.2, 7.0]),
                    ([3.2, 3.2, 7.0], [9.0, 12.8, 12.8]),
                    ([9.0, 12.8, 12.8], [12.8, 12.8, 9.0]),
                ] {
                    painter.add(Shape::line(
                        vec![at(xs[0], ys[0]), at(xs[1], ys[1]), at(xs[2], ys[2])],
                        st,
                    ));
                }
            }
            Self::Pause => {
                painter.rect_filled(
                    Rect::from_min_max(at(5.2, 3.6), at(7.3, 12.4)),
                    1.1 * g,
                    color,
                );
                painter.rect_filled(
                    Rect::from_min_max(at(8.7, 3.6), at(10.8, 12.4)),
                    1.1 * g,
                    color,
                );
            }
        }
    }

    /// 以 `center` 为中心、边长 `size` 绘制（按钮、徽章里最常用的入口）
    pub fn paint_centered(self, painter: &Painter, center: Pos2, size: f32, color: Color32) {
        self.paint(
            painter,
            Rect::from_center_size(center, Vec2::splat(size)),
            color,
        );
    }
}
