//! EXIF 搬运：把源图的拍摄信息（相机、镜头、光圈、拍摄时间、GPS…）带到新文件里。
//!
//! 只做“搬”，不解析成结构体——EXIF 里绝大多数标签我们既不理解也不需要理解，
//! 原样保留字节序、偏移、私有标签才是保真度最高的做法。但有三处**必须**改，否则
//! 会出可见的问题：
//!
//! 1. **方向归零**。像素在解码阶段已经按 Orientation 摆正过了，EXIF 再留着 6/8/3，
//!    看图软件会再转一次——竖拍的手机照片会直接躺倒，这是“保留 EXIF”最典型的翻车点。
//! 2. **宽高改写**。`ImageWidth`/`ImageLength`/`PixelXDimension`/`PixelYDimension`
//!    指向的是老尺寸，缩放之后必须跟着改，不然部分软件会按错的像素尺寸排版。
//! 3. **摘掉缩略图**。IFD1 里嵌着老图的缩略图，改完图还留着它，资源管理器会显示错图。
//!    这里把 IFD1 的链指针清零，所有读取器就不再跟随（字节仍在原位，省不了体积，
//!    但换来“不会指错图”；重新生成缩略图不在本工具职责内）。
//!
//! 容器差异：
//!   - JPEG：APP1 段，载荷前缀 `Exif\0\0`
//!   - PNG ：`eXIf` 块，载荷是裸 TIFF（PNG 1.5 扩展）
//!   - WebP：`EXIF` 块，载荷是裸 TIFF；且必须走扩展格式（VP8X），所以没有 VP8X 的
//!     普通 WebP 要先补一个

use std::fs;
use std::path::Path;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Container {
    Jpeg,
    Png,
    Webp,
    /// AVIF：EXIF 由编码器（ravif `with_exif`）写进 meta 项，不走后置挂接
    Avif,
}

pub struct Exif {
    /// 裸 TIFF 数据（不含 `Exif\0\0` 前缀），三种容器共用同一份
    tiff: Vec<u8>,
}

impl Exif {
    /// 从源文件里抽 EXIF，顺手把方向标记归零。抽不到就返回 None。
    pub fn load(src: &Path) -> Option<Self> {
        let data = fs::read(src).ok()?;
        let tiff = jpeg_app1(&data)
            .or_else(|| png_exif(&data))
            .or_else(|| webp_exif(&data))?;
        // APP1 段最长 64KB，再大的多半是别的东西
        if tiff.len() < 8 || tiff.len() > 60_000 {
            return None;
        }
        let mut me = Self { tiff };
        me.normalize();
        Some(me)
    }

    /// 裸 TIFF 数据（AVIF 编码器要自己塞进文件）
    pub fn raw(&self) -> &[u8] {
        &self.tiff
    }

    /// 塞回文件时大概要多出多少字节。目标体积模式下用它先把预算扣掉。
    pub fn overhead(&self) -> u64 {
        self.tiff.len() as u64 + 64
    }

    /// 缩放之后必须调用：把 EXIF 里记录的宽高改成新尺寸。
    pub fn set_dims(&mut self, w: u32, h: u32) {
        let Some(le) = endian_of(&self.tiff) else {
            return;
        };
        let Some(ifd0) = rd_u32(&self.tiff, le, 4).map(|v| v as usize) else {
            return;
        };
        let list = entries(&self.tiff, le, ifd0);
        let mut sub = None;
        for (off, tag) in &list {
            match *tag {
                0x0100 => set_value(&mut self.tiff, le, *off, w),
                0x0101 => set_value(&mut self.tiff, le, *off, h),
                0x8769 => sub = rd_u32(&self.tiff, le, off + 8).map(|v| v as usize),
                _ => {}
            }
        }
        if let Some(s) = sub {
            for (off, tag) in entries(&self.tiff, le, s) {
                match tag {
                    0xA002 => set_value(&mut self.tiff, le, off, w),
                    0xA003 => set_value(&mut self.tiff, le, off, h),
                    _ => {}
                }
            }
        }
    }

    /// 把 EXIF 挂到刚编码出来的字节上。失败（容器不合法/放不下）时原样返回。
    pub fn attach(&self, bytes: Vec<u8>, c: Container, dims: (u32, u32)) -> Vec<u8> {
        match c {
            Container::Jpeg => self.into_jpeg(bytes),
            Container::Png => self.into_png(bytes),
            Container::Webp => self.into_webp(bytes, dims),
            // AVIF 在编码时通过 `avif::with_exif` 带上，这里不再二次注入
            Container::Avif => bytes,
        }
    }

    /// 方向归零 + 摘缩略图
    fn normalize(&mut self) {
        let Some(le) = endian_of(&self.tiff) else {
            return;
        };
        let Some(ifd0) = rd_u32(&self.tiff, le, 4).map(|v| v as usize) else {
            return;
        };
        let list = entries(&self.tiff, le, ifd0);
        for (off, tag) in &list {
            if *tag == 0x0112 {
                set_value(&mut self.tiff, le, *off, 1);
            }
        }
        // IFD1 链指针在 IFD0 的最后 4 字节
        let next = ifd0 + 2 + list.len() * 12;
        wr_u32(&mut self.tiff, le, next, 0);
    }

    /// 读一个 IFD0 里的单值标签（自测用，比如确认方向和宽高改对了）
    #[cfg(test)]
    pub fn tag(&self, tag: u16) -> Option<u32> {
        let le = endian_of(&self.tiff)?;
        let ifd0 = rd_u32(&self.tiff, le, 4)? as usize;
        for (off, t) in entries(&self.tiff, le, ifd0) {
            if t != tag {
                continue;
            }
            return match rd_u16(&self.tiff, le, off + 2)? {
                3 => rd_u16(&self.tiff, le, off + 8).map(|v| v as u32),
                4 => rd_u32(&self.tiff, le, off + 8),
                _ => None,
            };
        }
        None
    }

    fn into_jpeg(&self, mut jpg: Vec<u8>) -> Vec<u8> {
        let total = 2 + 6 + self.tiff.len();
        if total > 0xFFFF || jpg.len() < 4 || jpg[0] != 0xFF || jpg[1] != 0xD8 {
            return jpg;
        }
        let mut seg = Vec::with_capacity(total + 2);
        seg.extend_from_slice(&[0xFF, 0xE1]);
        seg.extend_from_slice(&(total as u16).to_be_bytes());
        seg.extend_from_slice(b"Exif\0\0");
        seg.extend_from_slice(&self.tiff);

        // APP1 按惯例排在 APP0/JFIF 之后，别抢到它前面去
        let mut at = 2;
        if jpg.len() >= 6 && jpg[2] == 0xFF && jpg[3] == 0xE0 {
            let len = u16::from_be_bytes([jpg[4], jpg[5]]) as usize;
            if len >= 2 && 2 + 2 + len <= jpg.len() {
                at = 2 + 2 + len;
            }
        }
        jpg.splice(at..at, seg);
        jpg
    }

    fn into_png(&self, mut png: Vec<u8>) -> Vec<u8> {
        const SIG: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        // IHDR 固定 13 字节：8 签名 + 4 长度 + 4 类型 + 13 数据 + 4 CRC = 33
        if png.len() < 33 || png[..8] != SIG || &png[12..16] != b"IHDR" {
            return png;
        }
        let mut chunk = Vec::with_capacity(self.tiff.len() + 12);
        chunk.extend_from_slice(&(self.tiff.len() as u32).to_be_bytes());
        chunk.extend_from_slice(b"eXIf");
        chunk.extend_from_slice(&self.tiff);
        let crc = crc32(&chunk[4..]);
        chunk.extend_from_slice(&crc.to_be_bytes());
        // eXIf 必须在 IDAT 之前，紧跟 IHDR 最省事
        png.splice(33..33, chunk);
        png
    }

    fn into_webp(&self, webp: Vec<u8>, dims: (u32, u32)) -> Vec<u8> {
        if webp.len() < 12 || &webp[..4] != b"RIFF" || &webp[8..12] != b"WEBP" {
            return webp;
        }
        let has_vp8x = webp.len() >= 30 && &webp[12..16] == b"VP8X";

        let mut out = Vec::with_capacity(webp.len() + self.tiff.len() + 40);
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&[0, 0, 0, 0]); // 尺寸占位，最后回填
        out.extend_from_slice(b"WEBP");

        if has_vp8x {
            out.extend_from_slice(&webp[12..]);
            // 12(RIFF/size/WEBP) + 4(VP8X) + 4(size) = 20 起是 flags
            out[20] |= 0x08;
        } else {
            // 普通 WebP 是单块 VP8 /VP8L，加了元数据就变扩展格式，得先立一个 VP8X
            let (w, h) = (dims.0.clamp(1, 1 << 24), dims.1.clamp(1, 1 << 24));
            out.extend_from_slice(b"VP8X");
            out.extend_from_slice(&10u32.to_le_bytes());
            out.push(0x08); // EXIF 标志位
            out.extend_from_slice(&[0, 0, 0]); // reserved
            let cw = (w - 1).to_le_bytes();
            let ch = (h - 1).to_le_bytes();
            out.extend_from_slice(&[cw[0], cw[1], cw[2]]);
            out.extend_from_slice(&[ch[0], ch[1], ch[2]]);
            out.extend_from_slice(&webp[12..]);
        }

        out.extend_from_slice(b"EXIF");
        out.extend_from_slice(&(self.tiff.len() as u32).to_le_bytes());
        out.extend_from_slice(&self.tiff);
        if self.tiff.len() % 2 == 1 {
            out.push(0); // RIFF 块必须是偶数长度
        }

        let size = (out.len() - 8) as u32;
        out[4..8].copy_from_slice(&size.to_le_bytes());
        out
    }
}

// ---------------------------------------------------------------- 抽取

fn jpeg_app1(data: &[u8]) -> Option<Vec<u8>> {
    if data.len() < 4 || data[0] != 0xFF || data[1] != 0xD8 {
        return None;
    }
    let mut i = 2;
    while i + 4 <= data.len() {
        if data[i] != 0xFF {
            return None;
        }
        let marker = data[i + 1];
        // 无载荷的标记
        if marker == 0x01 || marker == 0xD8 || (0xD0..=0xD7).contains(&marker) {
            i += 2;
            continue;
        }
        // 到 SOS 就进图像数据了，EXIF 只可能在前面
        if marker == 0xDA {
            return None;
        }
        let len = u16::from_be_bytes([data[i + 2], data[i + 3]]) as usize;
        if len < 2 || i + 2 + len > data.len() {
            return None;
        }
        let payload = &data[i + 4..i + 2 + len];
        if marker == 0xE1 && payload.len() > 6 && &payload[..6] == b"Exif\0\0" {
            return Some(payload[6..].to_vec());
        }
        i += 2 + len;
    }
    None
}

fn png_exif(data: &[u8]) -> Option<Vec<u8>> {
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
        if kind == b"eXIf" {
            return Some(data[body..body + len].to_vec());
        }
        i = body + len + 4;
    }
    None
}

fn webp_exif(data: &[u8]) -> Option<Vec<u8>> {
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
        if kind == b"EXIF" {
            return Some(data[body..body + len].to_vec());
        }
        i = body + len + (len & 1); // 块按偶数对齐
    }
    None
}

// ---------------------------------------------------------------- TIFF 读写

/// true 表示小端（`II`），false 表示大端（`MM`）
fn endian_of(t: &[u8]) -> Option<bool> {
    if t.len() < 8 {
        return None;
    }
    match &t[..2] {
        b"II" => Some(true),
        b"MM" => Some(false),
        _ => None,
    }
}

fn rd_u16(t: &[u8], le: bool, off: usize) -> Option<u16> {
    let s: [u8; 2] = t.get(off..off + 2)?.try_into().ok()?;
    Some(if le {
        u16::from_le_bytes(s)
    } else {
        u16::from_be_bytes(s)
    })
}

fn rd_u32(t: &[u8], le: bool, off: usize) -> Option<u32> {
    let s: [u8; 4] = t.get(off..off + 4)?.try_into().ok()?;
    Some(if le {
        u32::from_le_bytes(s)
    } else {
        u32::from_be_bytes(s)
    })
}

fn wr_u16(t: &mut [u8], le: bool, off: usize, v: u16) {
    if let Some(s) = t.get_mut(off..off + 2) {
        s.copy_from_slice(&if le { v.to_le_bytes() } else { v.to_be_bytes() });
    }
}

fn wr_u32(t: &mut [u8], le: bool, off: usize, v: u32) {
    if let Some(s) = t.get_mut(off..off + 4) {
        s.copy_from_slice(&if le { v.to_le_bytes() } else { v.to_be_bytes() });
    }
}

/// 返回 (条目起始偏移, tag)，条目固定 12 字节
fn entries(t: &[u8], le: bool, ifd: usize) -> Vec<(usize, u16)> {
    let Some(n) = rd_u16(t, le, ifd) else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(n as usize);
    for i in 0..n as usize {
        let off = ifd + 2 + i * 12;
        if off + 12 > t.len() {
            break;
        }
        match rd_u16(t, le, off) {
            Some(tag) => out.push((off, tag)),
            None => break,
        }
    }
    out
}

/// 只改单值标签；type 3 = SHORT，type 4 = LONG
fn set_value(t: &mut [u8], le: bool, entry_off: usize, v: u32) {
    let Some(ty) = rd_u16(t, le, entry_off + 2) else {
        return;
    };
    let count = rd_u32(t, le, entry_off + 4).unwrap_or(0);
    if count != 1 {
        return;
    }
    match ty {
        3 if v <= 0xFFFF => wr_u16(t, le, entry_off + 8, v as u16),
        4 => wr_u32(t, le, entry_off + 8, v),
        _ => {}
    }
}

pub(crate) fn crc32(data: &[u8]) -> u32 {
    let mut c = 0xFFFF_FFFFu32;
    for &b in data {
        c ^= b as u32;
        for _ in 0..8 {
            let mask = (c & 1).wrapping_neg();
            c = (c >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !c
}

// ---------------------------------------------------------------- 测试

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageDecoder, ImageEncoder};

    /// 造一份最小 TIFF：只有 IFD0，里面塞给定的 (tag, type, value)
    fn tiff_with(items: &[(u16, u16, u32)]) -> Vec<u8> {
        let mut t = Vec::new();
        t.extend_from_slice(b"II");
        t.extend_from_slice(&42u16.to_le_bytes());
        t.extend_from_slice(&8u32.to_le_bytes());
        t.extend_from_slice(&(items.len() as u16).to_le_bytes());
        for (tag, ty, v) in items {
            t.extend_from_slice(&tag.to_le_bytes());
            t.extend_from_slice(&ty.to_le_bytes());
            t.extend_from_slice(&1u32.to_le_bytes());
            if *ty == 3 {
                t.extend_from_slice(&(*v as u16).to_le_bytes());
                t.extend_from_slice(&[0, 0]);
            } else {
                t.extend_from_slice(&v.to_le_bytes());
            }
        }
        t.extend_from_slice(&0u32.to_le_bytes()); // 没有 IFD1
        t
    }

    fn read_tag(t: &[u8], tag: u16) -> Option<u32> {
        let le = endian_of(t)?;
        let ifd0 = rd_u32(t, le, 4)? as usize;
        for (off, tg) in entries(t, le, ifd0) {
            if tg == tag {
                let ty = rd_u16(t, le, off + 2)?;
                return match ty {
                    3 => rd_u16(t, le, off + 8).map(|v| v as u32),
                    4 => rd_u32(t, le, off + 8),
                    _ => None,
                };
            }
        }
        None
    }

    fn sample_jpeg(w: u32, h: u32) -> Vec<u8> {
        let img = image::RgbImage::from_fn(w, h, |x, y| {
            image::Rgb([(x % 256) as u8, (y % 256) as u8, 128])
        });
        let mut buf = Vec::new();
        let enc = jpeg_encoder::Encoder::new(&mut buf, 80);
        enc.encode(img.as_raw(), w as u16, h as u16, jpeg_encoder::ColorType::Rgb)
            .unwrap();
        buf
    }

    #[test]
    fn orientation_is_reset_to_one() {
        let mut ex = Exif {
            tiff: tiff_with(&[(0x0112, 3, 6)]),
        };
        assert_eq!(read_tag(&ex.tiff, 0x0112), Some(6));
        ex.normalize();
        assert_eq!(read_tag(&ex.tiff, 0x0112), Some(1), "方向必须归零");
    }

    #[test]
    fn dims_are_rewritten() {
        let mut ex = Exif {
            tiff: tiff_with(&[(0x0100, 4, 4000), (0x0101, 4, 3000)]),
        };
        ex.set_dims(1200, 900);
        assert_eq!(read_tag(&ex.tiff, 0x0100), Some(1200));
        assert_eq!(read_tag(&ex.tiff, 0x0101), Some(900));
    }

    #[test]
    fn thumbnail_link_is_cut() {
        let mut t = tiff_with(&[(0x0112, 3, 1)]);
        // 假装有一个 IFD1
        wr_u32(&mut t, true, 8 + 2 + 12, 999);
        let mut ex = Exif { tiff: t };
        ex.normalize();
        assert_eq!(rd_u32(&ex.tiff, true, 8 + 2 + 12), Some(0));
    }

    #[test]
    fn jpeg_roundtrip_keeps_exif_and_orientation_zero() {
        let jpg = sample_jpeg(200, 100);
        let mut ex = Exif {
            tiff: tiff_with(&[(0x0112, 3, 6)]),
        };
        ex.normalize(); // load() 里做的事，这里手工补上
        let out = ex.into_jpeg(jpg);

        // 能被 image 正常解码，且方向已经被我们清零
        let mut dec = image::ImageReader::new(std::io::Cursor::new(&out))
            .with_guessed_format()
            .unwrap()
            .into_decoder()
            .unwrap();
        assert_eq!(
            dec.orientation().unwrap(),
            image::metadata::Orientation::NoTransforms
        );

        // 抽回来还是同一份 TIFF
        match jpeg_app1(&out) {
            Some(t) => assert_eq!(read_tag(&t, 0x0112), Some(1)),
            None => panic!("APP1 应该还在"),
        }
    }

    #[test]
    fn png_exif_chunk_is_valid() {
        let img = image::RgbImage::from_pixel(40, 30, image::Rgb([10, 20, 30]));
        let mut png = Vec::new();
        image::codecs::png::PngEncoder::new(&mut png)
            .write_image(img.as_raw(), 40, 30, image::ExtendedColorType::Rgb8)
            .unwrap();

        let ex = Exif {
            tiff: tiff_with(&[(0x0112, 3, 1)]),
        };
        let out = ex.into_png(png);
        assert!(out.len() > 33);
        assert_eq!(&out[12..16], b"IHDR");
        assert_eq!(&out[37..41], b"eXIf", "eXIf 应紧跟 IHDR");

        // CRC 必须对，不然是坏块
        let len = u32::from_be_bytes([out[33], out[34], out[35], out[36]]) as usize;
        let want = u32::from_be_bytes([
            out[41 + len],
            out[42 + len],
            out[43 + len],
            out[44 + len],
        ]);
        assert_eq!(crc32(&out[37..41 + len]), want);

        // 加了块还能被解码
        assert!(image::load_from_memory(&out).is_ok());
    }

    #[test]
    fn webp_gets_vp8x_and_exif() {
        let img = image::RgbaImage::from_pixel(60, 40, image::Rgba([200, 30, 60, 255]));
        let mut webp = Vec::new();
        {
            let enc = image::codecs::webp::WebPEncoder::new_lossless(&mut webp);
            enc.write_image(img.as_raw(), 60, 40, image::ExtendedColorType::Rgba8)
                .unwrap();
        }
        assert_eq!(&webp[12..16], b"VP8L", "前提：源文件没有 VP8X");

        let ex = Exif {
            tiff: tiff_with(&[(0x0112, 3, 1)]),
        };
        let out = ex.into_webp(webp, (60, 40));

        assert_eq!(&out[8..12], b"WEBP");
        assert_eq!(&out[12..16], b"VP8X");
        assert_eq!(out[20] & 0x08, 0x08, "EXIF 标志位要立起来");
        assert_eq!(u32::from_le_bytes([out[4], out[5], out[6], out[7]]) as usize, out.len() - 8);
        assert!(webp_exif(&out).is_some());
        assert!(image::load_from_memory(&out).is_ok(), "改造后仍要能解码");
    }
}
