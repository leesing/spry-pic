//! JPEG 系数级无损重压：和 `jpegtran -optimize` 同一机制（mozjpeg 的 transcoding 路径）。
//!
//! 只重写熵编码段：读出 DCT 系数数组原封不动写回，用最优霍夫曼表重新编码，
//! 并同时试 baseline 与 progressive 两种扫描脚本取更小的那份。
//! **像素完全不变**（不是解码再编码），EXIF / ICC 等标记按需要原样搬运。
//! 适合「已经压过的 JPEG 再想小一点但绝不能再掉一点画质」的场景。

use std::ffi::c_ulong;
use std::mem;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::ptr;

use mozjpeg_sys::*;

/// libjpeg 默认错误处理会 `exit()`；这里改成 panic，由 `catch_unwind` 接住转成 Err。
unsafe extern "C-unwind" fn error_exit(cinfo: &mut jpeg_common_struct) {
    let buf = [0u8; 80];
    if let Some(fmt) = unsafe { (*cinfo.err).format_message } {
        unsafe { fmt(cinfo, &buf) };
    }
    let len = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    panic!("libjpeg: {}", String::from_utf8_lossy(&buf[..len]));
}

struct DecompressGuard(jpeg_decompress_struct);
impl Drop for DecompressGuard {
    fn drop(&mut self) {
        unsafe { jpeg_destroy_decompress(&mut self.0) }
    }
}
struct CompressGuard(jpeg_compress_struct);
impl Drop for CompressGuard {
    fn drop(&mut self) {
        unsafe { jpeg_destroy_compress(&mut self.0) }
    }
}

/// 重压一个 JPEG。`keep_metadata` 为 true 时原样搬运所有标记（EXIF/ICC/COM…），
/// 为 false 时只保留 ICC（颜色解释不能丢；与其它格式「ICC 始终透传」一致）。
pub fn optimize(data: &[u8], keep_metadata: bool) -> Result<Vec<u8>, String> {
    if data.len() < 4 || data[0] != 0xFF || data[1] != 0xD8 {
        return Err(String::from("not a jpeg"));
    }
    let baseline = transcode(data, false, keep_metadata)?;
    let progressive = transcode(data, true, keep_metadata)?;
    Ok(if progressive.len() < baseline.len() {
        progressive
    } else {
        baseline
    })
}

fn transcode(data: &[u8], progressive: bool, keep_metadata: bool) -> Result<Vec<u8>, String> {
    match catch_unwind(AssertUnwindSafe(|| unsafe {
        transcode_inner(data, progressive, keep_metadata)
    })) {
        Ok(r) => r,
        Err(p) => {
            let msg = p
                .downcast_ref::<String>()
                .cloned()
                .or_else(|| p.downcast_ref::<&str>().map(|s| s.to_string()))
                .unwrap_or_else(|| String::from("unknown libjpeg error"));
            Err(msg)
        }
    }
}

unsafe fn transcode_inner(
    data: &[u8],
    progressive: bool,
    keep_metadata: bool,
) -> Result<Vec<u8>, String> {
    let copy_option = if keep_metadata {
        JCOPY_OPTION_JCOPYOPT_ALL
    } else {
        JCOPY_OPTION_JCOPYOPT_ICC
    };

    let mut src_err: jpeg_error_mgr = mem::zeroed();
    jpeg_std_error(&mut src_err);
    src_err.error_exit = Some(error_exit);

    let mut src = DecompressGuard(mem::zeroed());
    src.0.common.err = &mut src_err;
    jpeg_create_decompress(&mut src.0);
    jpeg_mem_src(&mut src.0, data.as_ptr(), data.len() as c_ulong);
    jcopy_markers_setup(&mut src.0, copy_option);
    jpeg_read_header(&mut src.0, 1);
    let coefficients = jpeg_read_coefficients(&mut src.0);
    if coefficients.is_null() {
        return Err(String::from("jpeg coefficient decode failed"));
    }

    let mut dst_err: jpeg_error_mgr = mem::zeroed();
    jpeg_std_error(&mut dst_err);
    dst_err.error_exit = Some(error_exit);

    let mut dst = CompressGuard(mem::zeroed());
    dst.0.common.err = &mut dst_err;
    jpeg_create_compress(&mut dst.0);
    jpeg_copy_critical_parameters(&src.0, &mut dst.0);
    dst.0.optimize_coding = 1;
    if progressive {
        jpeg_simple_progression(&mut dst.0);
    }

    let mut out_buf: *mut u8 = ptr::null_mut();
    let mut out_size: c_ulong = 0;
    jpeg_mem_dest(&mut dst.0, &mut out_buf, &mut out_size);
    jpeg_write_coefficients(&mut dst.0, coefficients);
    jcopy_markers_execute(&mut src.0, &mut dst.0, copy_option);
    jpeg_finish_compress(&mut dst.0);
    jpeg_finish_decompress(&mut src.0);

    // 截断 / 损坏的数据 libjpeg 只会补 0 并 warning，重写会把「补的 0」烤进去
    if src_err.num_warnings > 0 {
        return Err(String::from("corrupt jpeg (decoder warnings)"));
    }
    if out_buf.is_null() || out_size == 0 {
        return Err(String::from("jpeg transcode produced no output"));
    }
    let result = std::slice::from_raw_parts(out_buf, out_size as usize).to_vec();
    libc::free(out_buf as *mut libc::c_void);
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_jpeg(w: u32, h: u32, q: u8) -> Vec<u8> {
        let img = image::RgbImage::from_fn(w, h, |x, y| {
            let n = ((x * 7919 + y * 104729) % 19) as u8;
            image::Rgb([
                ((x * 255 / w.max(1)) as u8).wrapping_add(n),
                ((y * 255 / h.max(1)) as u8).wrapping_add(n),
                (((x + y) % 256) as u8) ^ n,
            ])
        });
        let mut buf = Vec::new();
        let enc = jpeg_encoder::Encoder::new(&mut buf, q);
        enc.encode(img.as_raw(), w as u16, h as u16, jpeg_encoder::ColorType::Rgb)
            .unwrap();
        buf
    }

    /// 无损重压：像素逐字节一致，且通常能变小
    #[test]
    fn lossless_transcode_keeps_pixels_identical() {
        let src = sample_jpeg(640, 480, 85);
        let out = optimize(&src, true).expect("transcode 应成功");
        assert!(out.len() <= src.len(), "{} -> {}", src.len(), out.len());
        let a = image::load_from_memory(&src).unwrap().to_rgb8();
        let b = image::load_from_memory(&out).unwrap().to_rgb8();
        assert_eq!(a.dimensions(), b.dimensions());
        assert_eq!(a.as_raw(), b.as_raw(), "无损重压后像素必须完全一致");
    }

    /// COM 注释：保留元数据时带走，关闭时剥掉（ICC 仍由 libjpeg 的 ICC 选项保留）
    #[test]
    fn lossless_transcode_respects_metadata_switch() {
        let src = sample_jpeg(320, 240, 80);
        // 在 SOI 后插一个 COM 段
        let mut with_com = vec![0xFF, 0xD8, 0xFF, 0xFE];
        let comment = b"sprypic-test-comment";
        with_com.extend_from_slice(&((comment.len() + 2) as u16).to_be_bytes());
        with_com.extend_from_slice(comment);
        with_com.extend_from_slice(&src[2..]);

        let keep = optimize(&with_com, true).unwrap();
        let strip = optimize(&with_com, false).unwrap();
        assert!(
            keep.windows(comment.len()).any(|w| w == comment),
            "keep_metadata=true 应保留 COM"
        );
        assert!(
            !strip.windows(comment.len()).any(|w| w == comment),
            "keep_metadata=false 应剥掉 COM"
        );
    }

    #[test]
    fn rejects_non_jpeg() {
        assert!(optimize(b"not a jpeg", true).is_err());
    }
}
