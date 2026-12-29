//! A bottom dock pulls a window out in horizontal strips. DWM owns the
//! picture. Nothing is captured to disk or written to another app's window.
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{COLORREF, HWND, POINT, RECT};
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BOOL, w};

use super::winwatch;
use crate::layout::RectI;

const ROWS: i32 = 48;
static SERIAL: AtomicU64 = AtomicU64::new(0);

fn smooth(x: f32) -> f32 {
    let x = x.clamp(0., 1.);
    x * x * (3. - 2. * x)
}

// The top travels first. The foot stays narrow until the last third.
fn line(icon: RectI, end: RectI, u: f32, t: f32) -> (i32, i32, i32) {
    let mix = |a: i32, b: i32, k: f32| (a as f32 + (b - a) as f32 * k).round() as i32;
    let fan = smooth((t - 0.42 * smooth(u)) / 0.58);
    let y = mix(mix(icon.top, end.top, smooth(t / 0.87)),
                mix(icon.bottom, end.bottom, smooth((t - 0.25) / 0.75)), u);
    (mix(icon.left, end.left, fan), mix(icon.right, end.right, fan), y)
}

fn eligible(icon: RectI, end: RectI) -> bool {
    icon.width() > 0 && icon.height() > 0 && end.height() >= 140 && end.width() >= 160
        && icon.top >= end.bottom - 32 && icon.left.abs_diff(end.left) < 16384
        && icon.top.abs_diff(end.top) < 16384 && end.width() < 16384
}

fn placement(hwnd: HWND) -> Option<RectI> {
    let mut p = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
    let mut m = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    unsafe {
        GetWindowPlacement(hwnd, &mut p).ok()?;
        if !GetMonitorInfoW(MonitorFromRect(&p.rcNormalPosition, MONITOR_DEFAULTTONEAREST), &mut m).as_bool() {
            return None;
        }
    }
    let mut r = p.rcNormalPosition;
    if p.flags.contains(WPF_RESTORETOMAXIMIZED) {
        r = m.rcWork;
    } else {
        let dx = m.rcWork.left - m.rcMonitor.left;
        let dy = m.rcWork.top - m.rcMonitor.top;
        r.left += dx;
        r.right += dx;
        r.top += dy;
        r.bottom += dy;
    }
    Some(RectI { left: r.left, top: r.top, right: r.right, bottom: r.bottom })
}

struct Popup(HWND);
impl Drop for Popup {
    fn drop(&mut self) {
        unsafe { let _ = DestroyWindow(self.0); }
    }
}

struct Strip(isize);
impl Drop for Strip {
    fn drop(&mut self) {
        unsafe { let _ = DwmUnregisterThumbnail(self.0); }
    }
}

fn paint(icon: RectI, end: RectI, src: Option<isize>, opening: bool, pace: f32, id: u64) -> Option<()> {
    let x = icon.left.min(end.left);
    let y = end.top;
    let width = icon.right.max(end.right) - x;
    let height = icon.bottom.max(end.bottom) - y;
    let flags = WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT;
    // Static's white fill is the translucent launch sheet until an app exists.
    let (extra, style) = if src.is_some() { (WS_EX_NOREDIRECTIONBITMAP, 0) } else { (WS_EX_LAYERED, 6) };
    let popup = Popup(unsafe {
        CreateWindowExW(flags | extra, w!("STATIC"), w!(""), WS_POPUP | WINDOW_STYLE(style),
                        x, y, width, height, None, None, None, None).ok()?
    });
    let mut strips = Vec::new();
    let mut size = windows::Win32::Foundation::SIZE::default();
    if let Some(h) = src {
        for i in 0..ROWS {
            let s = Strip(unsafe { DwmRegisterThumbnail(popup.0, HWND(h as *mut _)).ok()? });
            if i == 0 {
                size = unsafe { DwmQueryThumbnailSourceSize(s.0).ok()? };
                if size.cx < 1 || size.cy < ROWS { return None; }
            }
            strips.push(s);
        }
    }
    let start = Instant::now();
    let duration = if opening { 0.36 } else { 0.29 } * pace;
    let mut shown = false;
    loop {
        if id != SERIAL.load(Ordering::Relaxed) { return None; }
        let clock = (start.elapsed().as_secs_f32() / duration).min(1.);
        let t = if opening { clock } else { 1. - clock };
        let edge = |i| line(icon, end, i as f32 / ROWS as f32, t);
        if src.is_none() {
            let mut path = Vec::with_capacity(2 * (ROWS + 1) as usize);
            for i in 0..=ROWS {
                let (l, _, row) = edge(i);
                path.push(POINT { x: l - x, y: row - y });
            }
            for i in (0..=ROWS).rev() {
                let (_, r, row) = edge(i);
                path.push(POINT { x: r - x, y: row - y });
            }
            unsafe {
                let region = CreatePolygonRgn(&path, WINDING);
                if region.is_invalid() { return None; }
                if SetWindowRgn(popup.0, Some(region), true) == 0 {
                    let _ = DeleteObject(region.into());
                    return None;
                }
                let alpha = (126. * smooth(t * 6.) * (1. - smooth((t - 0.42) / 0.58))) as u8;
                SetLayeredWindowAttributes(popup.0, COLORREF(0), alpha, LWA_ALPHA).ok()?;
            }
        } else {
            for (i, strip) in strips.iter().enumerate() {
                let i = i as i32;
                let (l, r, a) = edge(i);
                let b = edge(i + 1).2;
                let p = DWM_THUMBNAIL_PROPERTIES {
                    dwFlags: DWM_TNP_RECTDESTINATION | DWM_TNP_RECTSOURCE | DWM_TNP_VISIBLE | DWM_TNP_OPACITY,
                    rcDestination: RECT { left: l-x, top: a-y, right: r-x, bottom: b.max(a+1)-y },
                    rcSource: RECT { left: 0, top: size.cy*i/ROWS, right: size.cx, bottom: size.cy*(i+1)/ROWS },
                    opacity: (255. * smooth(t * 5.)) as u8,
                    fVisible: BOOL((b > a) as i32),
                    ..Default::default()
                };
                unsafe { DwmUpdateThumbnailProperties(strip.0, &p).ok()?; }
            }
        }
        if !shown {
            unsafe { let _ = ShowWindow(popup.0, SW_SHOWNOACTIVATE); }
            shown = true;
        }
        if clock >= 1. { break; }
        unsafe { DwmFlush().ok()?; }
        std::thread::sleep(Duration::from_millis(2));
    }
    Some(())
}

pub(super) fn launch(icon: RectI, screen: RectI) {
    let dx = screen.width() / 5;
    let dy = screen.height() / 6;
    let end = RectI { left: screen.left + dx, top: screen.top + dy, right: screen.right - dx, bottom: screen.bottom - dy };
    if eligible(icon, end) && crate::ui::hover::animations_on() {
        let pace = super::pace();
        let id = SERIAL.fetch_add(1, Ordering::Relaxed) + 1;
        let _ = std::thread::Builder::new().name("launch sheet".into()).spawn(move || {
            paint(icon, end, None, true, pace, id);
        });
    }
}

pub(super) fn window(h: isize, icon: Option<RectI>, opening: bool) -> bool {
    let Some(icon) = icon else { return false };
    let hwnd = HWND(h as *mut _);
    if !crate::ui::hover::animations_on() || opening != winwatch::is_minimised(h)
        || winwatch::comes_back_fullscreen(hwnd) || winwatch::is_fullscreen_window(hwnd)
        || winwatch::shell_panel_in_front().is_some() { return false; }
    let end = if opening { placement(hwnd) } else {
        let mut r = RECT::default();
        if unsafe { GetWindowRect(hwnd, &mut r) }.is_err() { return false; }
        Some(RectI { left: r.left, top: r.top, right: r.right, bottom: r.bottom })
    };
    let Some(end) = end.filter(|r| eligible(icon, *r)) else { return false };
    let pace = super::pace();
    let id = SERIAL.fetch_add(1, Ordering::Relaxed) + 1;
    if !opening { winwatch::minimize(h); }
    let turn = winwatch::next_turn();
    let pid = winwatch::pid_of(h);
    let front = unsafe { GetForegroundWindow() }.0 as isize;
    let started = std::thread::Builder::new().name("dock genie".into()).spawn(move || {
        paint(icon, end, Some(h), opening, pace, id);
        if opening && SERIAL.load(Ordering::Relaxed) == id && winwatch::pid_of(h) == pid && pid != 0
            && unsafe { GetForegroundWindow() }.0 as isize == front && winwatch::is_minimised(h) {
            winwatch::finish_genie(h, turn);
        }
    });
    !opening || started.is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    const ICON: RectI = RectI { left: -210, right: -162, top: 980, bottom: 1028 };
    const APP: RectI = RectI { left: -1550, right: -400, top: 120, bottom: 880 };

    #[test]
    #[ignore = "shows a temporary test window on the desktop"]
    fn desktop_composes_both_effects() {
        let icon = RectI { left: 510, right: 558, top: 620, bottom: 668 };
        let end = RectI { left: 140, right: 760, top: 110, bottom: 520 };
        let id = SERIAL.load(Ordering::Relaxed);
        paint(icon, end, None, true, 1., id).expect("launch sheet");
        let test = Popup(unsafe {
            CreateWindowExW(WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE, w!("STATIC"), w!(""),
                WS_POPUP | WINDOW_STYLE(6), 140, 110, 620, 410, None, None, None, None).unwrap()
        });
        unsafe {
            let _ = ShowWindow(test.0, SW_SHOWNOACTIVATE);
            DwmFlush().unwrap();
            let _ = ShowWindow(test.0, SW_SHOWMINNOACTIVE);
        }
        for opening in [false, true] {
            paint(icon, end, Some(test.0.0 as isize), opening, 1., id).expect("DWM strips");
        }
    }

    #[test]
    fn strips_start_at_the_button_and_end_at_the_window() {
        assert_eq!(line(ICON, APP, 0., 0.), (-210, -162, 980));
        assert_eq!(line(ICON, APP, 1., 1.), (-1550, -400, 880));
        assert!(eligible(ICON, APP));
        assert!(!eligible(APP, ICON));
    }

    #[test]
    fn the_neck_opens_last_and_rows_never_cross() {
        for k in 0..=100 {
            let t = k as f32 / 100.;
            let mut last = i32::MIN;
            for i in 0..=ROWS {
                let (l, r, y) = line(ICON, APP, i as f32 / ROWS as f32, t);
                assert!(r > l && y >= last);
                last = y;
            }
        }
        let (l, r, _) = line(ICON, APP, 1., 0.4);
        assert_eq!(r-l, ICON.width());
    }
}
