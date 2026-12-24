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
    /// 当前线程正在编码的 AVIF 要写入的 ICC profile（`colr(prof)` 盒）
    static ICC: RefCell<Option<Arc<Vec<u8>>>> = const { RefCell::new(None) };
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

pub struct IccGuard(Option<Arc<Vec<u8>>>);

impl Drop for IccGuard {
    fn drop(&mut self) {
        ICC.with(|e| *e.borrow_mut() = self.0.take());
    }
}

/// 给当前线程后续的 AVIF 编码挂上 ICC profile（编码完成后插 `colr(prof)` 盒）。
pub fn set_icc(icc: Option<&[u8]>) -> IccGuard {
    let prev = ICC.with(|e| e.borrow_mut().take());
    let next = icc.filter(|b| !b.is_empty()).map(|b| Arc::new(b.to_vec()));
    ICC.with(|e| *e.borrow_mut() = next);
    IccGuard(prev)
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
    out.map(|e| {
        let file = e.avif_file;
        let icc = ICC.with(|c| c.borrow().clone());
        match icc.as_deref() {
            Some(data) => attach_icc(file, data),
            None => file,
        }
    })
        .map_err(|e| tf("AVIF 编码失败：{}", &[&format!("{e:?}")]))
}

/// 往 ravif 产出的 AVIF 里塞 ICC：`iprp > ipco` 追加 `colr(prof)` 属性盒，并在 `ipma` 里
/// 给主图项（item 1）追加关联；同时修正 `iloc` 的绝对偏移（meta 变大后 mdat 整体后移）。
/// 容器结构异常时原样返回，不让编码失败。
pub fn attach_icc(file: Vec<u8>, icc: &[u8]) -> Vec<u8> {
    if icc.is_empty() {
        return file;
    }
    try_attach_icc(&file, icc).unwrap_or(file)
}

fn try_attach_icc(file: &[u8], icc: &[u8]) -> Option<Vec<u8>> {
    let top = parse_boxes(file, 0, file.len())?;
    let meta = top.iter().find(|b| &b.typ == b"meta")?;
    let meta_payload = meta.off + meta.hdr;
    if meta_payload + 4 > meta.end {
        return None;
    }
    let meta_children = parse_boxes(file, meta_payload + 4, meta.end)?;
    let iprp = meta_children.iter().find(|b| &b.typ == b"iprp")?;
    let iprp_children = parse_boxes(file, iprp.off + iprp.hdr, iprp.end)?;
    let ipco = iprp_children.iter().find(|b| &b.typ == b"ipco")?;
    let ipma = iprp_children.iter().find(|b| &b.typ == b"ipma")?;
    let props = parse_boxes(file, ipco.off + ipco.hdr, ipco.end)?;
    for p in &props {
        if &p.typ == b"colr" && p.off + p.hdr + 4 <= p.end && &file[p.off + p.hdr..p.off + p.hdr + 4] == b"prof" {
            return None; // 已经有 ICC，不重复插
        }
    }

    // 新的 colr(prof) 盒
    let mut colr = Vec::with_capacity(12 + icc.len());
    colr.extend_from_slice(&((12 + icc.len()) as u32).to_be_bytes());
    colr.extend_from_slice(b"colr");
    colr.extend_from_slice(b"prof");
    colr.extend_from_slice(icc);

    let existing_colr = props.iter().find(|p| &p.typ == b"colr").copied();
    let (new_ipco, new_ipma, new_prop_id) = if let Some(old) = existing_colr {
        // 替换已有 colr（例如 nclx），属性序号不变，ipma 无需改
        let mut payload = Vec::with_capacity(file.len().min(1 << 20));
        payload.extend_from_slice(&file[ipco.off + ipco.hdr..old.off]);
        payload.extend_from_slice(&colr);
        payload.extend_from_slice(&file[old.end..ipco.end]);
        (
            make_box(b"ipco", &payload),
            file[ipma.off..ipma.end].to_vec(),
            0u8,
        )
    } else {
        let prop_id = (props.len() + 1) as u8;
        let mut payload = Vec::with_capacity(ipco.end - ipco.off + colr.len());
        payload.extend_from_slice(&file[ipco.off + ipco.hdr..ipco.end]);
        payload.extend_from_slice(&colr);
        let ipco_box = make_box(b"ipco", &payload);
        let ipma_payload = add_ipma_prop(file, ipma, 1, prop_id)?;
        let ipma_box = make_box(b"ipma", &ipma_payload);
        (ipco_box, ipma_box, prop_id)
    };
    let _ = new_prop_id;

    // 重建 iprp
    let mut iprp_payload = Vec::new();
    for c in &iprp_children {
        if &c.typ == b"ipco" {
            iprp_payload.extend_from_slice(&new_ipco);
        } else if &c.typ == b"ipma" {
            iprp_payload.extend_from_slice(&new_ipma);
        } else {
            iprp_payload.extend_from_slice(&file[c.off..c.end]);
        }
    }
    let iprp_box = make_box(b"iprp", &iprp_payload);

    // 重建 meta
    let mut meta_payload_new = Vec::new();
    meta_payload_new.extend_from_slice(&file[meta_payload..meta_payload + 4]);
    for c in &meta_children {
        if &c.typ == b"iprp" {
            meta_payload_new.extend_from_slice(&iprp_box);
        } else {
            meta_payload_new.extend_from_slice(&file[c.off..c.end]);
        }
    }
    let mut new_meta = make_box(b"meta", &meta_payload_new);
    let delta = new_meta.len() as i64 - (meta.end - meta.off) as i64;
    if delta != 0 {
        shift_iloc_offsets(&mut new_meta, delta)?;
    }

    let mut out = Vec::with_capacity(file.len() + delta.max(0) as usize);
    out.extend_from_slice(&file[..meta.off]);
    out.extend_from_slice(&new_meta);
    out.extend_from_slice(&file[meta.end..]);
    Some(out)
}

#[derive(Clone, Copy)]
struct Bx {
    off: usize,
    hdr: usize,
    end: usize,
    typ: [u8; 4],
}

fn parse_boxes(buf: &[u8], start: usize, end: usize) -> Option<Vec<Bx>> {
    let mut out = Vec::new();
    let mut i = start;
    while i + 8 <= end {
        let size32 = u32::from_be_bytes([buf[i], buf[i + 1], buf[i + 2], buf[i + 3]]) as u64;
        let mut typ = [0u8; 4];
        typ.copy_from_slice(&buf[i + 4..i + 8]);
        let (hdr, size) = if size32 == 1 {
            if i + 16 > end {
                return None;
            }
            let big = u64::from_be_bytes(buf[i + 8..i + 16].try_into().ok()?);
            (16usize, big)
        } else if size32 == 0 {
            (8usize, (end - i) as u64)
        } else {
            (8usize, size32)
        };
        let size = usize::try_from(size).ok()?;
        if size < hdr || i.checked_add(size)? > end {
            return None;
        }
        out.push(Bx {
            off: i,
            hdr,
            end: i + size,
            typ,
        });
        i += size;
    }
    (i == end).then_some(out)
}

fn make_box(typ: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(8 + payload.len());
    v.extend_from_slice(&((8 + payload.len()) as u32).to_be_bytes());
    v.extend_from_slice(typ);
    v.extend_from_slice(payload);
    v
}

/// 给 ipma 里指定 item 追加一条属性关联，返回新的 ipma 载荷（不含 8 字节盒头）。
fn add_ipma_prop(file: &[u8], ipma: &Bx, item_id: u32, prop_id: u8) -> Option<Vec<u8>> {
    let p = &file[ipma.off + ipma.hdr..ipma.end];
    if p.len() < 8 {
        return None;
    }
    let version = p[0];
    let flags = u32::from_be_bytes([0, p[1], p[2], p[3]]);
    if version > 1 {
        return None;
    }
    let id_wide = version >= 1;
    let entry_bytes = if (flags & 1) == 0 { 1 } else { 2 };
    let count = u32::from_be_bytes(p[4..8].try_into().ok()?) as usize;
    let mut cur = 8usize;
    for _ in 0..count {
        let id = if id_wide {
            let v = u32::from_be_bytes(p.get(cur..cur + 4)?.try_into().ok()?);
            cur += 4;
            v
        } else {
            let v = u16::from_be_bytes(p.get(cur..cur + 2)?.try_into().ok()?) as u32;
            cur += 2;
            v
        };
        let n = *p.get(cur)? as usize;
        cur += 1;
        let ids_len = n * entry_bytes;
        if cur + ids_len > p.len() {
            return None;
        }
        if id == item_id {
            let mut out = Vec::with_capacity(p.len() + entry_bytes);
            out.extend_from_slice(&p[..cur - 1]);
            out.push((n + 1) as u8);
            out.extend_from_slice(&p[cur..cur + ids_len]);
            if entry_bytes == 1 {
                out.push(prop_id);
            } else {
                out.extend_from_slice(&(prop_id as u16).to_be_bytes());
            }
            out.extend_from_slice(&p[cur + ids_len..]);
            return Some(out);
        }
        cur += ids_len;
    }
    None
}

/// 在重建的 meta 盒里把 iloc 所有 extent 的绝对偏移加上 `delta`。
fn shift_iloc_offsets(meta_box: &mut [u8], delta: i64) -> Option<()> {
    let children = parse_boxes(meta_box, 12, meta_box.len())?;
    let iloc = children.iter().find(|b| &b.typ == b"iloc")?;
    let start = iloc.off + iloc.hdr;
    let end = iloc.end;
    let p = &mut meta_box[start..end];
    if p.len() < 8 {
        return None;
    }
    let version = p[0];
    if version > 2 {
        return None;
    }
    let offset_size = (p[4] >> 4) as usize;
    let length_size = (p[4] & 0x0F) as usize;
    let base_offset_size = (p[5] >> 4) as usize;
    let index_size = if version >= 1 { (p[5] & 0x0F) as usize } else { 0 };
    if offset_size != 4 || length_size != 4 || base_offset_size != 0 || index_size != 0 {
        return None;
    }
    let (count, mut cur) = if version < 2 {
        (u16::from_be_bytes(p[6..8].try_into().ok()?) as usize, 8usize)
    } else {
        (u32::from_be_bytes(p[6..10].try_into().ok()?) as usize, 10usize)
    };
    for _ in 0..count {
        if version < 2 {
            cur += 2; // item_id
        } else {
            cur += 4;
        }
        if version >= 1 {
            cur += 2; // construction_method
        }
        cur += 2; // data_reference_index
        cur += base_offset_size;
        let extents = u16::from_be_bytes(p.get(cur..cur + 2)?.try_into().ok()?) as usize;
        cur += 2;
        for _ in 0..extents {
            let off = u32::from_be_bytes(p.get(cur..cur + 4)?.try_into().ok()?);
            let new_off = (off as i64 + delta).max(0);
            p[cur..cur + 4].copy_from_slice(&(new_off as u32).to_be_bytes());
            cur += 4 + length_size;
        }
    }
    Some(())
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

    #[test]
    fn avif_icc_is_written_as_colr_prof_and_still_decodes() {
        let img = DynamicImage::ImageRgb8(image::RgbImage::from_fn(48, 32, |x, y| {
            image::Rgb([(x * 5) as u8, (y * 7) as u8, 80])
        }));
        let icc: Vec<u8> = (0..256u32).map(|i| (i * 37 % 251) as u8).collect();
        let _g = set_icc(Some(&icc));
        let bytes = encode(&img, 70).expect("AVIF 编码应成功");
        drop(_g);
        assert!(bytes.windows(8).any(|w| w == b"colrprof"), "应插入 colr(prof) 盒");
        let pos = bytes
            .windows(8)
            .position(|w| w == b"colrprof")
            .unwrap();
        let box_start = pos - 4;
        let size = u32::from_be_bytes(bytes[box_start..pos].try_into().unwrap()) as usize;
        assert_eq!(size, 12 + icc.len());
        assert_eq!(&bytes[box_start + 12..box_start + size], icc.as_slice());
        // 顶层盒长度必须仍然严丝合缝，且解码器能正常解出原尺寸
        let top = parse_boxes(&bytes, 0, bytes.len()).expect("顶层盒结构应合法");
        assert_eq!(top.iter().map(|b| b.end - b.off).sum::<usize>(), bytes.len());
        let (w, h, px) = decode_rgba(&bytes).expect("带 ICC 的 AVIF 应仍可解码");
        assert_eq!((w, h), (48, 32));
        assert_eq!(px.len(), 48 * 32 * 4);
        // 不带 ICC 时不应出现 colr(prof)
        let plain = encode(&img, 70).unwrap();
        assert!(!plain.windows(8).any(|w| w == b"colrprof"));
    }
}
