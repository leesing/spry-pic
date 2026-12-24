//! PNG 两档编码：无损优化 + 调色板量化。
//!
//! 两条路最后都交给 oxipng 收尾（libdeflate 重压 + 行滤波 / 色彩类型 / 位深 /
//! 调色板归约），区别只在像素从哪来：
//!   - 无损档：原始像素直接交过去，一个像素都不改，只压得更紧；
//!   - 有损档：先把全图量化到 N 色调色板，再以索引色交给 oxipng。
//!            结果仍然是 PNG，透明通道照旧保留。
//!
//! 量化是自己写的（`crate::quant`：中位切分 + k-means 精修），
//! 映射与抖动交给 `quantette`（MIT/Apache-2.0）：它的最近邻是 SIMD 实现的，
//! 抖动在 Oklab 空间做误差扩散。
//!
//! 之前试过 `imagequant`（libimagequant 的移植），但它是 GPL-3.0，闭源分发会有
//! 传染问题，所以换掉了；换成的 MIT 量化器（quantette 内置的 Wu）在色彩平滑的图上
//! 又只能给出 58 色（直方图在 Oklab 空间只有 8192 格），要 192 色就得到 58 色。
//! 具体来龙去脉见 `crate::quant` 的模块注释。
//!
//! 参数是量出来的（3840×2400 壁纸，9.2 M 像素，原文件 2.42 MB）：
//!
//! | 配置                     | 体积    | 耗时    |
//! |--------------------------|---------|---------|
//! | 旧实现 zlib 9 + 自适应滤波 | 2.55 MB | 3.1 s   |
//! | 级别 9 + 4 种滤波         | 2.29 MB | 2.9 s   |
//! | **级别 10 + 2 种滤波**    | 2.10 MB | 6.2 s   |
//! | 级别 12 + 2 种滤波        | 2.02 MB | 16.7 s  |
//! | 级别 12 + 6 种滤波        | 1.98 MB | 23.5 s  |
//!
//! 级别 10 再往上，时间翻 2~4 倍只换 2%~6% 体积，不值。

use image::{DynamicImage, GenericImageView};

use crate::i18n::{t, tf};
use palette::Srgb;
use quantette::{
    dither::FloydSteinberg, ImageRef, PaletteBuf, PaletteSize, Pipeline, QuantizeMethod,
};
use std::cell::Cell;
use std::collections::HashMap;

thread_local! {
    /// 当前线程 PNG 压缩强度（0 快速 / 1 标准 / 2 极致），由 `encode::run_at` 用守卫设置
    static EFFORT: Cell<u8> = const { Cell::new(1) };
}

pub struct EffortGuard(u8);

impl Drop for EffortGuard {
    fn drop(&mut self) {
        EFFORT.with(|c| c.set(self.0));
    }
}

/// 设置当前线程的 PNG 压缩强度；离开作用域自动恢复。
pub fn set_effort(effort: u8) -> EffortGuard {
    let prev = EFFORT.with(|c| c.replace(effort.min(2)));
    EffortGuard(prev)
}

fn current_effort() -> u8 {
    EFFORT.with(|c| c.get())
}

/// oxipng 重压用的 deflate 级别。12 比 10 慢 2.7 倍、只小 4%，这里取 10。
const DEFLATE_LEVEL: u8 = 10;

/// PNG 索引色的调色板最多 256 项。
const PALETTE_LIMIT: usize = 256;

/// alpha 档数上限。档位越多软边越细腻，但 RGB 色数得从同一个 256 里让出位置。
const MAX_ALPHA_LEVELS: usize = 16;

/// 误差扩散强度：把量化误差往邻居扩散多少，用来打散渐变里的色阶。
///
/// 实测（6 张 4K 语料、192 色、平均 PSNR 与 PNG 总体积）：
///
/// | 强度 | PSNR | 体积 |
/// |---|---|---|
/// | 0（不抖动） | 40.59 dB | 6.88 MB |
/// | **0.50** | **39.92 dB** | **10.03 MB** |
/// | 0.80 | 38.90 dB | 11.93 MB |
/// | 0.875（库的默认值） | 38.43 dB | 12.46 MB |
///
/// 轻压（libimagequant，抖动开满）是 39.70 dB / 12.41 MB。
/// 取 0.50 的话，画质比它略好、体积小 19%；再往上走，每 0.1 强度都要多付
/// 1 MB 体积去换零点几 dB，不划算。
const DITHER_DIFFUSION: f32 = 0.5;

pub struct Encoded {
    pub bytes: Vec<u8>,
    /// 实际用到的调色板色数；`None` 表示无损档
    pub colors: Option<u16>,
}

/// 质量档 → 调色板色数。
///
/// `quality = 100` 走无损档，所以这里最大只到 254。换算就是 `q × 2.56`：
/// 75 档正好 192 色，和轻压默认的量化色数一致，两边横向比时口径能对上。
pub fn colors_for_quality(q: u8) -> u16 {
    let q = q.min(99) as f32;
    (q * 2.56).round().clamp(2.0, 254.0) as u16
}

/// 按质量档编码：100 走无损，其余按 `colors_for_quality` 量化。
pub fn encode(img: &DynamicImage, quality: u8) -> Result<Encoded, String> {
    if quality >= 100 {
        Ok(Encoded {
            bytes: encode_lossless(img)?,
            colors: None,
        })
    } else {
        encode_palette(img, colors_for_quality(quality))
    }
}

/// 无损档：像素原样交给 oxipng，只做可逆的归约（RGBA→RGB、真灰→灰度、
/// ≤256 色→索引色）和更紧的 deflate。
///
/// 用 oxipng preset 3（和 Caesium 默认无损档相同的组合：NONE/SUB/Entropy/Bigrams/BigEnt/Brute
/// 多策略试压 + libdeflate 级别 11），比原先「级别 10 + 2 种滤波」明显更小。
/// 实测真实 PNG（照片 / 印章 / 截图 共约 7.5 MB）：总体积再小 3.3 个百分点
/// （15888523.png 1555K→1453K、微信图片 139.6K→127.6K、小鹤 25.7K→24.3K），
/// 已经用 oxipng 优化过的 PNG 还能再省 4%~6%；耗时约 2~3 倍（16MP RGBA 约 11s）。
///
/// `optimize_alpha = true`：alpha=0 的不可见像素 RGB 允许清成统一值（显示结果完全一致），
/// 对带透明底的印章 / logo 多省 10% 上下（分公司公章 240K→207K）。
pub fn encode_lossless(img: &DynamicImage) -> Result<Vec<u8>, String> {
    if crate::encode::cancelled() {
        return Err(String::from(crate::encode::CANCELLED));
    }
    let (w, h, color, depth, data) = planes(img);
    let raw = oxipng::RawImage::new(w, h, color, depth, data)
        .map_err(|e| tf("PNG 编码失败：{}", &[&e]))?;

    let preset = match current_effort() {
        0 => 1, // 快速：libdeflate 10 + NONE/Bigrams
        2 => 5, // 极致：关闭快速评估 + Brute 8 行 + libdeflate 12
        _ => 3, // 标准：NONE/SUB/Entropy/Bigrams/BigEnt/Brute 3 行 + libdeflate 11
    };
    let mut opts = oxipng::Options::from_preset(preset);
    opts.interlace = Some(false);
    opts.optimize_alpha = true;
    raw.create_optimized_png(&opts)
        .map_err(|e| tf("PNG 编码失败：{}", &[&e]))
}

/// 有损档：量化到 `colors` 色调色板。
pub fn encode_palette(img: &DynamicImage, colors: u16) -> Result<Encoded, String> {
    if crate::encode::cancelled() {
        return Err(String::from(crate::encode::CANCELLED));
    }
    let rgba = img.to_rgba8();
    let (w, h) = rgba.dimensions();
    let raw = rgba.as_raw();
    let n = (w as usize) * (h as usize);
    if n == 0 {
        return Err(String::from(t("图片尺寸为 0，无法编码")));
    }

    // 带透明的图必须把 alpha 也算进预算：调色板每项只能带一个 alpha 值，
    // 而总项数上限 256，所以「RGB 色数 × alpha 档数」不能超过 256。
    let (alpha_lut, level_count, level_alpha) = alpha_levels(raw);
    let budget = (PALETTE_LIMIT / level_count.max(1)).clamp(2, PALETTE_LIMIT);
    let k = (colors.clamp(2, 256) as usize).min(budget);

    // 图本来就只有那么几种颜色（截图、图标、图表），一个像素都不该动：
    // 直接把真实颜色列成调色板，比任何量化算法都准。
    if let Some(out) = exact_palette(w, h, raw, &alpha_lut, &level_alpha, k) {
        return Ok(out);
    }
    if crate::encode::cancelled() {
        return Err(String::from(crate::encode::CANCELLED));
    }

    // 真有那么多颜色才量化：调色板由自研的中位切分算（能切满用户要的色数），
    // 映射与抖动交给 quantette
    let rgb: Vec<Srgb<u8>> = raw
        .chunks_exact(4)
        .map(|p| Srgb::new(p[0], p[1], p[2]))
        .collect();
    let palette = crate::quant::median_cut(&rgb, k);
    if palette.is_empty() {
        return Err(String::from(t("PNG 量化失败：算不出调色板")));
    }
    if crate::encode::cancelled() {
        return Err(String::from(crate::encode::CANCELLED));
    }
    let palette_buf = PaletteBuf::new(
        palette
            .iter()
            .map(|c| Srgb::new(c[0], c[1], c[2]))
            .collect(),
    )
    .map_err(|e| tf("PNG 量化失败：{}", &[&e]))?;

    let view =
        ImageRef::new(w, h, rgb.as_slice()).map_err(|e| tf("PNG 量化失败：{}", &[&e]))?;
    let indexed = Pipeline::new()
        .palette_size(PaletteSize::from_u16_clamped(palette_buf.len() as u16))
        .ditherer(FloydSteinberg::with_error_diffusion(DITHER_DIFFUSION).unwrap_or_else(FloydSteinberg::new))
        .quantize_method(QuantizeMethod::from(palette_buf))
        .input_image(view)
        .output_srgb8_indexed_image();

    let pal = indexed.palette();
    let idx = indexed.indices();
    if pal.is_empty() || idx.len() != n {
        return Err(String::from(t("PNG 量化失败：量化器没有返回结果")));
    }

    // 量化器给出的调色板里可能有从没被用上的项，剪掉并把索引压紧
    let mut used = vec![false; pal.len()];
    for &i in idx {
        used[i as usize] = true;
    }
    let mut remap = vec![0u8; pal.len()];
    let mut compact: Vec<(u8, u8, u8)> = Vec::with_capacity(pal.len());
    for (i, u) in used.iter().enumerate() {
        if *u {
            remap[i] = compact.len() as u8;
            let c = pal[i];
            compact.push((c.red, c.green, c.blue));
        }
    }

    // 最终调色板项 = (RGB 色, alpha 档)。项数天然 ≤ k × 档数 ≤ 256。
    let mut pair_of: HashMap<u16, u8> = HashMap::new();
    let mut palette: Vec<oxipng::RGBA8> = Vec::new();
    let mut indices: Vec<u8> = vec![0u8; n];
    for i in 0..n {
        let rgb_id = remap[idx[i] as usize];
        let level = alpha_lut[raw[i * 4 + 3] as usize];
        let key = ((rgb_id as u16) << 4) | level as u16;
        let pid = match pair_of.get(&key) {
            Some(&p) => p,
            None => {
                let p = palette.len() as u8;
                let (r, g, b) = compact[rgb_id as usize];
                palette.push(oxipng::RGBA8::new(r, g, b, level_alpha[level as usize]));
                pair_of.insert(key, p);
                p
            }
        };
        indices[i] = pid;
    }

    if crate::encode::cancelled() {
        return Err(String::from(crate::encode::CANCELLED));
    }
    let used_colors = palette.len() as u16;
    let bytes = encode_indexed(w, h, palette, indices)?;
    Ok(Encoded {
        bytes,
        colors: Some(used_colors),
    })
}

/// 把索引色图交给 oxipng 收尾。
fn encode_indexed(
    w: u32,
    h: u32,
    palette: Vec<oxipng::RGBA8>,
    indices: Vec<u8>,
) -> Result<Vec<u8>, String> {
    if crate::encode::cancelled() {
        return Err(String::from(crate::encode::CANCELLED));
    }
    let raw = oxipng::RawImage::new(
        w,
        h,
        oxipng::ColorType::Indexed { palette },
        oxipng::BitDepth::Eight,
        indices,
    )
    .map_err(|e| tf("PNG 编码失败：{}", &[&e]))?;

    // 索引色只有「不滤波」一种合理选择：索引值本身没有空间相关性，
    // 对它做 Sub/Paeth 只会把可压缩的重复模式打散
    let mut opts = options(&[oxipng::FilterStrategy::NONE]);
    // 这一档本来就有损，全透明像素的 RGB 随便改，能再省一点
    opts.optimize_alpha = true;
    raw.create_optimized_png(&opts)
        .map_err(|e| tf("PNG 编码失败：{}", &[&e]))
}

/// 颜色本来就够少时的精确路径：把真实颜色直接列成调色板，一个像素都不改。
///
/// 超过 `k` 种颜色就放弃（返回 `None`），交给量化器。
fn exact_palette(
    w: u32,
    h: u32,
    raw: &[u8],
    alpha_lut: &[u8; 256],
    level_alpha: &[u8],
    k: usize,
) -> Option<Encoded> {
    let n = (w as usize) * (h as usize);
    let mut ids: HashMap<u32, u8> = HashMap::new();
    let mut palette: Vec<oxipng::RGBA8> = Vec::new();
    let mut indices: Vec<u8> = vec![0u8; n];

    for i in 0..n {
        if i & 0xFFFF == 0 && crate::encode::cancelled() {
            return None;
        }
        let px = &raw[i * 4..i * 4 + 4];
        let level = alpha_lut[px[3] as usize];
        // key 装得下：24 位颜色 + 4 位档位
        let key = (u32::from(px[0]) << 16) | (u32::from(px[1]) << 8) | u32::from(px[2]);
        let key = (key << 4) | u32::from(level);
        let pid = match ids.get(&key) {
            Some(&id) => id,
            None => {
                if palette.len() >= k {
                    return None;
                }
                let id = palette.len() as u8;
                palette.push(oxipng::RGBA8::new(
                    px[0],
                    px[1],
                    px[2],
                    level_alpha[level as usize],
                ));
                ids.insert(key, id);
                id
            }
        };
        indices[i] = pid;
    }

    Some(Encoded {
        bytes: encode_indexed(w, h, palette.clone(), indices).ok()?,
        colors: Some(palette.len() as u16),
    })
}

/// oxipng 的公共选项：不做交错、用 libdeflate 重压，其余归约保持默认（全开）。
fn options(filters: &[oxipng::FilterStrategy]) -> oxipng::Options {
    let mut o = oxipng::Options::default();
    // 交错 PNG 要分几次才能画完，只对网页渐进显示有意义，本地文件徒增体积
    o.interlace = Some(false);
    let level = match current_effort() {
        0 => 5,
        2 => 12,
        _ => DEFLATE_LEVEL,
    };
    o.deflater = oxipng::Deflater::Libdeflater { compression: level };
    o.filters = filters.iter().cloned().collect();
    o
}

/// 把 `DynamicImage` 摊成 oxipng 要的「像素 + 色彩类型 + 位深」。
///
/// 直接按原色彩类型交出去，不让它先转成 RGBA：灰度图少两个通道、
/// 不透明图少一个通道，既省内存也能让 deflate 少跑一遍无用数据。
fn planes(img: &DynamicImage) -> (u32, u32, oxipng::ColorType, oxipng::BitDepth, Vec<u8>) {
    use image::DynamicImage as D;
    use oxipng::{BitDepth, ColorType};

    let (w, h) = img.dimensions();
    let gray = ColorType::Grayscale {
        transparent_shade: None,
    };
    let rgb = ColorType::RGB {
        transparent_color: None,
    };

    match img {
        D::ImageLuma8(b) => (w, h, gray, BitDepth::Eight, b.as_raw().clone()),
        D::ImageLumaA8(b) => (
            w,
            h,
            ColorType::GrayscaleAlpha,
            BitDepth::Eight,
            b.as_raw().clone(),
        ),
        D::ImageRgb8(b) => (w, h, rgb, BitDepth::Eight, b.as_raw().clone()),
        D::ImageRgba8(b) => (w, h, ColorType::RGBA, BitDepth::Eight, b.as_raw().clone()),
        // 16 位不能降到 8 位，否则「无损」就名不副实了；PNG 里的多字节整数是大端
        D::ImageLuma16(b) => (w, h, gray, BitDepth::Sixteen, be16(b.as_raw())),
        D::ImageLumaA16(b) => (
            w,
            h,
            ColorType::GrayscaleAlpha,
            BitDepth::Sixteen,
            be16(b.as_raw()),
        ),
        D::ImageRgb16(b) => (w, h, rgb, BitDepth::Sixteen, be16(b.as_raw())),
        D::ImageRgba16(b) => (w, h, ColorType::RGBA, BitDepth::Sixteen, be16(b.as_raw())),
        // 32 位浮点不是 PNG 的常客（HDR 预览），落到 8 位处理
        _ => {
            let b = img.to_rgba8();
            (w, h, ColorType::RGBA, BitDepth::Eight, b.into_raw())
        }
    }
}

fn be16(raw: &[u16]) -> Vec<u8> {
    let mut out = Vec::with_capacity(raw.len() * 2);
    for v in raw {
        out.extend_from_slice(&v.to_be_bytes());
    }
    out
}

/// 把 alpha 通道压成有限档位。
///
/// PNG 的索引色调色板每项只能带一个 alpha 值，而调色板总共最多 256 项，
/// 所以带透明的图必须把 alpha 也当成一维来分配预算。这里取出现次数最多的
/// 若干个 alpha 值当档位代表，其余像素就近归档。
///
/// 返回 (查表, 实际用到的档数, 档位代表值)。
fn alpha_levels(raw: &[u8]) -> ([u8; 256], usize, Vec<u8>) {
    let mut hist = [0u32; 256];
    for p in raw.chunks_exact(4) {
        hist[p[3] as usize] += 1;
    }

    let mut present: Vec<u8> = (0..=255u8).filter(|&v| hist[v as usize] > 0).collect();
    if present.is_empty() {
        present.push(255);
    }

    // 取出现次数最多的若干个值当档位代表
    let mut reps = present.clone();
    reps.sort_unstable_by_key(|&v| std::cmp::Reverse(hist[v as usize]));
    reps.truncate(MAX_ALPHA_LEVELS);
    reps.sort_unstable();

    // 每个 alpha 值归到最近的档位
    let mut lut = [0u8; 256];
    for v in 0..256usize {
        let mut best = 0usize;
        let mut best_d = u32::MAX;
        for (i, &r) in reps.iter().enumerate() {
            let d = (v as i32 - r as i32).unsigned_abs();
            if d < best_d {
                best_d = d;
                best = i;
            }
        }
        lut[v] = best as u8;
    }

    // 实际用到的档位数（没被任何像素用到的档位不占预算）
    let mut used = [false; MAX_ALPHA_LEVELS];
    for p in raw.chunks_exact(4) {
        used[lut[p[3] as usize] as usize] = true;
    }
    let level_count = used.iter().filter(|u| **u).count().max(1);

    (lut, level_count, reps)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    /// 平滑渐变：既能压得动，又有一堆颜色，无损档用它测体积
    fn gradient(w: u32, h: u32) -> DynamicImage {
        let img = image::RgbImage::from_fn(w, h, |x, y| {
            image::Rgb([
                (x * 255 / w.max(1)) as u8,
                (y * 255 / h.max(1)) as u8,
                ((x + y) * 255 / (w + h).max(1)) as u8,
            ])
        });
        DynamicImage::ImageRgb8(img)
    }

    /// 逐像素白噪声：相邻像素互不相关，PNG 的行滤波拿它没办法
    fn noise(x: u32, y: u32) -> i32 {
        let mut h = x.wrapping_mul(0x9E37_79B1) ^ y.wrapping_mul(0x85EB_CA77);
        h ^= h >> 15;
        h = h.wrapping_mul(0x2545_F491);
        h ^= h >> 13;
        (h % 61) as i32 - 30
    }

    /// 照片类内容：平滑底色叠高频噪声，还原「无损压不动、量化压得动」的特性。
    ///
    /// 注意这是**最不利**的合成样本：真照片里噪声幅度远小于结构，量化后索引图
    /// 还有大量空间相关性能被 deflate 吃掉，实测省 40%~50%；这里只能省一成多。
    fn photo(w: u32, h: u32) -> DynamicImage {
        let img = image::RgbImage::from_fn(w, h, |x, y| {
            let n = noise(x, y);
            let f = |v: i32| v.clamp(0, 255) as u8;
            image::Rgb([
                f((x * 255 / w.max(1)) as i32 + n),
                f((y * 255 / h.max(1)) as i32 + n / 2),
                f((((x + y) / 2) % 256) as i32 + n / 3),
            ])
        });
        DynamicImage::ImageRgb8(img)
    }

    /// 平涂图形（截图、图表）：颜色本来就少
    fn flat_graphic(w: u32, h: u32) -> DynamicImage {
        let palette = [
            [250, 250, 250],
            [40, 44, 52],
            [220, 60, 60],
            [60, 160, 90],
            [70, 110, 220],
            [240, 200, 60],
        ];
        let img = image::RgbImage::from_fn(w, h, |x, y| {
            let i = ((x / 40) as usize + (y / 30) as usize) % palette.len();
            image::Rgb(palette[i])
        });
        DynamicImage::ImageRgb8(img)
    }

    fn decode(bytes: &[u8]) -> DynamicImage {
        image::load_from_memory_with_format(bytes, image::ImageFormat::Png).expect("输出应当能解码")
    }

    #[test]
    fn quality_maps_to_palette_size() {
        assert_eq!(colors_for_quality(75), 192);
        assert_eq!(colors_for_quality(50), 128);
        assert_eq!(colors_for_quality(10), 26);
        // 100 档其实走无损，这里只是保证不越界
        assert!(colors_for_quality(100) <= 254);
    }

    #[test]
    fn lossless_keeps_every_pixel() {
        let img = gradient(240, 160);
        let raw_len = 240 * 160 * 3;
        let bytes = encode_lossless(&img).unwrap();

        assert!(
            bytes.len() < raw_len,
            "渐变图应当压得动：{} vs {}",
            bytes.len(),
            raw_len
        );
        assert_eq!(
            decode(&bytes).to_rgba8(),
            img.to_rgba8(),
            "无损档不能动任何一个像素"
        );
    }

    #[test]
    fn lossless_keeps_alpha() {
        let mut img = image::RgbaImage::from_fn(160, 120, |x, _| {
            image::Rgba([(x % 256) as u8, 90, 40, 255])
        });
        // 一块半透明区域：量化/归约都不能把它变成不透明
        for y in 0..40 {
            for x in 0..40 {
                img.put_pixel(x, y, image::Rgba([200, 30, 30, 128]));
            }
        }
        let src = DynamicImage::ImageRgba8(img);
        let bytes = encode_lossless(&src).unwrap();
        assert_eq!(decode(&bytes).to_rgba8(), src.to_rgba8());
    }

    /// 无损档允许清掉 alpha=0 的不可见 RGB：可见像素必须逐字节不变、alpha 不变，
    /// 但透明区域杂色清成单一值后体积明显变小
    #[test]
    fn lossless_clears_invisible_rgb_in_transparent_area() {
        let img = image::RgbaImage::from_fn(240, 180, |x, y| {
            if x < 60 && y < 60 {
                image::Rgba([200, 40, 40, 255])
            } else if (x + y) % 2 == 0 {
                image::Rgba([(x * 37 % 256) as u8, (y * 53 % 256) as u8, 200, 0])
            } else {
                image::Rgba([0, 0, 0, 0])
            }
        });
        let src = DynamicImage::ImageRgba8(img.clone());
        let bytes = encode_lossless(&src).unwrap();
        let back = decode(&bytes).to_rgba8();
        let mut opaque_clear: HashSet<[u8; 3]> = HashSet::new();
        for (p0, p1) in img.pixels().zip(back.pixels()) {
            assert_eq!(p0.0[3], p1.0[3], "alpha 不能变");
            if p0.0[3] > 0 {
                assert_eq!(p0.0, p1.0, "可见像素必须逐字节一致");
            } else {
                opaque_clear.insert([p1.0[0], p1.0[1], p1.0[2]]);
            }
        }
        assert!(
            opaque_clear.len() <= 1,
            "全透明像素的 RGB 应被清成统一值，实际有 {} 种",
            opaque_clear.len()
        );
        assert!(
            bytes.len() < 20 * 1024,
            "透明区杂色清掉后应显著变小，实际 {} 字节",
            bytes.len()
        );
    }

    #[test]
    fn palette_stays_within_the_color_budget() {
        let img = photo(300, 200);
        for budget in [16u16, 64, 192] {
            let out = encode_palette(&img, budget).unwrap();
            assert!(
                out.colors.unwrap_or(0) <= budget,
                "量化到 {} 色，超过预算 {}",
                out.colors.unwrap_or(0),
                budget
            );

            let back = decode(&out.bytes).to_rgba8();
            let unique: HashSet<[u8; 4]> = back.pixels().map(|p| p.0).collect();
            assert!(
                unique.len() <= budget as usize,
                "解码回来有 {} 种颜色，超过预算 {}",
                unique.len(),
                budget
            );
        }
    }

    /// 截图类：色数本来就在预算内，量化必须一个像素都不改
    #[test]
    fn palette_keeps_flat_graphics_exact() {
        let img = flat_graphic(240, 180);
        let out = encode_palette(&img, 16).unwrap();
        assert_eq!(
            decode(&out.bytes).to_rgba8(),
            img.to_rgba8(),
            "16 色预算装得下 6 种颜色，不该有任何误差"
        );
    }

    /// 带透明的图：alpha 必须保住，且调色板项数不能超过 256
    #[test]
    fn palette_keeps_transparency() {
        let mut img = image::RgbaImage::from_fn(200, 150, |x, _y| {
            if x < 100 {
                image::Rgba([200, 30, 30, 255])
            } else {
                image::Rgba([30, 30, 200, 0])
            }
        });
        // 半透明的一小块
        for y in 60..90 {
            for x in 60..90 {
                img.put_pixel(x, y, image::Rgba([20, 200, 90, 128]));
            }
        }
        let src = DynamicImage::ImageRgba8(img);
        let out = encode_palette(&src, 64).unwrap();
        assert!(out.colors.unwrap_or(0) <= 64, "超过预算了");

        let back = decode(&out.bytes).to_rgba8();
        let opaque = back.get_pixel(10, 10).0[3];
        let clear = back.get_pixel(150, 10).0[3];
        assert_eq!(opaque, 255, "不透明区域被改坏了");
        assert_eq!(clear, 0, "全透明区域被改坏了");
        // 半透明那一块允许有误差，但必须还在中间
        let semi = back.get_pixel(70, 70).0[3];
        assert!(
            (100..=160).contains(&semi),
            "半透明区域变成了 {semi}"
        );
    }

    #[test]
    fn palette_shrinks_a_photo_a_lot() {
        let img = photo(400, 300);
        let lossless = encode_lossless(&img).unwrap();
        let quantized = encode_palette(&img, 64).unwrap();
        assert!(
            quantized.bytes.len() * 100 < lossless.len() * 95,
            "64 色量化是无损的 {:.0}%，一点没省",
            100.0 * quantized.bytes.len() as f64 / lossless.len() as f64
        );
    }

    #[test]
    fn effort_levels_are_all_lossless_and_valid() {
        // 柔和渐变 PNG：三种强度都应无损（解回来逐字节一致），且强度越高体积不增
        let (w, h) = (240u32, 160u32);
        let img = DynamicImage::ImageRgb8(image::RgbImage::from_fn(w, h, |x, y| {
            let r = (x * 255 / w) as u8;
            let g = (y * 255 / h) as u8;
            let b = (((x + y) * 120 / (w + h)) as u8).wrapping_add(40);
            image::Rgb([r, g, b])
        }));
        let want = img.to_rgba8().into_raw();
        let mut sizes = Vec::new();
        for e in 0..=2u8 {
            let g = set_effort(e);
            let bytes = encode_lossless(&img).expect("PNG 编码应成功");
            drop(g);
            assert_eq!(current_effort(), 1, "守卫离开作用域应恢复默认强度");
            let back = image::load_from_memory(&bytes).unwrap().to_rgba8().into_raw();
            assert_eq!(back, want, "effort {e} 必须保持像素不变");
            assert!(crate::encode::cancelled() == false);
            sizes.push(bytes.len());
        }
        assert!(
            sizes[0] >= sizes[1] && sizes[1] >= sizes[2],
            "快速 / 标准 / 极致 体积应逐档不增: {sizes:?}"
        );
    }
}
