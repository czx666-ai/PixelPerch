//! Warp the last Dock minimisation in memory, one complete surface per frame.
use super::*;
use std::cell::RefCell;
use std::sync::Arc;
use windows::Win32::Foundation::SIZE;

pub(super) struct Image {
    w: usize,
    h: usize,
    px: Vec<u32>,
}

struct Last {
    window: isize,
    pid: u32,
    at: Instant,
    image: Arc<Image>,
}

thread_local! {
    static LAST: RefCell<Option<Last>> = const { RefCell::new(None) };
}

pub(crate) fn expire(clear: bool) {
    LAST.with_borrow_mut(|slot| {
        if clear || slot.as_ref().is_some_and(|s| s.at.elapsed().as_secs() >= 60
            || !winwatch::is_minimised(s.window) || winwatch::pid_of(s.window) != s.pid) {
            *slot = None;
        }
    });
}

struct Surface {
    dc: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u32,
    len: usize,
}

impl Surface {
    fn new(w: i32, h: i32) -> Option<Self> {
        if w < 1 || h < 1 || i64::from(w) * i64::from(h) > 10_000_000 { return None; }
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: w, biHeight: -h,
                biPlanes: 1, biBitCount: 32, biCompression: BI_RGB.0, ..Default::default()
            },
            ..Default::default()
        };
        unsafe {
            let dc = CreateCompatibleDC(None);
            if dc.is_invalid() { return None; }
            let mut bits = std::ptr::null_mut();
            let Ok(bmp) = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0) else {
                let _ = DeleteDC(dc);
                return None;
            };
            let old = SelectObject(dc, bmp.into());
            let s = Self { dc, bmp, old, bits: bits.cast(), len: (w*h) as usize };
            if old.is_invalid() || bits.is_null() { return None; }
            Some(s)
        }
    }

    fn pixels(&mut self) -> &mut [u32] {
        // A top-down 32-bit DIB has exactly width words per row.
        unsafe { std::slice::from_raw_parts_mut(self.bits, self.len) }
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            let _ = DeleteObject(self.bmp.into());
            let _ = DeleteDC(self.dc);
        }
    }
}

fn read_window(hwnd: HWND, r: RectI) -> Option<Image> {
    let (w, h) = (r.width(), r.height());
    let mut dst = Surface::new(w, h)?;
    unsafe {
        // Never copy the desktop, other windows, or a layered overlay.
        let dc = GetWindowDC(Some(hwnd));
        if dc.is_invalid() { return None; }
        let done = BitBlt(dst.dc, 0, 0, w, h, Some(dc), 0, 0, SRCCOPY);
        let _ = GdiFlush();
        ReleaseDC(Some(hwnd), dc);
        done.ok()?;
    }
    let pixels = dst.pixels();
    let first = pixels[0] & 0xffffff;
    if pixels.iter().step_by(37).all(|v| v & 0xffffff == first) { return None; }
    Some(Image { w: w as usize, h: h as usize, px: pixels.to_vec() })
}

pub(super) fn picture(h: isize, pid: u32, end: RectI, opening: bool) -> Option<Arc<Image>> {
    let hwnd = HWND(h as *mut _);
    let mut affinity = 0;
    if pid == 0 || (unsafe { GetWindowDisplayAffinity(hwnd, &mut affinity) }.is_ok() && affinity != 0) {
        expire(true);
        return None;
    }
    if opening {
        expire(false);
        return LAST.with_borrow_mut(|slot| {
            if slot.as_ref().is_some_and(|s| s.window == h && s.pid == pid) {
                slot.take().map(|s| s.image)
            } else { None }
        });
    }
    expire(true);
    let img = Arc::new(read_window(hwnd, end)?);
    LAST.with_borrow_mut(|slot| *slot = Some(Last {
        window: h, pid, at: Instant::now(), image: img.clone(),
    }));
    Some(img)
}

// Interpolate RGB together in three independent 16-bit lanes.
#[inline(always)]
fn blend(a: u32, b: u32, f: u32) -> u32 {
    let pack = |c: u32| u64::from(c & 0xff00ff) | (u64::from(c & 0xff00) << 24);
    let q = (pack(a) * u64::from(256-f) + pack(b) * u64::from(f)) >> 8;
    (q as u32 & 0xff00ff) | ((q >> 24) as u32 & 0xff00)
}

fn draw(img: &Image, out: &mut [u32], width: usize, icon: RectI, end: RectI, t: f32) {
    out.fill(0);
    let x0 = icon.left.min(end.left);
    let y0 = end.top;
    let top = line(icon, end, 0., t).2;
    let height = line(icon, end, 1., t).2 - top;
    for j in 0..height {
        let u = (j as f32 + 0.5) / height as f32;
        let (l, r, _) = line(icon, end, u, t);
        let start = (j + top - y0) as usize * width + (l-x0) as usize;
        let row = &mut out[start..start+(r-l) as usize];
        let v = (u * img.h as f32 - 0.5).clamp(0., (img.h - 1) as f32);
        let first = v as usize * img.w;
        let next = (first + img.w).min(img.px.len() - img.w);
        let fy = (v.fract() * 256.) as u32;
        let step = ((img.w as i64) << 16) / row.len() as i64;
        let mut phase = (step - 65536) / 2;
        for dst in row {
            let pos = phase.clamp(0, ((img.w-1) as i64) << 16) as usize;
            let a = pos >> 16;
            let b = (a + 1).min(img.w-1);
            let fx = ((pos >> 8) & 255) as u32;
            let sample = |base: usize| blend(img.px[base+a], img.px[base+b], fx);
            *dst = blend(sample(first), sample(next), fy) | 0xff000000;
            phase += step;
        }
    }
}

pub(super) fn animate(img: &Image, icon: RectI, end: RectI, opening: bool, pace: f32, id: u64) -> Option<()> {
    let pos = POINT { x: icon.left.min(end.left), y: end.top };
    let size = SIZE { cx: icon.right.max(end.right)-pos.x, cy: icon.bottom.max(end.bottom)-pos.y };
    let mut dst = Surface::new(size.cx, size.cy)?;
    let flags = WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT | WS_EX_LAYERED;
    let popup = Popup(unsafe {
        CreateWindowExW(flags, w!("STATIC"), w!(""), WS_POPUP, pos.x, pos.y,
            size.cx, size.cy, None, None, None, None).ok()?
    });
    let start = Instant::now();
    let duration = if opening { 0.44 } else { 0.39 } * pace;
    let mut shown = false;
    loop {
        if id != SERIAL.load(Ordering::Relaxed) { return Some(()); }
        let clock = (start.elapsed().as_secs_f32() / duration).min(1.);
        let t = if opening { clock } else { 1.-clock };
        draw(img, dst.pixels(), size.cx as usize, icon, end, t);
        let alpha = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8, AlphaFormat: AC_SRC_ALPHA as u8,
            SourceConstantAlpha: (255. * smooth(t*6.)) as u8, BlendFlags: 0,
        };
        unsafe {
            UpdateLayeredWindow(popup.0, None, Some(&pos), Some(&size), Some(dst.dc),
                Some(&POINT::default()), COLORREF(0), Some(&alpha), ULW_ALPHA).ok()?;
            if !shown { let _ = ShowWindow(popup.0, SW_SHOWNOACTIVATE); shown = true; }
            DwmFlush().ok()?;
        }
        if clock >= 1. { return Some(()); }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const ICON: RectI = RectI { left: 560, right: 608, top: 620, bottom: 668 };
    const END: RectI = RectI { left: 140, right: 760, top: 110, bottom: 520 };

    fn fixture() -> Image {
        let px = (0..410*620).map(|i| {
            let (x,y) = (i%620, i/620);
            if y < 38 { 0x182844 } else if x < 118 { 0x314f71 }
            else if y < 186 { 0x207aab + x*64 }
            else if x%150 < 132 && y%54 < 34 { 0xb5e2ed } else { 0xf0f7fe }
        }).collect();
        Image { w: 620, h: 410, px }
    }

    #[test]
    fn each_row_is_solid_and_the_foot_folds_first() {
        let mut out = vec![0; 620*558];
        let img = fixture();
        draw(&img, &mut out, 620, ICON, END, 0.5);
        let widths: Vec<_> = out.chunks_exact(620).filter_map(|row| {
            let left = row.iter().position(|p| *p != 0)?;
            let right = row.iter().rposition(|p| *p != 0).unwrap();
            assert!(row[left..=right].iter().all(|p| p >> 24 == 255));
            Some(right-left+1)
        }).collect();
        assert!(widths[0] > 5 * widths.last().unwrap());
        draw(&img, &mut out, 620, ICON, END, 1.);
        assert_eq!(out[123*620+231], img.px[123*620+231] | 0xff000000);
        assert_eq!(blend(0xff0000, 0x00ffff, 128), 0x7f7f7f);
    }

    #[test]
    #[ignore = "plays a synthetic window on the desktop"]
    fn desktop_folds_a_coloured_window() {
        let id = SERIAL.load(Ordering::Relaxed);
        for opening in [true, false] {
            animate(&fixture(), ICON, END, opening, 1., id).unwrap();
        }
    }
}
