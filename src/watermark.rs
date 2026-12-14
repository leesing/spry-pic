//! 水印：文字水印（GDI 栅格化），支持九宫格定位、平铺、透明度、字号比例。

use crate::model::Settings;
use image::{DynamicImage, RgbaImage};

/// 把水印画到图片上。返回画好的图（没开水印直接原样返回）。
pub fn apply(img: DynamicImage, s: &Settings, stem: &str) -> DynamicImage {
    if !s.wm_on {
        return img;
    }
    let text = expand_text(&s.wm_text, stem);
    if text.trim().is_empty() {
        return img;
    }
    let rgba = img.to_rgba8();
    let (w, h) = rgba.dimensions();
    if w == 0 || h == 0 {
        return img;
    }

    // 字号 = 图片宽度 * 百分比，下限 10px；上限别超过图高的一半
    let px = ((w as f32 * s.wm_size as f32 / 100.0).clamp(10.0, h as f32 * 0.5)).round();
    let Some((mw, mh, mask)) = rasterize_text(&text, px) else {
        return img;
    };
    let opacity = (s.wm_opacity.clamp(0, 100) as f32) / 100.0;
    if opacity <= 0.0 {
        return img;
    }

    let margin = ((w.min(h) as f32) * (s.wm_margin as f32 / 100.0)).round() as i32;
    let mut out: RgbaImage = rgba.clone();

    if s.wm_tile {
        // 平铺：行距 / 列距 = 文字高 * (1 + 间距%)，相邻行错开半格更像水印
        let gap = ((mh as f32) * (s.wm_gap as f32 / 100.0)).round() as i32;
        let step_x = mw as i32 + gap;
        let step_y = mh as i32 + gap;
        if step_x <= 0 || step_y <= 0 {
            return img;
        }
        let mut row = 0i32;
        let mut y = margin - step_y / 2;
        while y < h as i32 {
            let offset = if row % 2 == 0 { 0 } else { -step_x / 2 };
            let mut x = margin + offset;
            while x < w as i32 {
                blend_mask(&mut out, x, y, mw, mh, &mask, opacity);
                x += step_x;
            }
            y += step_y;
            row += 1;
        }
    } else {
        // 九宫格：0-2 上中下 × 0-2 左中右
        let col = (s.wm_pos % 3) as i32;
        let row = ((s.wm_pos / 3) % 3) as i32;
        let x = match col {
            0 => margin,
            1 => (w as i32 - mw as i32) / 2,
            _ => w as i32 - mw as i32 - margin,
        };
        let y = match row {
            0 => margin,
            1 => (h as i32 - mh as i32) / 2,
            _ => h as i32 - mh as i32 - margin,
        };
        blend_mask(&mut out, x, y, mw, mh, &mask, opacity);
    }

    DynamicImage::ImageRgba8(out)
}

/// 白色文字 + 覆盖率 alpha 叠到目标图上
fn blend_mask(dst: &mut RgbaImage, x0: i32, y0: i32, mw: u32, mh: u32, mask: &[u8], opacity: f32) {
    let (dw, dh) = dst.dimensions();
    for my in 0..mh {
        let y = y0 + my as i32;
        if y < 0 || y >= dh as i32 {
            continue;
        }
        for mx in 0..mw {
            let x = x0 + mx as i32;
            if x < 0 || x >= dw as i32 {
                continue;
            }
            let a = mask[(my * mw + mx) as usize] as f32 / 255.0 * opacity;
            if a <= 0.0 {
                continue;
            }
            let p = dst.get_pixel_mut(x as u32, y as u32);
            for c in 0..3 {
                p[c] = ((p[c] as f32) * (1.0 - a) + 255.0 * a).round() as u8;
            }
        }
    }
}

/// 文字里的占位符：{name} {date}（和命名模板同一套写法，水印先支持这两个够用）
fn expand_text(tpl: &str, stem: &str) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let days = (now / 86_400) as i64;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    tpl.replace("{name}", stem)
        .replace("{date}", &format!("{:04}{:02}{:02}", y, m, d))
}

/// GDI 把文字画进 32bpp DIB，取覆盖率作为 alpha。返回 (宽, 高, 覆盖率)。
#[cfg(target_os = "windows")]
fn rasterize_text(text: &str, px: f32) -> Option<(u32, u32, Vec<u8>)> {
    use windows_sys::Win32::Foundation::{RECT, SIZE};
    use windows_sys::Win32::Graphics::Gdi::*;
    use windows_sys::Win32::UI::WindowsAndMessaging::*;

    unsafe {
        let screen = GetDC(std::ptr::null_mut());
        if screen.is_null() {
            return None;
        }
        let dc = CreateCompatibleDC(screen);
        let face: Vec<u16> = "Microsoft YaHei UI\0".encode_utf16().collect();
        let font = CreateFontW(
            -(px.round() as i32),
            0,
            0,
            0,
            FW_SEMIBOLD as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET as u32,
            OUT_TT_PRECIS as u32,
            CLIP_DEFAULT_PRECIS as u32,
            ANTIALIASED_QUALITY as u32,
            DEFAULT_PITCH as u32 | FF_DONTCARE as u32,
            face.as_ptr(),
        );
        if font.is_null() {
            DeleteDC(dc);
            ReleaseDC(std::ptr::null_mut(), screen);
            return None;
        }
        let old = SelectObject(dc, font);

        // 先量尺寸
        let wide: Vec<u16> = text.encode_utf16().collect();
        let mut sz = SIZE { cx: 0, cy: 0 };
        GetTextExtentPoint32W(dc, wide.as_ptr(), wide.len() as i32, &mut sz);
        let pad = (px * 0.25).ceil() as i32;
        let mw = (sz.cx + pad * 2).max(2);
        let mh = (sz.cy + pad * 2).max(2);

        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: mw,
                biHeight: -mh,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                biSizeImage: 0,
                biXPelsPerMeter: 0,
                biYPelsPerMeter: 0,
                biClrUsed: 0,
                biClrImportant: 0,
            },
            bmiColors: [RGBQUAD { rgbBlue: 0, rgbGreen: 0, rgbRed: 0, rgbReserved: 0 }],
        };
        let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
        let bmp = CreateDIBSection(dc, &bmi, DIB_RGB_COLORS, &mut bits, std::ptr::null_mut(), 0);
        if bmp.is_null() || bits.is_null() {
            SelectObject(dc, old);
            DeleteObject(font);
            DeleteDC(dc);
            ReleaseDC(std::ptr::null_mut(), screen);
            return None;
        }
        let prev = SelectObject(dc, bmp);
        let n = (mw * mh) as usize;
        std::ptr::write_bytes(bits as *mut u8, 0, n * 4);
        SetBkMode(dc, TRANSPARENT as i32);
        SetTextColor(dc, 0x00FF_FFFF); // BGR: 白
        let mut rect = RECT { left: 0, top: 0, right: mw, bottom: mh };
        DrawTextW(dc, wide.as_ptr(), wide.len() as i32, &mut rect, DT_LEFT | DT_TOP | DT_SINGLELINE | DT_NOCLIP);

        // 从 DIB 取红通道当覆盖率（黑底白字）
        let raw = std::slice::from_raw_parts(bits as *const u8, n * 4);
        let mut mask = vec![0u8; n];
        for i in 0..n {
            mask[i] = raw[i * 4 + 2];
        }

        SelectObject(dc, prev);
        DeleteObject(bmp);
        SelectObject(dc, old);
        DeleteObject(font);
        DeleteDC(dc);
        ReleaseDC(std::ptr::null_mut(), screen);
        Some((mw as u32, mh as u32, mask))
    }
}

#[cfg(not(target_os = "windows"))]
fn rasterize_text(_text: &str, _px: f32) -> Option<(u32, u32, Vec<u8>)> {
    None
}
