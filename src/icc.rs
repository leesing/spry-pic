//! ICC 色彩配置透传：从源图（JPEG APP2 / PNG iCCP / WebP ICCP）抽出来，再塞进输出文件。
//!
//! 参考 libcaesium 的 `preserve_icc`（默认开启）：EXIF 可以按需剥离（隐私 / 体积），
//! 但 ICC 决定像素值怎么解释，剥掉会让广色域照片发灰 / 偏色，所以只要源图带 ICC
//! 就原样搬到输出（跨格式转换也保留，ICC 描述的是色彩空间，与容器无关）。
//!
//! 与 `exif.rs` 一样只做「搬运」，不解析 profile 内部结构。

use std::fs;
use std::path::Path;

use crate::exif::Container;

/// 体积上限：常见 sRGB / 显示器 profile 只有 0.5–4 KB，超大的（印刷 CMYK 等）直接放弃
const MAX_ICC: usize = 4 * 1024 * 1024;

pub struct Icc {
    data: Vec<u8>,
}

impl Icc {
    /// 从源文件抽取 ICC profile；没有或格式不对返回 `None`。
    pub fn load(src: &Path) -> Option<Self> {
        let data = fs::read(src).ok()?;
        Self::from_bytes(&data)
    }

    /// 从已读入内存的文件字节里抽出 ICC（预览解码已经在内存里，避免二次读盘）。
    pub fn from_bytes(data: &[u8]) -> Option<Self> {
        let profile = jpeg_icc(data)
            .or_else(|| png_icc(data))
            .or_else(|| webp_icc(data))?;
        // 合法 ICC 头 128 字节起，offset 36 处是 'acsp' 签名
        if profile.len() < 128 || profile.len() > MAX_ICC || &profile[36..40] != b"acsp" {
            return None;
        }
        Some(Self { data: profile })
    }

    /// 预览显示用：按嵌入的 ICC 把 RGBA 像素转到 sRGB（屏幕空间）。
    /// 成功返回 true；profile 解析 / 变换失败时保持原像素不动并返回 false。
    pub fn to_srgb_rgba(&self, rgba: &mut [u8], width: usize) -> bool {
        let row = width.saturating_mul(4);
        if row == 0 || rgba.len() % row != 0 {
            return false;
        }
        let Ok(src) = moxcms::ColorProfile::new_from_slice(&self.data) else {
            return false;
        };
        let dst = moxcms::ColorProfile::new_srgb();
        let Ok(transform) = src.create_transform_8bit(
            moxcms::Layout::Rgba,
            &dst,
            moxcms::Layout::Rgba,
            moxcms::TransformOptions::default(),
        ) else {
            return false;
        };
        // moxcms 的 transform 一次处理完整缓冲区；逐行转到暂存区，失败时不破坏原像素
        let mut tmp = vec![0u8; row];
        let mut done = 0usize;
        let mut dst_rows = Vec::with_capacity(rgba.len());
        for chunk in rgba.chunks_exact(row) {
            if transform.transform(chunk, &mut tmp).is_err() {
                // 已转好的行保留（前面的行有效），未转的行原样拷贝
                dst_rows.extend_from_slice(chunk);
                continue;
            }
            dst_rows.extend_from_slice(&tmp);
            done += 1;
        }
        if done == 0 {
            return false;
        }
        rgba.copy_from_slice(&dst_rows);
        true
    }

    /// 塞回文件时大概要多出多少字节（含分段 / 块头）。目标体积模式先把它从预算里扣掉。
    pub fn data(&self) -> &[u8] {
        &self.data
    }

    pub fn overhead(&self) -> u64 {
        self.data.len() as u64 + 256
    }

    /// 挂到刚编码出来的字节上。失败（容器不合法 / 放不下）时原样返回。
    pub fn attach(&self, bytes: Vec<u8>, c: Container, dims: (u32, u32)) -> Vec<u8> {
        match c {
            Container::Jpeg => self.into_jpeg(bytes),
            Container::Png => self.into_png(bytes),
            Container::Webp => self.into_webp(bytes, dims),
            // AVIF 的 ICC 走 `colr(prof)` 盒，暂未接入（保持原样输出）
            Container::Avif => bytes,
        }
    }

    /// JPEG：每个 APP2 段装 `"ICC_PROFILE\0" + 序号 + 总数 + 数据`，单段最多 65533 字节
    fn into_jpeg(&self, mut jpg: Vec<u8>) -> Vec<u8> {
        const MAX_CHUNK: usize = 65_519; // 65533 - 14 字节头
        if jpg.len() < 4 || jpg[0] != 0xFF || jpg[1] != 0xD8 {
            return jpg;
        }
        let chunks: Vec<&[u8]> = self.data.chunks(MAX_CHUNK).collect();
        if chunks.is_empty() || chunks.len() > 255 {
            return jpg;
        }
        let mut seg = Vec::with_capacity(self.data.len() + chunks.len() * 16);
        for (i, ch) in chunks.iter().enumerate() {
            let len = 2 + 14 + ch.len();
            seg.extend_from_slice(&[0xFF, 0xE2]);
            seg.extend_from_slice(&(len as u16).to_be_bytes());
            seg.extend_from_slice(b"ICC_PROFILE\0");
            seg.push((i + 1) as u8);
            seg.push(chunks.len() as u8);
            seg.extend_from_slice(ch);
        }
        // 排在 APP0(JFIF) 与 APP1(EXIF) 之后，保持 APP0 → APP1 → APP2 的惯例顺序
        let mut at = 2;
        while at + 4 <= jpg.len() && jpg[at] == 0xFF {
            let marker = jpg[at + 1];
            let skip = marker == 0xE0
                || (marker == 0xE1
                    && at + 10 <= jpg.len()
                    && &jpg[at + 4..at + 10] == b"Exif\0\0");
            if !skip {
                break;
            }
            let len = u16::from_be_bytes([jpg[at + 2], jpg[at + 3]]) as usize;
            if len < 2 || at + 2 + len > jpg.len() {
                break;
            }
            at += 2 + len;
        }
        jpg.splice(at..at, seg);
        jpg
    }

    /// PNG：iCCP 块（`名称\0` + 压缩方式 0 + zlib 压缩的 profile），紧跟 IHDR
    fn into_png(&self, mut png: Vec<u8>) -> Vec<u8> {
        const SIG: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        if png.len() < 33 || png[..8] != SIG || &png[12..16] != b"IHDR" {
            return png;
        }
        let Ok(lvl) = libdeflater::CompressionLvl::new(6) else {
            return png;
        };
        let mut comp = libdeflater::Compressor::new(lvl);
        let bound = comp.zlib_compress_bound(self.data.len());
        let mut z = vec![0u8; bound];
        let Ok(n) = comp.zlib_compress(&self.data, &mut z) else {
            return png;
        };
        z.truncate(n);
        let name = b"ICC Profile\0";
        let payload_len = name.len() + 1 + z.len();
        let mut chunk = Vec::with_capacity(payload_len + 12);
        chunk.extend_from_slice(&(payload_len as u32).to_be_bytes());
        chunk.extend_from_slice(b"iCCP");
        chunk.extend_from_slice(name);
        chunk.push(0); // 压缩方式：0 = zlib
        chunk.extend_from_slice(&z);
        let crc = crate::exif::crc32(&chunk[4..]);
        chunk.extend_from_slice(&crc.to_be_bytes());
        png.splice(33..33, chunk);
        png
    }

    /// WebP：ICCP 块 + VP8X 的 ICC 标志位（0x20）。常规输出里应排在 EXIF 之前。
    fn into_webp(&self, webp: Vec<u8>, dims: (u32, u32)) -> Vec<u8> {
        if webp.len() < 12 || &webp[..4] != b"RIFF" || &webp[8..12] != b"WEBP" {
            return webp;
        }
        let has_vp8x = webp.len() >= 30 && &webp[12..16] == b"VP8X";

        let mut out = Vec::with_capacity(webp.len() + self.data.len() + 48);
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&[0, 0, 0, 0]); // 尺寸占位，最后回填
        out.extend_from_slice(b"WEBP");

        if has_vp8x {
            out.extend_from_slice(&webp[12..]);
            out[20] |= 0x20;
        } else {
            // 普通 WebP 是单块 VP8 / VP8L，加元数据要先立一个 VP8X
            let (w, h) = (dims.0.clamp(1, 1 << 24), dims.1.clamp(1, 1 << 24));
            out.extend_from_slice(b"VP8X");
            out.extend_from_slice(&10u32.to_le_bytes());
            out.push(0x20); // ICC 标志位
            out.extend_from_slice(&[0, 0, 0]); // reserved
            let cw = (w - 1).to_le_bytes();
            let ch = (h - 1).to_le_bytes();
            out.extend_from_slice(&[cw[0], cw[1], cw[2]]);
            out.extend_from_slice(&[ch[0], ch[1], ch[2]]);
            out.extend_from_slice(&webp[12..]);
        }

        out.extend_from_slice(b"ICCP");
        out.extend_from_slice(&(self.data.len() as u32).to_le_bytes());
        out.extend_from_slice(&self.data);
        if self.data.len() % 2 == 1 {
            out.push(0); // RIFF 块必须偶数长度
        }

        let size = (out.len() - 8) as u32;
        out[4..8].copy_from_slice(&size.to_le_bytes());
        out
    }
}

// ---------------------------------------------------------------- 抽取

fn jpeg_icc(data: &[u8]) -> Option<Vec<u8>> {
    if data.len() < 4 || data[0] != 0xFF || data[1] != 0xD8 {
        return None;
    }
    let mut i = 2;
    let mut total: Option<usize> = None;
    let mut parts: Vec<(u8, Vec<u8>)> = Vec::new();
    while i + 4 <= data.len() {
        if data[i] != 0xFF {
            return None;
        }
        let marker = data[i + 1];
        if marker == 0x01 || marker == 0xD8 || (0xD0..=0xD7).contains(&marker) {
            i += 2;
            continue;
        }
        if marker == 0xDA {
            break; // 进图像数据了，ICC 只可能在前面
        }
        let len = u16::from_be_bytes([data[i + 2], data[i + 3]]) as usize;
        if len < 2 || i + 2 + len > data.len() {
            return None;
        }
        let payload = &data[i + 4..i + 2 + len];
        if marker == 0xE2 && payload.len() > 14 && &payload[..12] == b"ICC_PROFILE\0" {
            let seq = payload[12];
            let cnt = payload[13];
            if seq == 0 || cnt == 0 || seq > cnt {
                return None;
            }
            match total {
                None => total = Some(cnt as usize),
                Some(n) if n != cnt as usize => return None,
                _ => {}
            }
            parts.push((seq, payload[14..].to_vec()));
        }
        i += 2 + len;
    }
    let total = total?;
    if parts.len() != total {
        return None;
    }
    parts.sort_by_key(|p| p.0);
    if parts.iter().enumerate().any(|(k, p)| p.0 as usize != k + 1) {
        return None;
    }
    let mut out = Vec::new();
    for (_, p) in parts {
        out.extend_from_slice(&p);
    }
    Some(out)
}

fn png_icc(data: &[u8]) -> Option<Vec<u8>> {
    const SIG: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    if data.len() < 8 || data[..8] != SIG {
        return None;
    }
    let mut i = 8;
    while i + 8 <= data.len() {
        let len = u32::from_be_bytes([data[i], data[i + 1], data[i + 2], data[i + 3]]) as usize;
        let kind = &data[i + 4..i + 8];
        if kind == b"IEND" {
            return None;
        }
        let body = i + 8;
        if body + len + 4 > data.len() {
            return None;
        }
        if kind == b"iCCP" {
            let chunk = &data[body..body + len];
            let nul = chunk.iter().position(|&b| b == 0)?;
            if chunk.get(nul + 1) != Some(&0) {
                return None; // 只定义了 0 = zlib
            }
            let comp = &chunk[nul + 2..];
            let mut dec = libdeflater::Decompressor::new();
            // 解压前不知道原始大小：从 64KB 起试，缓冲不够就翻倍
            let mut size = 64 * 1024usize;
            while size <= MAX_ICC {
                let mut out = vec![0u8; size];
                match dec.zlib_decompress(comp, &mut out) {
                    Ok(n) => {
                        out.truncate(n);
                        return Some(out);
                    }
                    Err(libdeflater::DecompressionError::InsufficientSpace) => size *= 2,
                    Err(_) => return None,
                }
            }
            return None;
        }
        i = body + len + 4;
    }
    None
}

fn webp_icc(data: &[u8]) -> Option<Vec<u8>> {
    if data.len() < 12 || &data[..4] != b"RIFF" || &data[8..12] != b"WEBP" {
        return None;
    }
    let mut i = 12;
    while i + 8 <= data.len() {
        let kind = &data[i..i + 4];
        let len = u32::from_le_bytes([data[i + 4], data[i + 5], data[i + 6], data[i + 7]]) as usize;
        let body = i + 8;
        if body + len > data.len() {
            return None;
        }
        if kind == b"ICCP" {
            return Some(data[body..body + len].to_vec());
        }
        i = body + len + (len & 1);
    }
    None
}

// ---------------------------------------------------------------- 测试

#[cfg(test)]
mod tests {
    use super::*;

    /// 造一份最小但「像样」的 ICC：128 字节头 + 'acsp' 签名 + 尾部数据
    fn sample_icc(len: usize) -> Vec<u8> {
        let mut p = vec![0u8; len.max(132)];
        let n = p.len() as u32;
        p[..4].copy_from_slice(&n.to_be_bytes());
        p[36..40].copy_from_slice(b"acsp");
        for (i, b) in p.iter_mut().enumerate().skip(128) {
            *b = (i % 251) as u8;
        }
        p
    }

    fn sample_jpeg() -> Vec<u8> {
        let img = image::RgbImage::from_fn(64, 48, |x, y| {
            image::Rgb([(x * 4) as u8, (y * 5) as u8, 120])
        });
        let mut buf = Vec::new();
        let enc = jpeg_encoder::Encoder::new(&mut buf, 80);
        enc.encode(img.as_raw(), 64, 48, jpeg_encoder::ColorType::Rgb)
            .unwrap();
        buf
    }

    #[test]
    fn jpeg_icc_round_trip_in_app2() {
        let icc = Icc {
            data: sample_icc(600),
        };
        let out = icc.into_jpeg(sample_jpeg());
        // APP0 之后应是 APP2 ICC
        assert!(out[2] == 0xFF && out[3] == 0xE0, "APP0 应还在最前");
        let app0_len = u16::from_be_bytes([out[4], out[5]]) as usize;
        let at = 2 + 2 + app0_len;
        assert_eq!(&out[at..at + 2], &[0xFF, 0xE2], "APP2 ICC 应紧跟 APP0");
        assert_eq!(jpeg_icc(&out).as_deref(), Some(icc.data.as_slice()));
        assert!(image::load_from_memory(&out).is_ok(), "加 APP2 后仍要能解码");
    }

    #[test]
    fn jpeg_icc_splits_large_profile() {
        // 超 65519 字节要拆成多段，按序号拼回去
        let icc = Icc {
            data: sample_icc(140_000),
        };
        let out = icc.into_jpeg(sample_jpeg());
        assert_eq!(jpeg_icc(&out).as_deref(), Some(icc.data.as_slice()));
        assert!(image::load_from_memory(&out).is_ok());
    }

    #[test]
    fn png_iccp_is_valid_and_round_trips() {
        let img = image::RgbImage::from_pixel(32, 24, image::Rgb([10, 20, 30]));
        let mut png = Vec::new();
        {
            use image::ImageEncoder;
            image::codecs::png::PngEncoder::new(&mut png)
                .write_image(img.as_raw(), 32, 24, image::ExtendedColorType::Rgb8)
                .unwrap();
        }
        let icc = Icc {
            data: sample_icc(512),
        };
        let out = icc.into_png(png);
        assert_eq!(&out[37..41], b"iCCP", "iCCP 应紧跟 IHDR");
        assert_eq!(png_icc(&out).as_deref(), Some(icc.data.as_slice()));
        // 块 CRC 必须对
        let len = u32::from_be_bytes([out[33], out[34], out[35], out[36]]) as usize;
        let want = u32::from_be_bytes([
            out[41 + len],
            out[42 + len],
            out[43 + len],
            out[44 + len],
        ]);
        assert_eq!(crate::exif::crc32(&out[37..41 + len]), want);
        assert!(image::load_from_memory(&out).is_ok());
    }

    #[test]
    fn webp_iccp_sets_vp8x_flag_and_round_trips() {
        let img = image::RgbaImage::from_pixel(48, 32, image::Rgba([200, 30, 60, 255]));
        let mut webp = Vec::new();
        {
            use image::ImageEncoder;
            image::codecs::webp::WebPEncoder::new_lossless(&mut webp)
                .write_image(img.as_raw(), 48, 32, image::ExtendedColorType::Rgba8)
                .unwrap();
        }
        let icc = Icc {
            data: sample_icc(300),
        };
        let out = icc.into_webp(webp, (48, 32));
        assert_eq!(&out[12..16], b"VP8X");
        assert_eq!(out[20] & 0x20, 0x20, "ICC 标志位要立起来");
        assert_eq!(webp_icc(&out).as_deref(), Some(icc.data.as_slice()));
        assert_eq!(
            u32::from_le_bytes([out[4], out[5], out[6], out[7]]) as usize,
            out.len() - 8
        );
        assert!(image::load_from_memory(&out).is_ok());
    }

    #[test]
    fn garbage_source_has_no_icc() {
        assert!(jpeg_icc(&[0xFF, 0xD8, 0xFF, 0xD9]).is_none());
        assert!(png_icc(b"not a png").is_none());
        assert!(webp_icc(b"RIFFxxxxWEBP").is_none());
    }

    #[test]
    fn srgb_profile_transform_keeps_alpha_and_colors() {
        // 用系统自带的 sRGB profile 验证 moxcms 变换路径；没有该文件则跳过
        let p = std::path::Path::new(
            r"C:\Windows\System32\spool\drivers\color\sRGB Color Space Profile.icm",
        );
        let Ok(data) = fs::read(p) else {
            return;
        };
        if data.len() < 128 || &data[36..40] != b"acsp" {
            return;
        }
        let icc = Icc { data };
        let mut px = vec![200u8, 120, 60, 77, 10, 240, 30, 200];
        assert!(icc.to_srgb_rgba(&mut px, 2));
        // alpha 必须逐字节保持
        assert_eq!(px[3], 77);
        assert_eq!(px[7], 200);
        // sRGB→sRGB 数值近似不变
        for (got, want) in [px[0], px[1], px[2], px[4], px[5], px[6]]
            .into_iter()
            .zip([200i32, 120, 60, 10, 240, 30])
        {
            assert!((got as i32 - want).abs() <= 4, "got {got}, want {want}");
        }
    }

    #[test]
    fn invalid_profile_transform_is_noop() {
        let icc = Icc { data: vec![0u8; 160] };
        let mut px = vec![1u8, 2, 3, 4];
        assert!(!icc.to_srgb_rgba(&mut px, 1));
        assert_eq!(px, vec![1, 2, 3, 4]);
    }

    #[test]
    fn adobe_rgb_profile_is_converted_for_preview() {
        // 系统可能自带 AdobeRGB 兼容 profile；没有就跳过
        let p = std::path::Path::new(r"C:\Windows\System32\spool\drivers\color\CNZARGB.ICC");
        let Ok(data) = fs::read(p) else {
            return;
        };
        if data.len() < 128 || &data[36..40] != b"acsp" {
            return;
        }
        let icc = Icc { data };
        let mut px = vec![200u8, 100, 50, 180];
        assert!(icc.to_srgb_rgba(&mut px, 1));
        assert_eq!(px[3], 180, "alpha 必须保持不变");
        let delta = (px[0] as i32 - 200)
            .abs()
            .max((px[1] as i32 - 100).abs())
            .max((px[2] as i32 - 50).abs());
        assert!(delta >= 5, "AdobeRGB → sRGB 应有可见色彩变化，实际 {:?}", &px[..3]);
    }

    #[test]
    fn from_bytes_extracts_profiles_from_containers() {
        let icc = Icc {
            data: sample_icc(400),
        };
        let jpg = icc.into_jpeg(sample_jpeg());
        assert!(Icc::from_bytes(&jpg).is_some());
        let png = icc.into_png(minimal_png());
        assert!(Icc::from_bytes(&png).is_some());
        let webp = icc.into_webp(minimal_webp(), (48, 32));
        assert!(Icc::from_bytes(&webp).is_some());
        assert!(Icc::from_bytes(&[0u8; 32]).is_none());
    }

    fn minimal_png() -> Vec<u8> {
        use image::ImageEncoder;
        let img = image::RgbaImage::from_pixel(8, 8, image::Rgba([10, 20, 30, 255]));
        let mut buf = Vec::new();
        image::codecs::png::PngEncoder::new(&mut buf)
            .write_image(img.as_raw(), 8, 8, image::ExtendedColorType::Rgba8)
            .unwrap();
        buf
    }

    fn minimal_webp() -> Vec<u8> {
        use image::ImageEncoder;
        let img = image::RgbaImage::from_pixel(48, 32, image::Rgba([10, 20, 30, 255]));
        let mut buf = Vec::new();
        image::codecs::webp::WebPEncoder::new_lossless(&mut buf)
            .write_image(img.as_raw(), 48, 32, image::ExtendedColorType::Rgba8)
            .unwrap();
        buf
    }
}
