//! 区块图标：内嵌 SVG 源文件，用 resvg 光栅化成「白色 + alpha 覆盖率」纹理，
//! 绘制时再用主题色染色（`painter.image(..., tint)`），所以换强调色不用重新光栅化。
//!
//! 光栅化固定 72px（显示约 18pt 的 4 倍超采样），缩小时线性过滤，边缘够干净。

use eframe::egui::{self, Color32, ColorImage, TextureHandle, TextureOptions};

/// 右侧区块的五个图标（渲染好的贴图）
#[derive(Clone)]
pub struct CardIcons {
    pub compress: TextureHandle,
    pub resize: TextureHandle,
    pub watermark: TextureHandle,
    pub output: TextureHandle,
    pub other: TextureHandle,
}

const COMPRESS: &str = include_str!("../assets/icons/compress.svg");
const RESIZE: &str = include_str!("../assets/icons/resize.svg");
const WATERMARK: &str = include_str!("../assets/icons/watermark.svg");
const OUTPUT: &str = include_str!("../assets/icons/output.svg");
const OTHER: &str = include_str!("../assets/icons/other.svg");

fn rasterize(ctx: &egui::Context, name: &str, svg: &str) -> Option<TextureHandle> {
    let tree = resvg::usvg::Tree::from_str(svg, &resvg::usvg::Options::default()).ok()?;
    let w = 72usize;
    let h = 72usize;
    let mut pixmap = resvg::tiny_skia::Pixmap::new(w as u32, h as u32)?;
    let size = tree.size();
    if size.width() <= 0.0 || size.height() <= 0.0 {
        return None;
    }
    let sx = w as f32 / size.width();
    let sy = h as f32 / size.height();
    resvg::render(
        &tree,
        resvg::tiny_skia::Transform::from_scale(sx, sy),
        &mut pixmap.as_mut(),
    );
    // 源图是黑色描边；只取 alpha 做成白色覆盖率，染色交给绘制时
    let pixels: Vec<Color32> = pixmap
        .data()
        .chunks_exact(4)
        .map(|c| Color32::from_white_alpha(c[3]))
        .collect();
    let image = ColorImage::new([w, h], pixels);
    Some(ctx.load_texture(name, image, TextureOptions::LINEAR))
}

impl CardIcons {
    pub fn load(ctx: &egui::Context) -> Self {
        let blank = || {
            ctx.load_texture(
                "sprypic-icon-blank",
                ColorImage::new([1, 1], vec![Color32::TRANSPARENT]),
                TextureOptions::LINEAR,
            )
        };
        Self {
            compress: rasterize(ctx, "sprypic-icon-compress", COMPRESS).unwrap_or_else(blank),
            resize: rasterize(ctx, "sprypic-icon-resize", RESIZE).unwrap_or_else(blank),
            watermark: rasterize(ctx, "sprypic-icon-watermark", WATERMARK).unwrap_or_else(blank),
            output: rasterize(ctx, "sprypic-icon-output", OUTPUT).unwrap_or_else(blank),
            other: rasterize(ctx, "sprypic-icon-other", OTHER).unwrap_or_else(blank),
        }
    }
}
