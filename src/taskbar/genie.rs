//! Draw the original curve on one GPU surface, including the fallback sheet.
mod gpu;
pub(super) fn warm() { gpu::warm(); }
pub(super) mod source;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use windows::Win32::Foundation::{HWND, RECT};
#[cfg(test)]
use windows::Win32::Foundation::COLORREF;
#[cfg(test)]
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::WindowsAndMessaging::*;
#[cfg(test)]
use windows::core::w;

use super::winwatch;
use crate::layout::RectI;

#[cfg(test)]
const ROWS: i32 = 96;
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
        && icon.top > end.top && end.bottom <= icon.bottom + icon.height().max(32) && icon.left.abs_diff(end.left) < 16384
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

fn render(pic: Option<&source::Image>, icon: RectI, end: RectI, opening: bool, pace: f32, id: u64, mut restore: impl FnMut() -> Option<isize>) {
    let result = gpu::present(pic, icon, end, opening, pace, id, &mut restore);
    // Also handle a missing texture or GPU failure before the final frame.
    if opening { restore(); }
    if result.is_err() { crate::log::debug("Genie: GPU unavailable"); }
    // Optional local diagnosis. No process names, titles or image data.
    if std::env::var_os("PIXELPERCH_GENIE_DIAGNOSTICS").is_some() {
        let status = if result.is_err() { "native" } else if pic.is_some() { "texture" } else { "sheet" };
        let _ = std::fs::write(crate::config::data_dir().join("genie-path.txt"), status);
    }
}

pub(super) fn launch(icon: RectI, screen: RectI) {
    let dx = screen.width() / 5;
    let dy = screen.height() / 6;
    let end = RectI { left: screen.left + dx, top: screen.top + dy, right: screen.right - dx, bottom: screen.bottom - dy };
    if eligible(icon, end) && crate::ui::hover::animations_on() {
        let pace = super::pace();
        let id = SERIAL.fetch_add(1, Ordering::Relaxed) + 1;
        let _ = std::thread::Builder::new().name("launch sheet".into()).spawn(move || {
            render(None, icon, end, true, pace, id, || None);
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
    let pid = winwatch::pid_of(h);
    let picture = source::picture(h, pid, end, opening);
    // Maximised windows can extend a resize border beyond the work area.
    // Avoid rescaling the last frame by those few pixels during the handoff.
    let end = picture.as_ref().map(|pic| pic.bounds).filter(|r| {
        r.left.abs_diff(end.left) <= 24 && r.top.abs_diff(end.top) <= 24
            && r.right.abs_diff(end.right) <= 24 && r.bottom.abs_diff(end.bottom) <= 24
            && eligible(icon, *r)
    }).unwrap_or(end);
    if !opening { winwatch::minimize(h); }
    let turn = winwatch::next_turn();
    let front = unsafe { GetForegroundWindow() }.0 as isize;
    let started = std::thread::Builder::new().name("dock genie".into()).spawn(move || {
        let mut requested = false;
        render(picture.as_deref(), icon, end, opening, pace, id, || {
            if requested || !opening || SERIAL.load(Ordering::Relaxed) != id
                || winwatch::pid_of(h) != pid || pid == 0
                || unsafe { GetForegroundWindow() }.0 as isize != front || !winwatch::is_minimised(h) {
                return None;
            }
            requested = true;
            // A slow app must not hold up the renderer or subsequent clicks.
            if std::thread::Builder::new().name("dock restore".into())
                .spawn(move || winwatch::finish_genie(h, turn)).is_err() {
                winwatch::finish_genie(h, turn);
            }
            Some(h)
        });
    });
    !opening || started.is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    const ICON: RectI = RectI { left: -210, right: -162, top: 980, bottom: 1028 };
    const APP: RectI = RectI { left: -1550, right: -400, top: 120, bottom: 880 };

    #[test]
    #[ignore = "animates a generated test pattern on the desktop"]
    fn desktop_gpu_warps_pattern() {
        let icon = RectI { left: 914, right: 962, top: 760, bottom: 808 };
        let end = RectI { left: 90, right: 1150, top: 70, bottom: 710 };
        let id = SERIAL.load(Ordering::Relaxed);
        let px = (0..1060*640).map(|i| {
            let (x,y) = (i%1060, i/1060);
            if y < 42 { 0x263055 } else if x < 182 { 0x424b7e }
            else if y < 245 { 0x176ea1 + x*32 }
            else if x%206 < 179 && y%64 < 42 { 0xb5e2ed } else { 0xf0f7fe }
        }).collect();
        let pic = source::Image { bounds: end, w: 1060, h: 640, px };
        gpu::animate(None, icon, end, true, 1., id).unwrap();
        for opening in [true, false, true, false] {
            gpu::animate(Some(&pic), icon, end, opening, 1., id).unwrap();
        }
    }

    #[test]
    #[ignore = "shows a disposable patterned window and exercises its actual window DC"]
    fn desktop_reads_and_reopens_test_window() {
        use windows::Win32::Foundation::HWND;
        let r = RectI { left: 140, right: 760, top: 110, bottom: 520 };
        let icon = RectI { left: 510, right: 558, top: 620, bottom: 668 };
        let id = SERIAL.load(Ordering::Relaxed);
        let test = Popup(unsafe {
            CreateWindowExW(WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE,
                w!("STATIC"), w!(""), WS_POPUP | WINDOW_STYLE(6), r.left, r.top,
                r.width(), r.height(), None, None, None, None).unwrap()
        });
        let h = test.0.0 as isize;
        let pid = winwatch::pid_of(h);
        unsafe {
            let _ = ShowWindow(test.0, SW_SHOWNOACTIVATE);
            let _ = UpdateWindow(test.0);
            let dc = GetDC(Some(test.0));
            for i in 0..8 {
                let brush = CreateSolidBrush(COLORREF(0xb24411+i*0x070900));
                let rect = RECT { left: 12, right: 580, top: i as i32 * 48, bottom: i as i32 * 48 + 35 };
                FillRect(dc, &rect, brush);
                let _ = DeleteObject(brush.into());
            }
            ReleaseDC(Some(test.0), dc);
            DwmFlush().unwrap();
        }
        let image = source::picture(h, pid, r, false).expect("window pixels");
        assert_eq!(image.px[20*620+30] & 0xffffff, 0x1144b2);
        unsafe { let _ = ShowWindow(HWND(h as *mut _), SW_SHOWMINNOACTIVE); }
        gpu::animate(Some(&image), icon, r, false, 1., id).unwrap();
        let restored = source::picture(h, pid, r, true).expect("reverse");
        assert!(std::sync::Arc::ptr_eq(&restored, &image));
        let mut calls = 0;
        gpu::present(Some(&restored), icon, r, true, 1., id, &mut || {
            calls += 1;
            unsafe { let _ = ShowWindow(test.0, SW_SHOWNOACTIVATE); }
            Some(h)
        }).unwrap();
        assert_eq!(calls, 1);
        assert!(!winwatch::is_minimised(h));
        assert!(source::picture(h, pid, r, true).is_none());
    }

    #[test]
    #[ignore = "renders a disposable text control"]
    fn print_window_reads_client_pixels() {
        let r = RectI { left: 10, right: 630, top: 10, bottom: 420 };
        let test = Popup(unsafe {
            CreateWindowExW(WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE, w!("STATIC"),
                w!("PixelPerch   Texture   0123456789   Texture   PixelPerch"), WS_POPUP | WINDOW_STYLE(0x201),
                10, 10, 620, 410, None, None, None, None).unwrap()
        });
        // Wait for the new control to paint before asking for its pixels.
        unsafe {
            let _ = ShowWindow(test.0, SW_SHOWNOACTIVATE);
            let _ = UpdateWindow(test.0);
            DwmFlush().unwrap();
        }
        assert!(source::read_window(test.0, r, true).is_some());
    }

    #[test]
    fn maximised_windows_can_overlap_the_auto_hidden_dock() {
        let icon = RectI { left: 800, top: 1008, right: 864, bottom: 1072 };
        let app = RectI { left: -8, top: -8, right: 1928, bottom: 1088 };
        assert!(eligible(icon, app));
        assert!(!eligible(icon, RectI { bottom: 2000, ..app }));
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
