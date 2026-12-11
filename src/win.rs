//! Windows 专属：无边框窗口与系统强调色。
//!
//! 只做三件事，全是 Win32 层面的，不碰渲染：
//!
//! 1. **把系统边框关掉但保留缩放**。`with_decorations(false)` 之后窗口变成
//!    `WS_POPUP`，系统不再画标题栏，但也连带把"拖动边缘缩放"和 Aero Snap 一起拿走了。
//!    这里补回 `WS_THICKFRAME`，再接管两个消息：
//!    - `WM_NCCALCSIZE` 返回 0 → 客户区铺满整窗，不留任何系统边框
//!    - `WM_NCHITTEST` 自己算 → 边缘 6px 给缩放光标，标题条区域给 `HTCAPTION`
//!      （于是拖动、拖到屏幕边吸附全都是系统的原生行为）
//!    - `WM_NCLBUTTONDBLCLK` 自己处理 → 双击标题条最大化/还原
//!      （本该由 `DefWindowProc` 顺手做掉，但 winit 的 WndProc 把这条消息吃了）
//!
//! 2. **窗口按钮区不参与拖动**。标题条右侧是主题/强调色/最小化这些真控件，
//!    命中测试要把那块让回 `HTCLIENT`，否则点不到。
//!
//! 3. **读系统强调色**。`HKCU\Software\Microsoft\Windows\DWM\ColorizationColor`
//!    是「设置 → 个性化 → 颜色」里用户选的那个色，ARGB 打包成 DWORD。
//!
//! 所有函数都失败安全：拿不到 HWND 或调用失败就返回 false/None，
//! 窗口退化成"无边框、不能拖动缩放"，但程序照常跑。

#![cfg(target_os = "windows")]

use std::sync::atomic::{AtomicI32, AtomicIsize, Ordering};

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromWindow, ScreenToClient, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallWindowProcW, FindWindowW, GetClientRect, GetCursorPos, GetWindowLongPtrW, IsZoomed,
    SetWindowLongPtrW, SetWindowPos, ShowWindow, GWL_STYLE, GWLP_WNDPROC, HTBOTTOM, HTBOTTOMLEFT,
    HTBOTTOMRIGHT, HTCAPTION, HTCLIENT, HTLEFT, HTRIGHT, HTTOP, HTTOPLEFT, HTTOPRIGHT,
    NCCALCSIZE_PARAMS, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER,
    SW_MAXIMIZE, SW_RESTORE, WM_NCCALCSIZE, WM_NCHITTEST, WM_NCLBUTTONDBLCLK, WS_MAXIMIZEBOX,
    WS_MINIMIZEBOX, WS_THICKFRAME,
};

// ---------------------------------------------------------------- 命中测试用到的共享状态

/// 原来的 WndProc（winit 的），其余消息原样转交
static ORIG_PROC: AtomicIsize = AtomicIsize::new(0);
/// 标题条高度（物理像素）
static TITLE_H: AtomicI32 = AtomicI32::new(0);
/// 标题条右侧留给控件的宽度（物理像素），这块不当作拖动区
static CONTROLS_W: AtomicI32 = AtomicI32::new(0);
/// 缩放热区宽度（物理像素）
static RESIZE_EDGE: AtomicI32 = AtomicI32::new(6);

pub fn set_zones(title_h: i32, controls_w: i32) {
    TITLE_H.store(title_h.max(0), Ordering::Relaxed);
    CONTROLS_W.store(controls_w.max(0), Ordering::Relaxed);
}

/// 抓窗口句柄。标题是固定的，进程内也只有这一个窗口，够用。
fn find(title: &str) -> Option<HWND> {
    let wide: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
    let hwnd = unsafe { FindWindowW(std::ptr::null(), wide.as_ptr()) };
    if hwnd.is_null() {
        None
    } else {
        Some(hwnd as HWND)
    }
}

/// 装好无边框：补回缩放样式 + 接管 WndProc + 让 DWM 画圆角
pub fn attach(title: &str) -> bool {
    let Some(hwnd) = find(title) else {
        return false;
    };

    unsafe {
        // 先把我们的 WndProc 挂上去，后面 FRAMECHANGED 触发的重算才会走我们的逻辑
        let prev = GetWindowLongPtrW(hwnd, GWLP_WNDPROC) as isize;
        if prev == 0 {
            return false;
        }
        ORIG_PROC.store(prev, Ordering::Relaxed);
        SetWindowLongPtrW(hwnd, GWLP_WNDPROC, hook as *const () as isize);

        // 补回可缩放/可最大化的样式。WS_CAPTION 坚决不加，否则标题栏又回来了。
        let style = GetWindowLongPtrW(hwnd, GWL_STYLE) as u32;
        let style = style | WS_THICKFRAME | WS_MINIMIZEBOX | WS_MAXIMIZEBOX;
        SetWindowLongPtrW(hwnd, GWL_STYLE, style as isize);

        // 通知系统样式变了（客户区重新计算）
        SetWindowPos(
            hwnd,
            std::ptr::null_mut(),
            0,
            0,
            0,
            0,
            SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }

    round_corners(hwnd);
    true
}

/// Win11 的圆角 + 去掉那圈 1px 描边。Win10 上这两个属性不被支持，调用失败无所谓。
fn round_corners(hwnd: HWND) {
    use std::ffi::c_void;
    use windows_sys::Win32::Graphics::Dwm::{
        DwmSetWindowAttribute, DWMWA_WINDOW_CORNER_PREFERENCE,
    };

    const DWMWCP_ROUND: u32 = 2;

    // 只开圆角。边框那圈留给 DWM 的默认样式——强制关掉的话，
    // 浅色桌面上白窗口会没有轮廓，看着像浮在桌面上的一张贴纸。
    unsafe {
        let pref: u32 = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE as u32,
            &pref as *const u32 as *const c_void,
            4,
        );
    }
}

/// 我们的 WndProc：只截 NCCALCSIZE / NCHITTEST / NCLBUTTONDBLCLK，其余全部转交 winit
unsafe extern "system" fn hook(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        // 客户区 = 整个窗口。返回 0 表示不需要任何非客户区。
        WM_NCCALCSIZE if wp == 1 => {
            // 最大化时系统把窗口撑到工作区外一圈（可缩放边框的余量），
            // 客户区若照旧铺满，标题栏顶部和状态栏底部就会被切到屏幕外。
            // 这里直接把客户区钉在显示器工作区上。
            if IsZoomed(hwnd) != 0 {
                if let Some(work) = work_area(hwnd) {
                    let params = &mut *(lp as *mut NCCALCSIZE_PARAMS);
                    params.rgrc[0] = work;
                }
            }
            0
        }

        // 双击标题条 = 最大化/还原。
        // 这条本该由 DefWindowProc 顺手处理掉，但 winit 的 WndProc 把它吃了，
        // 双击标题条于是毫无反应。自己来一下，比转发给原 proc 稳。
        WM_NCLBUTTONDBLCLK if wp == HTCAPTION as WPARAM => {
            let cmd = if IsZoomed(hwnd) != 0 { SW_RESTORE } else { SW_MAXIMIZE };
            ShowWindow(hwnd, cmd);
            0
        }

        WM_NCHITTEST => {
            let mut pt = POINT { x: 0, y: 0 };
            if GetCursorPos(&mut pt) == 0 {
                return HTCLIENT as LRESULT;
            }
            // 用客户区坐标判断：最大化时窗口原点在屏幕外，窗口坐标会整体偏一圈
            if ScreenToClient(hwnd, &mut pt) == 0 {
                return HTCLIENT as LRESULT;
            }
            let mut rc = RECT {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            };
            if GetClientRect(hwnd, &mut rc) == 0 {
                return HTCLIENT as LRESULT;
            }

            let (w, h) = (rc.right - rc.left, rc.bottom - rc.top);
            let (x, y) = (pt.x, pt.y);

            // 最大化时不能缩放，否则会把窗口从最大状态拽下来
            if IsZoomed(hwnd) != 0 {
                return title_or_client(x, y, w);
            }

            let e = RESIZE_EDGE.load(Ordering::Relaxed);
            let left = x < e;
            let right = x >= w - e;
            let top = y < e;
            let bottom = y >= h - e;

            let hit = match (left, right, top, bottom) {
                (true, _, true, _) => HTTOPLEFT,
                (_, true, true, _) => HTTOPRIGHT,
                (true, _, _, true) => HTBOTTOMLEFT,
                (_, true, _, true) => HTBOTTOMRIGHT,
                (true, _, _, _) => HTLEFT,
                (_, true, _, _) => HTRIGHT,
                (_, _, true, _) => HTTOP,
                (_, _, _, true) => HTBOTTOM,
                _ => return title_or_client(x, y, w),
            };
            hit as LRESULT
        }

        _ => {
            let prev = ORIG_PROC.load(Ordering::Relaxed);
            if prev == 0 {
                return 0;
            }
            CallWindowProcW(
                Some(std::mem::transmute::<
                    isize,
                    unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT,
                >(prev)),
                hwnd,
                msg,
                wp,
                lp,
            )
        }
    }
}

/// 当前窗口所在显示器的工作区（屏幕坐标，已排除任务栏）
fn work_area(hwnd: HWND) -> Option<RECT> {
    unsafe {
        let mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        if mon.is_null() {
            return None;
        }
        let mut mi: MONITORINFO = std::mem::zeroed();
        mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        if GetMonitorInfoW(mon, &mut mi) == 0 {
            return None;
        }
        Some(mi.rcWork)
    }
}

/// 标题条给 HTCAPTION（系统负责拖动/双击最大化/贴边吸附），右侧控件区还回 HTCLIENT
#[inline]
fn title_or_client(x: i32, y: i32, w: i32) -> LRESULT {
    let title_h = TITLE_H.load(Ordering::Relaxed);
    let controls_w = CONTROLS_W.load(Ordering::Relaxed);
    if title_h > 0 && y < title_h && x < w - controls_w {
        HTCAPTION as LRESULT
    } else {
        HTCLIENT as LRESULT
    }
}

// ---------------------------------------------------------------- 系统强调色

/// 读「设置 → 个性化 → 颜色」里的强调色。
///
/// 注册表里存的是 `0xAARRGGBB`，alpha 那部分是历史遗留的不透明标记，丢掉即可。
pub fn system_accent() -> Option<[u8; 3]> {
    use std::ffi::c_void;
    use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};

    let sub: Vec<u16> = "Software\\Microsoft\\Windows\\DWM\0".encode_utf16().collect();
    let val: Vec<u16> = "ColorizationColor\0".encode_utf16().collect();

    let mut data: u32 = 0;
    let mut size: u32 = 4;
    let rc = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            sub.as_ptr(),
            val.as_ptr(),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            &mut data as *mut u32 as *mut c_void,
            &mut size,
        )
    };
    if rc != 0 || size != 4 {
        return None;
    }
    Some([
        ((data >> 16) & 0xFF) as u8,
        ((data >> 8) & 0xFF) as u8,
        (data & 0xFF) as u8,
    ])
}
