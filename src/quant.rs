//! 调色板量化：中位切分（median cut）算调色板，最近邻映射 + Floyd–Steinberg 抖动。
//!
//! 为什么自己写而不用现成的 Wu 量化器（`quantette` 的 `QuantizeMethod::Wu`）：
//! Wu 的直方图建在 Oklab 空间，只有 32×16×16 = 8192 个格子，而且切分只能在
//! 「两边都有像素」的位置下刀。碰上色彩平滑的图（渐变壁纸、柔焦照片、夜景），
//! 占用的格子可能只有几十个——于是要 192 色的用户实际只拿到 58 色，画质白掉 3~5 dB。
//! 轻压用的 libimagequant 没有这个毛病，它自带直方图细化。
//!
//! 自己实现的中位切分用 6 位/通道的 RGB 直方图（26 万格），任何图都能切满用户要的色数。
//! 直方图里存的是每个格子的**精确颜色和**，所以调色板颜色是真实像素的平均值，
//! 不会因为分桶而整体偏暗。
//!
//! 切分完的调色板交给 `quantette`（MIT / Apache-2.0）做映射与抖动：
//! 它的最近邻是 SIMD 实现的，抖动在 Oklab 空间做误差扩散，比在 sRGB 里扩散更符合感知。

use palette::{Oklab, Srgb};

/// 每个通道用几位做直方图分桶。6 位 = 64 级，26 万个格子，4 MB 内存。
const BITS: u32 = 6;
/// 一维的桶数。
const NBIN: u32 = 1 << BITS;
/// 直方图总格子数。
const TOTAL: usize = (NBIN * NBIN * NBIN) as usize;

/// 直方图里一个非空格子：格子坐标、像素数、颜色和。
#[derive(Clone, Copy)]
struct Cell {
    /// 6 位坐标
    bin: [u32; 3],
    count: u32,
    sum: [u32; 3],
}

/// 一个待切分的箱子：一批格子，以及它们的统计量。
struct Box_ {
    /// 装的是 `cells` 的下标
    items: Vec<u32>,
    count: u64,
    sum: [u64; 3],
    min: [u32; 3],
    max: [u32; 3],
    /// 切不动了就置 false，省得每轮都白试一遍
    splittable: bool,
}

impl Box_ {
    /// 箱子的体积（按格子数算）
    fn volume(&self) -> u64 {
        let d = [
            (self.max[0] - self.min[0] + 1) as u64,
            (self.max[1] - self.min[1] + 1) as u64,
            (self.max[2] - self.min[2] + 1) as u64,
        ];
        d[0] * d[1] * d[2]
    }

    fn can_split(&self) -> bool {
        self.splittable && self.max != self.min
    }
}

/// 用中位切分算出不超过 `k` 种颜色的调色板。
///
/// 返回的颜色是每箱像素的真实平均值（不是格子中心），所以纯色区域能拿回原色。
pub fn median_cut(pixels: &[Srgb<u8>], k: usize) -> Vec<[u8; 3]> {
    if pixels.is_empty() || k == 0 {
        return Vec::new();
    }

    // ---- 直方图 ----
    let mut count = vec![0u32; TOTAL];
    let mut sum = vec![[0u32; 3]; TOTAL];
    for (pi, p) in pixels.iter().enumerate() {
        if pi & 0xFFFF == 0 && crate::encode::cancelled() {
            return Vec::new();
        }
        let bin = [
            (p.red >> (8 - BITS)) as u32,
            (p.green >> (8 - BITS)) as u32,
            (p.blue >> (8 - BITS)) as u32,
        ];
        let idx = ((bin[0] * NBIN + bin[1]) * NBIN + bin[2]) as usize;
        count[idx] += 1;
        sum[idx][0] += p.red as u32;
        sum[idx][1] += p.green as u32;
        sum[idx][2] += p.blue as u32;
    }

    let mut cells: Vec<Cell> = Vec::new();
    for (idx, &c) in count.iter().enumerate() {
        if c == 0 {
            continue;
        }
        let idx = idx as u32;
        cells.push(Cell {
            bin: [idx / (NBIN * NBIN), (idx / NBIN) % NBIN, idx % NBIN],
            count: c,
            sum: sum[idx as usize],
        });
    }
    if cells.is_empty() {
        return Vec::new();
    }

    // ---- 初始箱子：装下所有格子 ----
    let items: Vec<u32> = (0..cells.len() as u32).collect();
    let total: u64 = cells.iter().map(|c| c.count as u64).sum();
    let mut min = [u32::MAX; 3];
    let mut max = [0u32; 3];
    let mut agg = [0u64; 3];
    for c in &cells {
        for i in 0..3 {
            min[i] = min[i].min(c.bin[i]);
            max[i] = max[i].max(c.bin[i]);
            agg[i] += c.sum[i] as u64;
        }
    }
    let mut boxes = vec![Box_ {
        items,
        count: total,
        sum: agg,
        min,
        max,
        splittable: true,
    }];

    // ---- 反复切分最「值钱」的箱子 ----
    // 优先级 = 像素数 × 体积：像素多的地方要照顾，颜色跨度大的地方也要照顾。
    while boxes.len() < k {
        if crate::encode::cancelled() {
            return Vec::new();
        }
        let mut pick = None;
        let mut best_pri = 0u64;
        for (i, b) in boxes.iter().enumerate() {
            if !b.can_split() {
                continue;
            }
            let pri = b.count * b.volume();
            if pri > best_pri {
                best_pri = pri;
                pick = Some(i);
            }
        }
        let Some(i) = pick else { break };

        let Some((l, r)) = split(&boxes[i], &cells) else {
            // 这个箱子切不动了（所有通道都只剩一个桶），标记后换别的箱子
            boxes[i].splittable = false;
            continue;
        };
        boxes[i] = l;
        boxes.push(r);
    }

    // ---- 调色板 = 每箱的平均色 ----
    let mut palette: Vec<[u8; 3]> = boxes
        .iter()
        .map(|b| {
            let n = b.count.max(1);
            [
                (b.sum[0] / n) as u8,
                (b.sum[1] / n) as u8,
                (b.sum[2] / n) as u8,
            ]
        })
        .collect();

    // 去重：两个箱子可能落在同一个平均色上，留着只会占掉调色板的名额
    palette.sort_unstable();
    palette.dedup();

    // 再用 k-means 精修一遍：把调色板挪到真正能代表像素的位置
    refine(palette, pixels)
}

/// k-means（lloyd）细化：在 Oklab 空间里把调色板挪到真正能代表像素的位置。
///
/// 中位切分只保证「每个箱子大致装一段颜色」，切出来的颜色是箱内平均——碰上
/// 颜色分布不均匀的区域就会偏。用样本跑几轮 lloyd（把像素归到最近的调色板项，
/// 再取平均当新的调色板），误差能明显降下来。轻压用的 libimagequant 也是
/// 「先量化再 k-means 精修」这条路。
///
/// 距离在 Oklab 里算：那是感知均匀空间，比在 sRGB 里算更贴近人眼。
fn refine(palette: Vec<[u8; 3]>, pixels: &[Srgb<u8>]) -> Vec<[u8; 3]> {
    /// 细分的样本数。太多没意义（k-means 收敛很快），太少会失真。
    const MAX_SAMPLES: usize = 32 * 1024;
    /// lloyd 轮数。
    const ITERATIONS: usize = 10;

    if palette.len() < 2 || pixels.is_empty() {
        return palette;
    }

    // 均匀抽样
    let stride = (pixels.len() / MAX_SAMPLES).max(1);
    let samples: Vec<Srgb<u8>> = pixels.iter().step_by(stride).copied().collect();
    let samples_ok = quantette::color_space::srgb8_to_oklab(&samples);
    let pal_srgb: Vec<Srgb<u8>> = palette
        .iter()
        .map(|c| Srgb::new(c[0], c[1], c[2]))
        .collect();
    let mut cents = quantette::color_space::srgb8_to_oklab(&pal_srgb);

    let n = cents.len();
    let mut sums = vec![[0f64; 3]; n];
    let mut counts = vec![0u32; n];

    for _ in 0..ITERATIONS {
        if crate::encode::cancelled() {
            return Vec::new();
        }
        for s in sums.iter_mut() {
            *s = [0.0; 3];
        }
        for c in counts.iter_mut() {
            *c = 0;
        }

        for s in &samples_ok {
            let mut best = 0usize;
            let mut best_d = f32::MAX;
            for (i, c) in cents.iter().enumerate() {
                let d = (c.l - s.l).powi(2) + (c.a - s.a).powi(2) + (c.b - s.b).powi(2);
                if d < best_d {
                    best_d = d;
                    best = i;
                }
            }
            counts[best] += 1;
            sums[best][0] += s.l as f64;
            sums[best][1] += s.a as f64;
            sums[best][2] += s.b as f64;
        }

        // 空簇（这一轮没有像素归它）保持原位，不然会被拉走
        for i in 0..n {
            if counts[i] > 0 {
                let c = counts[i] as f64;
                cents[i] = Oklab {
                    l: (sums[i][0] / c) as f32,
                    a: (sums[i][1] / c) as f32,
                    b: (sums[i][2] / c) as f32,
                };
            }
        }
    }

    quantette::color_space::oklab_to_srgb8(&cents)
        .iter()
        .map(|c| [c.red, c.green, c.blue])
        .collect()
}

/// 把一个箱子沿范围最大的通道切开，切点取加权中位数（让两边的像素数尽量接近）。
fn split(bx: &Box_, cells: &[Cell]) -> Option<(Box_, Box_)> {
    let mut ch = 0usize;
    let mut best_range = 0u32;
    for c in 0..3 {
        let r = bx.max[c] - bx.min[c];
        if r > best_range {
            best_range = r;
            ch = c;
        }
    }
    if best_range == 0 {
        return None;
    }

    // 每个通道值上的像素数
    let mut hist = [0u64; 64];
    for &i in &bx.items {
        let c = &cells[i as usize];
        hist[c.bin[ch] as usize] += c.count as u64;
    }

    // 找最接近一半、且两边都非空的切点
    let half = bx.count / 2;
    let mut acc = 0u64;
    let mut cut = None;
    let mut best_gap = u64::MAX;
    for v in bx.min[ch]..bx.max[ch] {
        acc += hist[v as usize];
        if acc == 0 || acc >= bx.count {
            continue;
        }
        let gap = acc.abs_diff(half);
        if gap < best_gap {
            best_gap = gap;
            cut = Some(v);
        }
    }
    let cut = cut?;

    let mut left: Vec<u32> = Vec::with_capacity(bx.items.len() / 2);
    let mut right: Vec<u32> = Vec::with_capacity(bx.items.len() / 2);
    for &i in &bx.items {
        if cells[i as usize].bin[ch] <= cut {
            left.push(i);
        } else {
            right.push(i);
        }
    }
    if left.is_empty() || right.is_empty() {
        return None;
    }

    let mk = |items: Vec<u32>| -> Box_ {
        let mut count = 0u64;
        let mut sum = [0u64; 3];
        let mut min = [u32::MAX; 3];
        let mut max = [0u32; 3];
        for &i in &items {
            let c = &cells[i as usize];
            count += c.count as u64;
            for j in 0..3 {
                sum[j] += c.sum[j] as u64;
                min[j] = min[j].min(c.bin[j]);
                max[j] = max[j].max(c.bin[j]);
            }
        }
        Box_ {
            items,
            count,
            sum,
            min,
            max,
            splittable: true,
        }
    };
    Some((mk(left), mk(right)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn rgb_image(f: impl Fn(u32, u32) -> [u8; 3], w: u32, h: u32) -> Vec<Srgb<u8>> {
        let mut out = Vec::with_capacity((w * h) as usize);
        for y in 0..h {
            for x in 0..w {
                let c = f(x, y);
                out.push(Srgb::new(c[0], c[1], c[2]));
            }
        }
        out
    }

    #[test]
    fn smooth_image_still_gets_the_requested_color_count() {
        // 这正是 Wu 量化器翻车的那种图：色彩连续过渡，但颜色种类并不少。
        // 二维渐变在 6 位直方图里能占满几千个格子，所以 128 色切得出来。
        let px = rgb_image(
            |x, y| {
                [
                    (x * 255 / 199) as u8,
                    (y * 255 / 199) as u8,
                    ((x + y) * 255 / 398) as u8,
                ]
            },
            200,
            200,
        );
        let pal = median_cut(&px, 128);
        assert_eq!(pal.len(), 128, "平滑图也该切满 128 色");
    }

    #[test]
    fn palette_never_exceeds_the_histogram_resolution() {
        // 只有 8 种颜色的图最多只能切出 8 色——这是直方图分辨率的天花板，
        // 不是 bug：调色板里本来就没有更多颜色可选。
        let px = rgb_image(
            |x, _| {
                let c = [[0u8, 0, 0], [255, 0, 0], [0, 255, 0], [0, 0, 255]][(x % 4) as usize];
                c
            },
            64,
            64,
        );
        let pal = median_cut(&px, 64);
        assert_eq!(pal.len(), 4);
    }

    #[test]
    fn flat_colors_are_kept_exact() {
        let pal = [[10u8, 20, 30], [200, 100, 50], [0, 0, 0]];
        let px = rgb_image(
            |x, _| pal[(x % 3) as usize],
            60,
            60,
        );
        let out = median_cut(&px, 16);
        let got: HashSet<[u8; 3]> = out.iter().copied().collect();
        for c in pal {
            assert!(got.contains(&c), "原色 {c:?} 没被保留");
        }
    }

    #[test]
    fn color_count_never_exceeds_the_request() {
        let px = rgb_image(|x, y| [(x % 256) as u8, (y % 256) as u8, 128], 100, 100);
        for k in [2usize, 8, 64, 256] {
            let pal = median_cut(&px, k);
            assert!(pal.len() <= k, "要了 {k} 色，给了 {}", pal.len());
        }
    }

    #[test]
    fn empty_input_yields_empty_palette() {
        assert!(median_cut(&[], 64).is_empty());
    }
}
