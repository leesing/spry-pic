//! AVIF 编解码（纯 Rust，无 C 依赖）：
//! - 编码：`ravif`（rav1e 的封装），支持 8-bit、alpha、EXIF；
//! - 解码：`avif-decode`（rav1d 的封装），用于预览压缩后的 `.avif` 结果，
//!   以及把 AVIF 当输入/缩略图时读取像素。
//!
//! 定位：AVIF 是「最小体积」输出档位，速度明显慢于 JPEG / WebP（AV1 编码本身重），
//! 所以走 `speed` 档位化参数（像素越多越快），并对大图适当收一点质量目标。

use std::cell::{Cell, RefCell};
use std::sync::Arc;

use image::{DynamicImage, GenericImageView};

use crate::i18n::{t, tf};

thread_local! {
    /// 当前线程正在编码的 AVIF 要带的裸 TIFF EXIF（由 `run_at` 用 `set_exif` 设置）
    static EXIF: RefCell<Option<Arc<Vec<u8>>>> = const { RefCell::new(None) };
    /// 当前编码可用线程预算（1..=4）：`run_at` 按「硬件线程数 ÷ 并发数」设置，
    /// 避免 4 个 worker 各自再开 4 个 rav1e 线程把 2 核 4 线程的机器打爆
    static THREADS: Cell<usize> = const { Cell::new(0) };
}

/// 线程预算守卫（离开作用域恢复原值）
pub struct ThreadsGuard(usize);

impl Drop for ThreadsGuard {
    fn drop(&mut self) {
        THREADS.with(|c| c.set(self.0));
    }
}

/// 设置当前线程的 rav1e 线程预算（0 = 用默认 1）。只影响本线程的 AVIF 编码。
pub fn set_threads(n: usize) -> ThreadsGuard {
    let prev = THREADS.with(|c| c.replace(n.clamp(1, 4)));
    ThreadsGuard(prev)
}

/// 给当前线程后续的 AVIF 编码挂上 EXIF（ravif 在编码阶段写入 meta 项；
/// 其它格式都是后置挂接）。用 RAII 守卫，函数提前 `return` / 出错也会恢复。
pub struct ExifGuard(Option<Arc<Vec<u8>>>);

impl Drop for ExifGuard {
    fn drop(&mut self) {
        EXIF.with(|e| *e.borrow_mut() = self.0.take());
    }
}

pub fn set_exif(exif: Option<&[u8]>) -> ExifGuard {
    let prev = EXIF.with(|e| e.borrow_mut().take());
    let next = exif.map(|b| Arc::new(b.to_vec()));
    EXIF.with(|e| *e.borrow_mut() = next);
    ExifGuard(prev)
}

/// rav1e 速度档：1 最慢最好、10 最快最糙。
/// 实测（G4560，2000×1400）：8 档单线程 9.5s / 2 线程 4.9s，10 档单线程 3.0s / 2 线程 2.1s，
/// 10 档比 8 档体积略小、PSNR 低约 2 dB（36.3 vs 38.5）但快 3~4 倍；
/// 9 档只小 2~5% 却慢 1.5 倍。CPU 编码 AVIF 本来就重，默认走 10 档保证可用性。
const AVIF_SPEED: u8 = 10;

/// 有损 AVIF 编码（`quality` 1..=100，与 JPEG / WebP 质量口径一致）。
pub fn encode(img: &DynamicImage, quality: u8) -> Result<Vec<u8>, String> {
    let (w, h) = img.dimensions();
    if w == 0 || h == 0 {
        return Err(String::from(tf("AVIF 编码失败：{}", &[&t("尺寸为 0")])));
    }
    if w > 32768 || h > 32768 {
        return Err(String::from(tf(
            "AVIF 编码失败：{}",
            &[&t("尺寸超过 32768 px")],
        )));
    }
    let (wu, hu) = (w as usize, h as usize);
    let q = quality.clamp(1, 100) as f32;
    let hint = THREADS.with(|c| c.get());
    let threads = if hint == 0 {
        std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1)
            .clamp(1, 4)
    } else {
        hint
    };

    let mut enc = ravif::Encoder::new()
        .with_quality(q)
        .with_speed(AVIF_SPEED)
        .with_bit_depth(ravif::BitDepth::Eight)
        .with_internal_color_model(ravif::ColorModel::YCbCr)
        .with_alpha_quality(q)
        .with_alpha_color_mode(ravif::AlphaColorMode::UnassociatedClean)
        .with_num_threads(Some(threads));
    let exif = EXIF.with(|e| e.borrow().clone());
    if let Some(ex) = exif {
        enc = enc.with_exif((*ex).clone());
    }

    // RGB8 / RGBA8 都是 repr(C) 的紧密字节布局，直接按像素切片零拷贝；
    // 非对应类型（灰度 / 16-bit / RGB ↔ RGBA）才转一份。
    let out = if img.color().has_alpha() {
        let owned;
        let raw: &[u8] = match img {
            DynamicImage::ImageRgba8(b) => b.as_raw().as_slice(),
            _ => {
                owned = img.to_rgba8();
                owned.as_raw().as_slice()
            }
        };
        let px: &[ravif::RGBA8] = unsafe {
            std::slice::from_raw_parts(raw.as_ptr() as *const ravif::RGBA8, raw.len() / 4)
        };
        enc.encode_rgba(ravif::Img::new(px, wu, hu))
    } else {
        let owned;
        let raw: &[u8] = match img {
            DynamicImage::ImageRgb8(b) => b.as_raw().as_slice(),
            _ => {
                owned = img.to_rgb8();
                owned.as_raw().as_slice()
            }
        };
        let px: &[ravif::RGB8] = unsafe {
            std::slice::from_raw_parts(raw.as_ptr() as *const ravif::RGB8, raw.len() / 3)
        };
        enc.encode_rgb(ravif::Img::new(px, wu, hu))
    };
    out.map(|e| e.avif_file)
        .map_err(|e| tf("AVIF 编码失败：{}", &[&format!("{e:?}")]))
}

/// 文件头魔数判断是否 AVIF（`ftyp` 主品牌 avif / avis，兼容 mif1）
pub fn is_avif(bytes: &[u8]) -> bool {
    bytes.len() >= 12
        && &bytes[4..8] == b"ftyp"
        && matches!(&bytes[8..12], b"avif" | b"avis" | b"mif1")
}

/// AVIF 解码为 RGBA8（全量像素）。预览与缩略图拿到后再自行缩放。
pub fn decode_rgba(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>), String> {
    let frame = avif_decode::Decoder::from_avif(bytes)
        .map_err(|e| tf("AVIF 解码失败：{}", &[&format!("{e}")]))?
        .to_image()
        .map_err(|e| tf("AVIF 解码失败：{}", &[&format!("{e}")]))?;
    use avif_decode::Image;
    let mut out = Vec::new();
    let (w, h) = match frame {
        Image::Rgba8(v) => {
            let (w, h) = (v.width(), v.height());
            out.reserve(w * h * 4);
            for p in v.buf() {
                out.extend_from_slice(&[p.r, p.g, p.b, p.a]);
            }
            (w, h)
        }
        Image::Rgba16(v) => {
            let (w, h) = (v.width(), v.height());
            out.reserve(w * h * 4);
            for p in v.buf() {
                out.extend_from_slice(&[
                    (p.r >> 8) as u8,
                    (p.g >> 8) as u8,
                    (p.b >> 8) as u8,
                    (p.a >> 8) as u8,
                ]);
            }
            (w, h)
        }
        Image::Rgb8(v) => {
            let (w, h) = (v.width(), v.height());
            out.reserve(w * h * 4);
            for p in v.buf() {
                out.extend_from_slice(&[p.r, p.g, p.b, 255]);
            }
            (w, h)
        }
        Image::Rgb16(v) => {
            let (w, h) = (v.width(), v.height());
            out.reserve(w * h * 4);
            for p in v.buf() {
                out.extend_from_slice(&[
                    (p.r >> 8) as u8,
                    (p.g >> 8) as u8,
                    (p.b >> 8) as u8,
                    255,
                ]);
            }
            (w, h)
        }
        Image::Gray8(v) => {
            let (w, h) = (v.width(), v.height());
            out.reserve(w * h * 4);
            for p in v.buf() {
                let g = **p;
                out.extend_from_slice(&[g, g, g, 255]);
            }
            (w, h)
        }
        Image::Gray16(v) => {
            let (w, h) = (v.width(), v.height());
            out.reserve(w * h * 4);
            for p in v.buf() {
                let g = (**p >> 8) as u8;
                out.extend_from_slice(&[g, g, g, 255]);
            }
            (w, h)
        }
    };
    let (wu, hu) = (w as u32, h as u32);
    if wu == 0 || hu == 0 {
        return Err(String::from(tf("AVIF 解码失败：{}", &[&t("空图像")])));
    }
    Ok((wu, hu, out))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 小图往返：编码 → 用 avif-decode 解回来，尺寸不变、像素接近（有损但同色块）
    #[test]
    fn avif_round_trip() {
        let img = DynamicImage::ImageRgb8(image::RgbImage::from_fn(96, 64, |x, y| {
            image::Rgb([(x * 2) as u8, (y * 4) as u8, 96])
        }));
        let bytes = encode(&img, 60).expect("AVIF 编码应成功");
        assert!(bytes.len() > 32);
        assert!(is_avif(&bytes), "输出应带 ftyp avif 标识");
        let (w, h, px) = decode_rgba(&bytes).expect("AVIF 解码应成功");
        assert_eq!((w, h), (96, 64));
        assert_eq!(px.len(), 96 * 64 * 4);
        for x in 0..96u32 {
            let i = ((32 * 96 + x) * 4) as usize;
            let (r, g) = (px[i], px[i + 1]);
            assert!((r as i32 - (x * 2) as i32).abs() <= 24, "x={x} r={r}");
            assert!((g as i32 - 128).abs() <= 24, "x={x} g={g}");
        }
    }

    #[test]
    fn avif_sniff_rejects_other_formats() {
        assert!(!is_avif(b"\xFF\xD8\xFF\xE0"));
        assert!(!is_avif(b"\x89PNG\r\n\x1a\n"));
        assert!(is_avif(b"\0\0\0\x1cftypavif\0\0"));
    }
}
