//! The GPU draws the original bend in one pass. Live strips cover unavailable textures.
mod gpu;
pub(super) fn warm() { gpu::warm(); }
pub(super) mod source;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use windows::Win32::Foundation::{COLORREF, HWND, POINT, RECT};
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BOOL, w};

use super::winwatch;
use crate::layout::RectI;

const ROWS: i32 = 96;
const MAX_BANDS: usize = 112;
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

// Keep source boundaries fixed across frames to avoid crawling text. The
// shoulder and foot move less than the middle, so give the bend more samples.
fn boundaries(n: usize, height: i32) -> Vec<i32> {
    let mut cuts = vec![0];
    for i in 1..n {
        let p = i as f32 / n as f32;
        let u = p + 0.88 * (p - smooth(p));
        let ideal = (u * height as f32).round() as i32;
        cuts.push(ideal.clamp(cuts[i-1]+1, height-(n-i) as i32));
    }
    cuts.push(height);
    cuts
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
struct Band {
    left: i32, right: i32, top: i32, bottom: i32,
    from: i32, to: i32,
}

// Shared, exclusive boundaries. Merge identical runs and collect subpixel
// slivers into the next visible band instead of discarding their source rows.
fn plan(icon: RectI, end: RectI, t: f32, cuts: &[i32], out: &mut Vec<Band>) {
    out.clear();
    let h = *cuts.last().unwrap();
    let mut top = line(icon, end, 0., t).2;
    let last = line(icon, end, 1., t).2;
    let mut from = 0;
    for &cut in &cuts[1..] {
        let bottom = line(icon, end, cut as f32 / h as f32, t).2;
        if bottom <= top { continue; }
        let to = if bottom == last { h } else { cut };
        let mid = (from + to) as f32 / (2. * h as f32);
        let (left, right, _) = line(icon, end, mid, t);
        if let Some(prev) = out.last_mut()
            && prev.left == left && prev.right == right {
            prev.to = to;
            prev.bottom = bottom;
        } else {
            out.push(Band { left, right, top, bottom, from, to });
        }
        top = bottom;
        from = to;
        if bottom == last { break; }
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
        let source = HWND(h as *mut _);
        let first = Strip(unsafe { DwmRegisterThumbnail(popup.0, source).ok()? });
        size = unsafe { DwmQueryThumbnailSourceSize(first.0).ok()? };
        if size.cx < 1 || size.cy < 1 { return None; }
        strips.push(first);
        let count = (end.height() as usize / 7).clamp(72, MAX_BANDS).min(size.cy as usize);
        for _ in 1..count {
            if id != SERIAL.load(Ordering::Relaxed) { return None; }
            let Ok(handle) = (unsafe { DwmRegisterThumbnail(popup.0, source) }) else { break };
            strips.push(Strip(handle));
        }
        if strips.len() < 2 { return None; }
    }
    let cuts = boundaries(strips.len(), size.cy);
    let mut path = Vec::with_capacity(2 * (ROWS + 1) as usize);
    let mut bands = Vec::with_capacity(strips.len());
    let mut prior = Vec::with_capacity(strips.len());
    let mut prior_opacity = 0;
    #[cfg(test)]
    let mut samples = Vec::new();
    let start = Instant::now();
    let duration = if opening { 0.36 } else { 0.29 } * pace;
    let mut shown = false;
    loop {
        if id != SERIAL.load(Ordering::Relaxed) { return None; }
        let clock = (start.elapsed().as_secs_f32() / duration).min(1.);
        let t = if opening { clock } else { 1. - clock };
        let edge = |i| line(icon, end, i as f32 / ROWS as f32, t);
        if src.is_none() {
            path.clear();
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
            plan(icon, end, t, &cuts, &mut bands);
            let opacity = (255. * smooth(t * 5.)) as u8;
            for (i, band) in bands.iter().enumerate() {
                if prior_opacity == opacity && prior.get(i) == Some(band) { continue; }
                let p = DWM_THUMBNAIL_PROPERTIES {
                    dwFlags: DWM_TNP_RECTDESTINATION | DWM_TNP_RECTSOURCE | DWM_TNP_VISIBLE | DWM_TNP_OPACITY,
                    rcDestination: RECT { left: band.left-x, top: band.top-y, right: band.right-x, bottom: band.bottom-y },
                    rcSource: RECT { left: 0, top: band.from, right: size.cx, bottom: band.to },
                    opacity, fVisible: BOOL(1), ..Default::default()
                };
                unsafe { DwmUpdateThumbnailProperties(strips[i].0, &p).ok()?; }
            }
            for i in bands.len()..prior.len() {
                let p = DWM_THUMBNAIL_PROPERTIES { dwFlags: DWM_TNP_VISIBLE, fVisible: BOOL(0), ..Default::default() };
                unsafe { DwmUpdateThumbnailProperties(strips[i].0, &p).ok()?; }
            }
            std::mem::swap(&mut bands, &mut prior);
            prior_opacity = opacity;
        }
        if !shown {
            unsafe { let _ = ShowWindow(popup.0, SW_SHOWNOACTIVATE); }
            shown = true;
        }
        unsafe { DwmFlush().ok()?; }
        #[cfg(test)]
        samples.push(start.elapsed().as_micros());
        if clock >= 1. { break; }
    }
    #[cfg(test)]
    println!("{} bands, {} frames in {} us, longest interval {} us", strips.len(), samples.len(),
        start.elapsed().as_micros(), samples.windows(2).map(|a| a[1]-a[0]).max().unwrap_or(0));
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
            if gpu::animate(None, icon, end, true, pace, id).is_err() {
                paint(icon, end, None, true, pace, id);
            }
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
    if !opening { winwatch::minimize(h); }
    let turn = winwatch::next_turn();
    let front = unsafe { GetForegroundWindow() }.0 as isize;
    let started = std::thread::Builder::new().name("dock genie".into()).spawn(move || {
        if !picture.as_deref().is_some_and(|pic| gpu::animate(Some(pic), icon, end, opening, pace, id).is_ok()) {
            paint(icon, end, Some(h), opening, pace, id);
        }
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
        let pic = source::Image { w: 1060, h: 640, px };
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
        gpu::animate(Some(&restored), icon, r, true, 1., id).unwrap();
        assert!(source::picture(h, pid, r, true).is_none());
    }

    #[test]
    fn every_source_and_destination_row_is_used_once() {
        for h in [144, 410, 760, 1080, 2160] {
            let cuts = boundaries(MAX_BANDS.min(h as usize), h);
            let mut bands = Vec::new();
            for k in 0..=120 {
                let t = k as f32 / 120.;
                plan(ICON, APP, t, &cuts, &mut bands);
                assert_eq!(bands[0].from, 0);
                assert_eq!(bands.last().unwrap().to, h);
                assert_eq!(bands[0].top, line(ICON, APP, 0., t).2);
                assert_eq!(bands.last().unwrap().bottom, line(ICON, APP, 1., t).2);
                assert!(bands.iter().all(|b| b.to > b.from && b.bottom > b.top && b.right > b.left));
                assert!(bands.windows(2).all(|b| b[0].to == b[1].from && b[0].bottom == b[1].top));
            }
        }
    }

    #[test]
    fn bend_has_smaller_steps_than_the_original_48_strips() {
        let mut bands = Vec::new();
        let mut jump = |cuts: &[i32]| {
            plan(ICON, APP, 0.5, cuts, &mut bands);
            bands.windows(2).map(|p| p[0].left.abs_diff(p[1].left)).max().unwrap()
        };
        let old = jump(&(0..=48).map(|i| i*760/48).collect::<Vec<_>>());
        let new = jump(&boundaries(760 / 7, 760));
        println!("midpoint maximum horizontal step {old} -> {new} px");
        assert!(new * 2 < old);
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
