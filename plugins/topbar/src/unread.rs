//! The one unread state Windows 7 can still be told about: the pixels of the app's own window.
//!
//! WeChat 3.x draws its unread count itself (Duilib) and tells the shell nothing: no icon swap, no title, no tip, no
//! accessibility tree, no popup. While its window is *minimized* (still visible to Windows) `PrintWindow` renders it
//! off screen, so the rail's red badge can be looked at without the window ever coming up; closed to the tray the
//! render is black and we simply report nothing — silence beats a wrong badge.
//!
//! A separate thread does the looking, so a hung WeChat never stalls the bar.
use super::*;

/// The probe's last answer: the bar puts its soft light on the icon when this is on.
static ALERT: AtomicBool = AtomicBool::new(false);

pub(crate) fn alert() -> bool {
    ALERT.load(Relaxed)
}

/// Starts the look. Called once, from `main`.
pub(crate) fn spawn_probe() {
    thread::spawn(|| {
        // COM is not needed (no accessibility), GDI works on any thread; the loop only ever touches its own DCs
        loop {
            ALERT.store(wechat_unread(), Relaxed);
            thread::sleep(std::time::Duration::from_millis(2000));
        }
    });
}

/// WeChat's rail badge: `true` when the "Chats" button carries the red circle it draws for unread messages.
pub(crate) fn wechat_unread() -> bool {
    unsafe {
        let h = FindWindowW(wide("WeChatMainWndForPC").as_ptr(), null());
        // hidden (closed to the tray) renders black, and a missing window means WeChat is not running at all
        if h.is_null() || IsWindowVisible(h) == 0 {
            return false;
        }
        let mut cr: RECT = zeroed();
        if GetClientRect(h, &mut cr) == 0 || cr.right < 200 || cr.bottom < 200 {
            return false;
        }
        let (w, hh) = (cr.right, cr.bottom);
        let bi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER { biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: w, biHeight: -hh, biPlanes: 1, biBitCount: 32, biCompression: BI_RGB, ..zeroed() },
            ..zeroed()
        };
        let wdc = GetDC(null_mut());
        let mut bits: *mut core::ffi::c_void = null_mut();
        let dib = CreateDIBSection(wdc, &bi, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
        if dib.is_null() || bits.is_null() {
            ReleaseDC(null_mut(), wdc);
            return false;
        }
        let dc = CreateCompatibleDC(wdc);
        let old = SelectObject(dc, dib);
        // 0 = the plain print (flags 2, "full content", is Windows 8.1 and fails here)
        let drawn = windows_sys::Win32::Storage::Xps::PrintWindow(h, dc, 0) != 0;
        let found = drawn && red_badge(bits, w, hh);
        SelectObject(dc, old);
        DeleteObject(dib);
        DeleteDC(dc);
        ReleaseDC(null_mut(), wdc);
        found
    }
}

/// Looks at the rail's "Chats" button on a rendered window: the counts are at the same offset from the window's top
/// left whatever its size, laid out from a 950x650 window at 100 % (measured on WeChat 3.6.0.18).
unsafe fn red_badge(bits: *const core::ffi::c_void, w: i32, h: i32) -> bool {
    let s = h as f32 / 650.0;
    let (x0, x1) = ((8.0 * s) as i32, (60.0 * s) as i32);
    let (y0, y1) = ((88.0 * s) as i32, (135.0 * s) as i32);
    let px = std::slice::from_raw_parts(bits as *const u32, (w * h) as usize);
    let mut hits = 0;
    for y in y0.max(0)..y1.min(h) {
        for x in x0.max(0)..x1.min(w) {
            let p = px[(y * w + x) as usize]; // 32bpp DIB: blue, green, red, alpha
            let (r, g, b) = ((p >> 16) & 255, (p >> 8) & 255, p & 255);
            // WeChat's badge red is (250, 81, 81); the circle is ~130 px at 100 %, a stray pixel is not a badge
            if r >= 200 && (50..140).contains(&g) && (50..140).contains(&b) {
                hits += 1;
            }
        }
    }
    hits >= 30
}
