//! Keep one texture source for the reverse animation, in memory only.
use super::*;
use std::cell::RefCell;
use std::sync::Arc;


pub(super) struct Image {
    pub w: usize,
    pub h: usize,
    pub px: Vec<u32>,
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
