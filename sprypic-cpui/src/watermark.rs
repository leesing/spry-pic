//! 水印：文字 / 图片，九宫格定位、平铺、透明度、颜色、旋转。

use crate::model::Settings;
use image::{DynamicImage, RgbaImage};

/// 水印贴片：RGBA 小图，alpha 即覆盖率
struct Stamp {
    w: u32,
    h: u32,
    rgba: Vec<u8>,
}

/// 把水印画到图片上。返回画好的图（没开水印直接原样返回）。
pub fn apply(img: DynamicImage, s: &Settings, stem: &str) -> DynamicImage {
    // 「只加水印」隐含开启水印，避免出现 wm_only=true 而 wm_on=false 的无效组合
    if !s.wm_on && !s.wm_only {
        return img;
    }
    let stamp = if s.wm_kind == 1 {
        build_image_stamp(s, img.width(), img.height())
    } else {
        build_text_stamp(s, stem, img.width(), img.height())
    };
    let Some(stamp) = stamp else {
        return img;
    };
    let stamp = if s.wm_angle % 360 != 0 {
        rotate_stamp(stamp, s.wm_angle % 360)
    } else {
        stamp
    };

    let mut out = img.to_rgba8();
    let (w, h) = out.dimensions();
    if w == 0 || h == 0 {
        return img;
    }
    let opacity = s.wm_opacity.clamp(0, 100) as f32 / 100.0;
    if opacity <= 0.0 {
        return img;
    }
    let margin = ((w.min(h) as f32) * (s.wm_margin as f32 / 100.0)).round() as i32;

    if s.wm_tile {
        // 平铺：行距 / 列距 = 贴片高 * (1 + 间距%)，相邻行错开半格
        let gap = ((stamp.h as f32) * (s.wm_gap as f32 / 100.0)).round() as i32;
        let step_x = stamp.w as i32 + gap;
        let step_y = stamp.h as i32 + gap;
        if step_x <= 0 || step_y <= 0 {
            return img;
        }
        let mut row = 0i32;
        let mut y = margin - step_y / 2;
        while y < h as i32 {
            let offset = if row % 2 == 0 { 0 } else { -step_x / 2 };
            let mut x = margin + offset;
            while x < w as i32 {
                blend_stamp(&mut out, &stamp, x, y, opacity);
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
            1 => (w as i32 - stamp.w as i32) / 2,
            _ => w as i32 - stamp.w as i32 - margin,
        };
        let y = match row {
            0 => margin,
            1 => (h as i32 - stamp.h as i32) / 2,
            _ => h as i32 - stamp.h as i32 - margin,
        };
        blend_stamp(&mut out, &stamp, x, y, opacity);
    }

    DynamicImage::ImageRgba8(out)
}

/// 文字水印：GDI 栅格化成 alpha 遮罩，再染成设定颜色
fn build_text_stamp(s: &Settings, stem: &str, w: u32, h: u32) -> Option<Stamp> {
    let text = expand_text(&s.wm_text, stem);
    if text.trim().is_empty() {
        return None;
    }
    let px = ((w as f32 * s.wm_size as f32 / 100.0).clamp(10.0, h as f32 * 0.5)).round();
    let (mw, mh, mask) = rasterize_text(&text, px, &s.wm_font)?;
    let r = ((s.wm_color >> 16) & 0xFF) as u8;
    let g = ((s.wm_color >> 8) & 0xFF) as u8;
    let b = (s.wm_color & 0xFF) as u8;
    let mut rgba = vec![0u8; (mw * mh * 4) as usize];
    for i in 0..(mw * mh) as usize {
        rgba[i * 4] = r;
        rgba[i * 4 + 1] = g;
        rgba[i * 4 + 2] = b;
        rgba[i * 4 + 3] = mask[i];
    }
    Some(Stamp { w: mw, h: mh, rgba })
}

/// 图片水印：加载图片、按原图宽度比例缩放
fn build_image_stamp(s: &Settings, img_w: u32, img_h: u32) -> Option<Stamp> {
    let path = s.wm_image.trim();
    if path.is_empty() {
        return None;
    }
    let img = image::open(path).ok()?;
    // 宽度占比是「相对水印图片自身的宽度」：100% = 原始大小
    let scale = s.wm_img_scale as f32 / 100.0;
    let mut tw = img.width() as f32 * scale;
    let mut th = img.height() as f32 * scale;
    // 超尺寸保护：水印比目标图还大时等比缩小到刚好装下，别一张水印盖满整张图
    if img_w > 0 && img_h > 0 && tw > 0.0 && th > 0.0 {
        let fit = (img_w as f32 / tw).min(img_h as f32 / th).min(1.0);
        if fit < 1.0 {
            tw *= fit;
            th *= fit;
        }
    }
    let target_w = tw.round().max(8.0) as u32;
    let target_h = th.round().max(8.0) as u32;
    let resized = img.resize_exact(target_w, target_h, image::imageops::FilterType::Lanczos3);
    let rgba = resized.to_rgba8();
    let (w, h) = rgba.dimensions();
    let raw = rgba.into_raw();
    Some(Stamp { w, h, rgba: raw })
}

/// 按覆盖率 alpha 把贴片叠到目标图上
fn blend_stamp(dst: &mut RgbaImage, stamp: &Stamp, x0: i32, y0: i32, opacity: f32) {
    let (dw, dh) = dst.dimensions();
    for sy in 0..stamp.h {
        let y = y0 + sy as i32;
        if y < 0 || y >= dh as i32 {
            continue;
        }
        for sx in 0..stamp.w {
            let x = x0 + sx as i32;
            if x < 0 || x >= dw as i32 {
                continue;
            }
            let si = ((sy * stamp.w + sx) * 4) as usize;
            let a = stamp.rgba[si + 3] as f32 / 255.0 * opacity;
            if a <= 0.0 {
                continue;
            }
            let p = dst.get_pixel_mut(x as u32, y as u32);
            for c in 0..3 {
                p[c] = ((p[c] as f32) * (1.0 - a) + stamp.rgba[si + c] as f32 * a)
                    .round()
                    .clamp(0.0, 255.0) as u8;
            }
        }
    }
}

/// 旋转贴片（最近邻即可：水印本身有抗锯齿，旋转后主要看轮廓）
fn rotate_stamp(stamp: Stamp, deg: u32) -> Stamp {
    let rad = (deg as f32).to_radians();
    let (sin, cos) = rad.sin_cos();
    let (w, h) = (stamp.w as f32, stamp.h as f32);
    let nw = ((w * cos.abs() + h * sin.abs()).ceil() as u32).max(1);
    let nh = ((w * sin.abs() + h * cos.abs()).ceil() as u32).max(1);
    let mut rgba = vec![0u8; (nw * nh * 4) as usize];
    let (cx, cy) = (w * 0.5, h * 0.5);
    let (ncx, ncy) = (nw as f32 * 0.5, nh as f32 * 0.5);
    for y in 0..nh {
        for x in 0..nw {
            let dx = x as f32 + 0.5 - ncx;
            let dy = y as f32 + 0.5 - ncy;
            // 反向旋转回原图坐标
            let sx = dx * cos + dy * sin + cx;
            let sy = -dx * sin + dy * cos + cy;
            let (ix, iy) = (sx.floor() as i32, sy.floor() as i32);
            if ix < 0 || iy < 0 || ix >= stamp.w as i32 || iy >= stamp.h as i32 {
                continue;
            }
            let si = ((iy as u32 * stamp.w + ix as u32) * 4) as usize;
            let di = ((y * nw + x) * 4) as usize;
            rgba[di..di + 4].copy_from_slice(&stamp.rgba[si..si + 4]);
        }
    }
    Stamp { w: nw, h: nh, rgba }
}

/// 文字里的占位符：{name} {date}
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
fn rasterize_text(text: &str, px: f32, family: &str) -> Option<(u32, u32, Vec<u8>)> {
    use windows_sys::Win32::Foundation::{RECT, SIZE};
    use windows_sys::Win32::Graphics::Gdi::*;

    unsafe {
        let screen = GetDC(std::ptr::null_mut());
        if screen.is_null() {
            return None;
        }
        let dc = CreateCompatibleDC(screen);
        let chosen = family.trim();
        let face_name = if chosen.is_empty() {
            "Microsoft YaHei UI"
        } else {
            chosen
        };
        let face: Vec<u16> = face_name.encode_utf16().chain(std::iter::once(0)).collect();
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
        SetTextColor(dc, 0x00FF_FFFF);
        let mut rect = RECT { left: 0, top: 0, right: mw, bottom: mh };
        DrawTextW(
            dc,
            wide.as_ptr(),
            wide.len() as i32,
            &mut rect,
            DT_LEFT | DT_TOP | DT_SINGLELINE | DT_NOCLIP,
        );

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
fn rasterize_text(_text: &str, _px: f32, _family: &str) -> Option<(u32, u32, Vec<u8>)> {
    None
}
