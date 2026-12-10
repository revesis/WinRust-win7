// A folder pinned on the bar unfolds in an arc above it: the macOS Dock stack gesture drawn in WinRust's glass.
// Click (or rest on) the pin to unfold, click a tile to open it, click a folder tile to unfold that one in turn.
// Holding a drag over a pin or a folder tile unfolds it as well (spring-loading), and dropping on a folder tile
// moves the dragged files in. The panel is a per-pixel alpha window (UpdateLayeredWindow over a 32bpp DIB that
// GDI+ draws into), so the rounded tiles and the icons stay antialiased and clicks fall through the gaps.
#![allow(unsafe_op_in_unsafe_fn)]

use std::{
    cell::{Cell, RefCell},
    mem::{size_of, zeroed},
    os::windows::fs::MetadataExt,
    ptr::null_mut,
    sync::Once,
};
use winrust_common::style::{mix, pal, rgb, ui_face};
use windows::Win32::UI::Shell::{IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_BIGGERSIZEOK, SIIGBF_ICONONLY};
use windows_sys::Win32::{
    Foundation::*,
    Graphics::{Gdi::*, GdiPlus::*},
    System::{LibraryLoader::GetModuleHandleW, SystemInformation::GetTickCount64},
    UI::{
        Input::KeyboardAndMouse::{GetAsyncKeyState, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT, VK_LBUTTON},
        Shell::{DragAcceptFiles, DragFinish, DragQueryFileW, DragQueryPoint, SHFileOperationW, FO_MOVE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_SILENT, HDROP, SHFILEOPSTRUCTW},
        WindowsAndMessaging::*,
    },
};

const WM_MOUSELEAVE: u32 = 0x02A3;
const PF_ARGB: i32 = 0x0026_200A; // PixelFormat32bppARGB
const PF_PARGB: i32 = 0x000E_200B; // PixelFormat32bppPARGB: the shell hands its icons over premultiplied
const MAX_ITEMS: usize = 11; // tiles in one arc; the rest fold into one "+N" tile
const CLOSE_MS: u32 = 400; // grace for the pointer to travel from the bar into the fan
const SPRING_MS: u64 = 400; // a drag held this long over a folder unfolds it
const HIDDEN: u32 = 0x2; // FILE_ATTRIBUTE_HIDDEN
const SYSTEM: u32 = 0x4; // FILE_ATTRIBUTE_SYSTEM

/// One entry of the fan: a child of the folder, or the "+N" tile that stands for the ones that did not fit.
struct Item {
    path: String,            // what a click opens
    name: String,            // the pill on hover
    dir: bool,               // a folder: it unfolds instead of opening
    more: bool,              // the "+N" tile: it opens the folder itself, never another fan of it
    img: Cell<*mut GpImage>, // owned; drawn scaled
    pix: Box<[u32]>,         // the buffer `img` points into, kept alive next to it
}

#[derive(Clone, Copy)]
struct Geo {
    x: i32,
    y: i32, // window position on screen
    w: i32,
    h: i32,
    ox: i32,   // the pin's or tile's centre inside the window: the origin of the fan
    r: f32,    // radius to a tile's centre
    step: f32, // degrees between two tiles
    half: f32, // half the angle the outermost tiles span
    tile: i32,
    top: bool, // the bar is at the top of the screen: the fan opens downward
}

impl Geo {
    const EMPTY: Geo = Geo { x: 0, y: 0, w: 0, h: 0, ox: 0, r: 0.0, step: 0.0, half: 0.0, tile: 0, top: false };
}

/// One unfolded folder. Level 0 hangs on the bar's pin, deeper ones on a folder tile of the level before it.
struct Level {
    hw: HWND,
    folder: String,
    items: Vec<Item>,
    geo: Geo,
    hot: Cell<i32>,
}

thread_local! {
    static LEVELS: RefCell<Vec<Level>> = const { RefCell::new(Vec::new()) };
    // a drag is held over this folder since this moment (spring-loading)
    static SPRING: Cell<(String, u64)> = const { Cell::new((String::new(), 0)) };
}

static CLASS: Once = Once::new();

pub fn is_open() -> bool {
    LEVELS.with_borrow(|v| !v.is_empty())
}

/// The folder the fan was opened from (lower-case, empty when folded): a bar click on any other button folds it.
pub fn folder() -> String {
    LEVELS.with_borrow(|v| v.first().map(|l| l.folder.clone()).unwrap_or_default())
}

/// Unfolds `folder` above the bar button whose centre is `cx`, or folds it back when it is already out.
pub fn toggle(cx: i32, folder: &str) {
    let same = LEVELS.with_borrow(|v| v.len() == 1 && v[0].folder.eq_ignore_ascii_case(folder));
    close();
    if !same {
        unsafe { open_level(cx, crate::bar_top(), folder.to_string(), None) };
    }
}

pub fn close() {
    close_from(0);
}

/// Folds level `i` and everything unfolded from it.
fn close_from(i: usize) {
    let doomed: Vec<Level> = LEVELS.with_borrow_mut(|v| if i < v.len() { v.split_off(i) } else { Vec::new() });
    for lv in doomed {
        unsafe { DestroyWindow(lv.hw) };
        for it in lv.items {
            let img = it.img.get();
            if !img.is_null() {
                unsafe { GdipDisposeImage(img) };
            }
        }
    }
    SPRING.set((String::new(), 0));
}

/// Spring-loading: while a drag is held over a folder pin or a folder tile, unfold it after a moment so the drop
/// can go one level deeper. Called a few times a second by the bar.
pub fn spring() {
    let down = unsafe { GetAsyncKeyState(VK_LBUTTON as i32) } < 0;
    let (mut p, mut bar_rect): (POINT, RECT) = unsafe { (zeroed(), zeroed()) };
    unsafe { GetCursorPos(&mut p) };
    let bar = crate::BAR.load(std::sync::atomic::Ordering::Relaxed) as HWND;
    unsafe { GetWindowRect(bar, &mut bar_rect) };
    if !down {
        SPRING.set((String::new(), 0));
        return;
    }
    // over the bar: a folder pin
    let mut cand: Option<(String, i32, i32, Option<usize>)> = None; // folder, cx, base y, level to keep
    if p.x >= bar_rect.left && p.x < bar_rect.right && p.y >= bar_rect.top && p.y < bar_rect.bottom {
        let h = unsafe { crate::hit(bar, p.x - bar_rect.left, p.y - bar_rect.top) };
        if h >= 1 {
            if let Some(f) = crate::pin_folder(h) {
                cand = Some((f, unsafe { crate::tip_cx(&crate::bar_layout(bar), h) }, bar_rect.top, None));
            }
        }
    } else {
        // over an unfolded fan: a folder tile
        let n = LEVELS.with_borrow(|v| v.len());
        for i in (0..n).rev() {
            let found = LEVELS.with_borrow(|v| {
                let lv = v.get(i)?;
                let k = hit_at(i, p.x, p.y);
                let it = lv.items.get(k.max(0) as usize)?;
                (k >= 0).then(|| (k, lv.geo, it.path.clone(), it.dir))
            });
            let Some((k, g, path, dir)) = found else { continue };
            if dir {
                let (tx, ty) = unsafe { tile_screen(&g, k) };
                cand = Some((path, tx, ty, Some(i)));
            }
            break;
        }
    }
    let Some((folder, cx, base, keep)) = cand else {
        SPRING.set((String::new(), 0));
        return;
    };
    // already the deepest thing on screen: nothing to unfold
    let deepest = LEVELS.with_borrow(|v| v.last().map(|l| l.folder.eq_ignore_ascii_case(&folder)).unwrap_or(false));
    if deepest {
        SPRING.set((String::new(), 0));
        return;
    }
    let now = unsafe { GetTickCount64() };
    let (f, since) = SPRING.take();
    if !f.eq_ignore_ascii_case(&folder) {
        SPRING.set((folder, now));
        return;
    }
    if now.saturating_sub(since) < SPRING_MS {
        SPRING.set((f, since));
        return;
    }
    SPRING.set((String::new(), 0));
    match keep {
        None => {
            close();
            unsafe { open_level(cx, base, folder, None) };
        }
        Some(i) => {
            close_from(i + 1);
            unsafe { open_level(cx, base, folder, None) };
        }
    }
}

unsafe fn open_level(cx: i32, base: i32, folder: String, _parent: Option<HWND>) {
    // a tile that points back at the folder already unfolded (a junction, a shortcut) must not stack forever
    if LEVELS.with_borrow(|v| v.len() >= 5 || v.last().is_some_and(|l| l.folder.eq_ignore_ascii_case(&folder))) {
        return;
    }
    let items = read_items(&folder);
    if items.is_empty() {
        if is_open() {
            return; // a subfolder with nothing in it: leave the fan as it is
        }
        crate::open(&crate::wide(&folder)); // an empty folder has nothing to unfold
        return;
    }
    let geo = layout(cx, base, items.len());
    ensure_class();
    let class = crate::wide("topbar_fan");
    let hw = CreateWindowExW(
        WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_LAYERED,
        class.as_ptr(),
        std::ptr::null(),
        WS_POPUP,
        0,
        0,
        1,
        1,
        null_mut(),
        null_mut(),
        GetModuleHandleW(std::ptr::null()),
        std::ptr::null(),
    );
    if hw.is_null() {
        return;
    }
    LEVELS.with_borrow_mut(|v| v.push(Level { hw, folder, items, geo, hot: Cell::new(-1) }));
    let idx = LEVELS.with_borrow(|v| v.len()) - 1;
    DragAcceptFiles(hw, 1); // a drag dropped on a folder tile moves into it
    composite(idx);
    ShowWindow(hw, SW_SHOWNOACTIVATE);
}

fn layout(cx: i32, base: i32, n: usize) -> Geo {
    let tile = crate::sc(46);
    let gap = crate::sc(58) as f32;
    let step = if n > 1 { (148.0 / (n - 1) as f32).min(30.0) } else { 0.0 };
    // keep the tiles a tile apart along the arc; past the screen's height the fan tightens and they overlap a little
    let need = if n > 1 { gap / step.to_radians() } else { crate::sc(96) as f32 };
    let screen_h = unsafe { GetSystemMetrics(SM_CYSCREEN) };
    let top = crate::at_top();
    let room = if top { screen_h - base } else { base };
    let limit = (room as f32 - tile as f32).max(crate::sc(80) as f32);
    let r = need.min(limit).max(crate::sc(74) as f32);
    let half = step * (n - 1) as f32 / 2.0;
    let ao = (half + step * 0.5).to_radians().abs();
    let ext = ((r + tile as f32 * 0.62) * ao.sin()).round() as i32 + crate::sc(6);
    let (w, h) = (ext * 2, (r + tile as f32 * 0.62) as i32 + crate::sc(4));
    let x = (cx - ext).clamp(crate::sc(4), (unsafe { GetSystemMetrics(SM_CXSCREEN) } - w - crate::sc(4)).max(crate::sc(4)));
    let y = if top { base } else { base - h };
    Geo { x, y, w, h, ox: cx - x, r, step, half, tile, top }
}

unsafe fn ensure_class() {
    CLASS.call_once(|| {
        let class = crate::wide("topbar_fan");
        RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(fan_proc), hInstance: GetModuleHandleW(std::ptr::null()), hCursor: LoadCursorW(null_mut(), IDC_ARROW), lpszClassName: class.as_ptr(), ..zeroed() });
    });
}

/// Screen position of a tile's centre.
unsafe fn tile_screen(g: &Geo, i: i32) -> (i32, i32) {
    let (x, y) = polar(g, -g.half + g.step * i as f32, g.r);
    (g.x + x as i32, g.y + y as i32)
}

unsafe extern "system" fn fan_proc(hw: HWND, msg: u32, wp: usize, lp: isize) -> isize {
    let Some(idx) = LEVELS.with_borrow(|v| v.iter().position(|l| l.hw == hw)) else { return DefWindowProcW(hw, msg, wp, lp) };
    match msg {
        WM_MOUSEMOVE => {
            KillTimer(hw, 2);
            let mut tme = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hw, dwHoverTime: 0 };
            TrackMouseEvent(&mut tme);
            let i = hit_at(idx, (lp & 0xffff) as i16 as i32, (lp >> 16) as i16 as i32);
            let changed = LEVELS.with_borrow(|v| v.get(idx).map(|lv| lv.hot.replace(i) != i).unwrap_or(false));
            if changed {
                composite(idx); // the grown tile and the name pill follow the pointer
            }
            0
        }
        // the pointer left: fold this level and the ones unfolded from it, unless it comes right back
        WM_MOUSELEAVE => {
            SetTimer(hw, 2, CLOSE_MS, None);
            0
        }
        WM_TIMER if wp == 2 => {
            let (mut p, mut r): (POINT, RECT) = (zeroed(), zeroed());
            GetCursorPos(&mut p);
            GetWindowRect(hw, &mut r);
            // a fan unfolded on top of this one keeps it open: the pointer left this level to go deeper
            let deeper = LEVELS.with_borrow(|v| v.iter().skip(idx + 1).any(|lv| unsafe {
                let mut q: RECT = zeroed();
                GetWindowRect(lv.hw, &mut q);
                p.x >= q.left && p.x < q.right && p.y >= q.top && p.y < q.bottom
            }));
            if !deeper && !(p.x >= r.left && p.x < r.right && p.y >= r.top && p.y < r.bottom) {
                close_from(idx);
            }
            0
        }
        WM_LBUTTONDOWN => {
            let i = hit_at(idx, (lp & 0xffff) as i16 as i32, (lp >> 16) as i16 as i32);
            if i >= 0 {
                let it = LEVELS.with_borrow(|v| v.get(idx).and_then(|lv| lv.items.get(i as usize).map(|it| (it.path.clone(), it.dir, it.more))));
                let (tx, ty) = LEVELS.with_borrow(|v| v.get(idx).map(|lv| tile_screen(&lv.geo, i))).unwrap_or((0, 0));
                if let Some((path, dir, more)) = it {
                    if more {
                        // "+N" is the rest of this very folder: a fan of it would only repeat itself
                        close();
                        crate::open(&crate::wide(&path));
                    } else if dir {
                        close_from(idx + 1);
                        open_level(tx, ty + crate::sc(23), path, Some(hw));
                        LEVELS.with_borrow(|v| v.get(idx).map(|lv| lv.hot.set(i)));
                    } else {
                        close();
                        crate::open(&crate::wide(&path));
                    }
                }
            }
            0
        }
        WM_RBUTTONDOWN => {
            close();
            0
        }
        // a drag dropped on a folder tile moves the files in there
        WM_DROPFILES => {
            let hd = wp as HDROP;
            let (mut pt, mut files): (POINT, Vec<String>) = (zeroed(), Vec::new());
            DragQueryPoint(hd, &mut pt);
            let n = DragQueryFileW(hd, u32::MAX, null_mut(), 0);
            for i in 0..n {
                let len = DragQueryFileW(hd, i, null_mut(), 0) as usize;
                let mut b = vec![0u16; len + 1];
                DragQueryFileW(hd, i, b.as_mut_ptr(), b.len() as u32);
                files.push(String::from_utf16_lossy(&b[..len]));
            }
            DragFinish(hd);
            let i = hit_at(idx, pt.x, pt.y);
            let dest = LEVELS.with_borrow(|v| v.get(idx).and_then(|lv| lv.items.get(i.max(0) as usize).filter(|it| it.dir).map(|it| it.path.clone())));
            if let Some(dest) = dest {
                move_into(&files, &dest);
                close();
            }
            0
        }
        _ => DefWindowProcW(hw, msg, wp, lp),
    }
}

/// Index of the tile under a point in window coordinates, or -1 for the air between them.
fn hit_at(idx: usize, x: i32, y: i32) -> i32 {
    LEVELS.with_borrow(|v| {
        let Some(lv) = v.get(idx) else { return -1 };
        let g = lv.geo;
        let n = lv.items.len() as i32;
        if n == 0 {
            return -1;
        }
        let yu = if g.top { y } else { g.h - y }; // distance above the base
        let (dx, dy) = ((x - g.ox) as f32, yu as f32);
        let a = dx.atan2(dy).to_degrees(); // 0 = straight up, positive to the right
        let i = if g.step > 0.0 { ((a + g.half) / g.step).round() } else { 0.0 } as i32;
        let i = i.clamp(0, n - 1);
        // inside that tile's own square, not just inside its slot
        let (tx, ty) = polar(&g, -g.half + g.step * i as f32, g.r);
        let s = g.tile as f32 * 0.62;
        if (x as f32 - tx).abs() <= s && (y as f32 - ty).abs() <= s {
            i
        } else {
            -1
        }
    })
}

/// Moves dropped files into `dest` (Explorer's own move, so a cross-volume drop copies and the undo stack works).
fn move_into(files: &[String], dest: &str) {
    if files.is_empty() {
        return;
    }
    let mut from: Vec<u16> = Vec::new();
    for f in files {
        from.extend(f.encode_utf16());
        from.push(0);
    }
    from.push(0); // SHFileOperation wants a double NUL
    let mut to: Vec<u16> = dest.encode_utf16().collect();
    to.push(0);
    to.push(0);
    let mut op: SHFILEOPSTRUCTW = unsafe { zeroed() };
    op.wFunc = FO_MOVE;
    op.pFrom = from.as_ptr();
    op.pTo = to.as_ptr();
    op.fFlags = (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_SILENT) as u16;
    unsafe { SHFileOperationW(&mut op) };
}

/// Children of `folder`, folders first then by name, hidden ones left out (the file manager hides them too).
unsafe fn read_items(folder: &str) -> Vec<Item> {
    let rd = match std::fs::read_dir(folder) {
        std::result::Result::Ok(r) => r,
        _ => return Vec::new(),
    };
    let mut v: Vec<(bool, String, String)> = Vec::new();
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        if name.starts_with('.') || name.eq_ignore_ascii_case("desktop.ini") {
            continue;
        }
        let ft = match e.file_type() {
            std::result::Result::Ok(t) => t,
            _ => continue,
        };
        let hidden = e.metadata().map(|m| m.file_attributes() & (HIDDEN | SYSTEM) != 0).unwrap_or(false);
        if hidden {
            continue;
        }
        v.push((ft.is_dir(), name.to_lowercase(), e.path().to_string_lossy().to_string()));
    }
    v.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let rest = v.len().saturating_sub(MAX_ITEMS);
    v.truncate(MAX_ITEMS);
    let mut out: Vec<Item> = v
        .iter()
        .map(|(dir, lower, p)| {
            let name = std::path::Path::new(p).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| lower.clone());
            new_item(&name, p, *dir, false)
        })
        .collect();
    if rest > 0 {
        out.push(new_item(&format!("+{rest}"), folder, true, true));
    }
    out
}

unsafe fn new_item(label: &str, path: &str, dir: bool, more: bool) -> Item {
    let size = crate::sc(64).max(48);
    let (img, pix) = load_icon(path, size);
    Item { path: path.to_string(), name: label.to_string(), dir, more, img: Cell::new(img), pix }
}

/// The shell's own icon for a path, wrapped for GDI+ with the premultiplied alpha it comes with.
/// A `Box` keeps the pixels at one address while the GDI+ bitmap points into them.
unsafe fn load_icon(path: &str, size: i32) -> (*mut GpImage, Box<[u32]>) {
    let none = Box::new([0u32]);
    let wide: Vec<u16> = path.encode_utf16().chain([0]).collect();
    let f: IShellItemImageFactory = match SHCreateItemFromParsingName(windows::core::PCWSTR(wide.as_ptr()), None::<&windows::Win32::System::Com::IBindCtx>) {
        std::result::Result::Ok(f) => f,
        _ => return (null_mut(), none),
    };
    let hbm = match f.GetImage(windows::Win32::Foundation::SIZE { cx: size, cy: size }, SIIGBF_ICONONLY | SIIGBF_BIGGERSIZEOK) {
        std::result::Result::Ok(h) => h,
        _ => return (null_mut(), none),
    };
    let mut ds: DIBSECTION = zeroed();
    if GetObjectW(hbm.0, size_of::<DIBSECTION>() as i32, &mut ds as *mut _ as *mut _) == 0 || ds.dsBm.bmBits.is_null() {
        DeleteObject(hbm.0);
        return (null_mut(), none);
    }
    let (w, h) = (ds.dsBm.bmWidth, ds.dsBm.bmHeight.abs());
    let src = ds.dsBm.bmBits as *const u32;
    let stride = (ds.dsBm.bmWidthBytes / 4) as usize;
    let mut pix = vec![0u32; (w * h) as usize].into_boxed_slice();
    // the shell hands a bottom-up DIB over: flip it into a top-down copy the GDI+ bitmap can take as is
    for y in 0..h as usize {
        let row = if ds.dsBmih.biHeight > 0 { (h as usize - 1 - y) * stride } else { y * stride };
        pix[y * w as usize..y * w as usize + w as usize].copy_from_slice(&std::slice::from_raw_parts(src.add(row), w as usize));
    }
    DeleteObject(hbm.0);
    let mut img: *mut GpBitmap = null_mut();
    if GdipCreateBitmapFromScan0(w, h, w * 4, PF_PARGB, pix.as_ptr() as *const u8, &mut img) != 0 {
        return (null_mut(), none);
    }
    (img as *mut GpImage, pix)
}

// ---------- drawing ----------

/// Window coordinates of a point given as (angle in degrees, radius) around the fan's origin.
fn polar(g: &Geo, a: f32, r: f32) -> (f32, f32) {
    let (x, yu) = (g.ox as f32 + r * a.to_radians().sin(), r * a.to_radians().cos());
    (x, if g.top { yu } else { g.h as f32 - yu })
}

unsafe fn composite(idx: usize) {
    let (g, hot, tile) = LEVELS.with_borrow(|v| match v.get(idx) {
        Some(lv) => (lv.geo, lv.hot.get(), lv.geo.tile as f32),
        None => (Geo::EMPTY, -1, 0.0),
    });
    let (w, h) = (g.w, g.h);
    if w <= 0 || h <= 0 {
        return;
    }
    let hw = LEVELS.with_borrow(|v| v.get(idx).map(|lv| lv.hw)).unwrap_or(null_mut());

    // the name pill under the pointer's tile, laid out first so the tiles are drawn over it
    let mut pill = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    let mut label = String::new();
    if hot >= 0 {
        label = LEVELS.with_borrow(|v| v.get(idx).and_then(|lv| lv.items.get(hot as usize).map(|it| it.name.clone()))).unwrap_or_default();
        let dc = CreateCompatibleDC(null_mut());
        let face = crate::wide(ui_face());
        let f = CreateFontW(-crate::sc(12), 0, 0, 0, 600, 0, 0, 0, 1, 0, 0, 5, 0, face.as_ptr());
        let (tw, th) = crate::text_size(dc, f, &label);
        let (pw, ph) = ((tw + crate::sc(22)).min(crate::sc(220)), th + crate::sc(12));
        DeleteObject(f as HGDIOBJ);
        DeleteDC(dc);
        let (x, y) = polar(&g, -g.half + g.step * hot as f32, g.r);
        let left = (x as i32 - pw / 2).clamp(crate::sc(2), (w - pw - crate::sc(2)).max(crate::sc(2)));
        let top = (y as i32 + (tile * 0.62) as i32 + crate::sc(6)).min(h - ph - crate::sc(2)).max(crate::sc(2));
        pill = RECT { left, top, right: left + pw, bottom: top + ph };
    }

    let bi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER { biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: w, biHeight: -h, biPlanes: 1, biBitCount: 32, biCompression: BI_RGB, ..zeroed() },
        ..zeroed()
    };
    let mut bits: *mut core::ffi::c_void = null_mut();
    let dib = CreateDIBSection(null_mut(), &bi, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
    if dib.is_null() {
        return;
    }
    let mut bmp: *mut GpBitmap = null_mut();
    if GdipCreateBitmapFromScan0(w, h, w * 4, PF_ARGB, bits as *const u8, &mut bmp) != 0 {
        DeleteObject(dib);
        return;
    }
    let mut gr: *mut GpGraphics = null_mut();
    GdipGetImageGraphicsContext(bmp as *mut GpImage, &mut gr);
    GdipGraphicsClear(gr, 0);
    GdipSetSmoothingMode(gr, SmoothingModeAntiAlias);
    GdipSetPixelOffsetMode(gr, PixelOffsetModeHalf);
    GdipSetInterpolationMode(gr, InterpolationModeHighQualityBilinear);

    if pill.right > pill.left {
        if let Some(p) = rrect(pill.left as f32, pill.top as f32, (pill.right - pill.left) as f32, (pill.bottom - pill.top) as f32, crate::sc(9) as f32) {
            fill(gr, p, argb(0xFF, mix(pal().bg, rgb(0, 0, 0), 0.30)));
            GdipDeletePath(p);
        }
    }

    // a glass tile per item along the arc: the pointer's one grows and brightens, as a Dock icon does
    let rad = crate::sc(11) as f32;
    LEVELS.with_borrow(|v| {
        let Some(lv) = v.get(idx) else { return };
        for (i, it) in lv.items.iter().enumerate() {
            let i = i as i32;
            let on = i == hot;
            let s = if on { tile * 1.1 } else { tile };
            let (x, y) = polar(&g, -g.half + g.step * i as f32, g.r);
            let (left, top) = (x - s * 0.5, y - s * 0.5);
            // a soft drop shadow, then the glass: darker at the bottom, lighter at the top, like Aero's buttons
            if let Some(p) = rrect(left + 1.0, top + 2.0, s, s, rad) {
                fill(gr, p, argb(0x2E, rgb(0, 0, 0)));
                GdipDeletePath(p);
            }
            if let Some(p) = rrect(left, top, s, s, rad) {
                fill(gr, p, argb(if on { 0xF8 } else { 0xEC }, mix(pal().bg, pal().text, if on { 0.30 } else { 0.18 })));
                GdipDeletePath(p);
            }
            // the sheen: the top half lit, the very top edge brighter still
            if let Some(p) = rrect(left + 1.0, top + 1.0, s - 2.0, s * 0.5, rad) {
                fill(gr, p, argb(if on { 0x2A } else { 0x1C }, 0xFFFFFF));
                GdipDeletePath(p);
            }
            if let Some(p) = rrect(left, top, s, s, rad) {
                let edge = if on { argb(0xC0, pal().accent) } else { argb(0x66, mix(rgb(255, 255, 255), pal().text, 0.55)) };
                if let Some(pen) = pen(edge, 1.0) {
                    GdipDrawPath(gr, pen, p);
                    GdipDeletePen(pen);
                }
                GdipDeletePath(p);
            }
            let img = it.img.get();
            let is = s * 0.66;
            if !img.is_null() {
                GdipDrawImageRect(gr, img, x - is * 0.5, y - is * 0.5, is, is);
            } else if let Some(b) = brush(argb(0xC0, pal().accent)) {
                // no icon from the shell (a file type with no handler): a dot keeps the slot
                GdipFillEllipse(gr, b as *mut GpBrush, x - is * 0.24, y - is * 0.24, is * 0.48, is * 0.48);
                GdipDeleteBrush(b as *mut GpBrush);
            }
        }
    });
    GdipDeleteGraphics(gr);
    GdipDisposeImage(bmp as *mut GpImage);

    // straight ARGB up to here; the compositor wants it premultiplied
    let px = std::slice::from_raw_parts_mut(bits as *mut u32, (w * h) as usize);
    premultiply(px);

    let mdc = CreateCompatibleDC(null_mut());
    let old = SelectObject(mdc, dib as HGDIOBJ);
    if pill.right > pill.left {
        SetBkMode(mdc, TRANSPARENT as i32);
        let face = crate::wide(ui_face());
        let f = CreateFontW(-crate::sc(12), 0, 0, 0, 600, 0, 0, 0, 1, 0, 0, 5, 0, face.as_ptr());
        let of = SelectObject(mdc, f as HGDIOBJ);
        SetTextColor(mdc, pal().text);
        let mut r = RECT { left: pill.left + crate::sc(8), right: pill.right - crate::sc(8), ..pill };
        let text = crate::wide(&label);
        DrawTextW(mdc, text.as_ptr(), -1, &mut r, DT_CENTER | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS);
        SelectObject(mdc, of);
        DeleteObject(f as HGDIOBJ);
        // GDI wrote the text with the alpha byte cleared, but the pill is opaque: give those pixels their 255 back
        for y in pill.top.max(0)..pill.bottom.min(h) {
            for x in pill.left.max(0)..pill.right.min(w) {
                px[(y * w + x) as usize] |= 0xFF00_0000;
            }
        }
    }

    let sdc = GetDC(null_mut());
    let dst = POINT { x: g.x, y: g.y };
    let size = SIZE { cx: w, cy: h };
    let src = POINT { x: 0, y: 0 };
    let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: 255, AlphaFormat: AC_SRC_ALPHA as u8 };
    UpdateLayeredWindow(hw, sdc, &dst, &size, mdc, &src, 0, &blend, ULW_ALPHA);
    SelectObject(mdc, old);
    DeleteDC(mdc);
    ReleaseDC(null_mut(), sdc);
    DeleteObject(dib);
}

fn premultiply(px: &mut [u32]) {
    for p in px.iter_mut() {
        let a = *p >> 24;
        if a == 0 || a == 255 {
            continue;
        }
        let m = |c: u32| (c & 255) * a / 255;
        *p = a << 24 | m(*p >> 16) << 16 | m(*p >> 8) << 8 | m(*p & 255);
    }
}

fn argb(a: u32, c: u32) -> u32 {
    (a & 255) << 24 | (c & 255) << 16 | (c & 0xFF00) | (c >> 16 & 255)
}

unsafe fn brush(c: u32) -> Option<*mut GpSolidFill> {
    let mut b: *mut GpSolidFill = null_mut();
    (GdipCreateSolidFill(c, &mut b) == 0).then_some(b)
}

unsafe fn pen(c: u32, w: f32) -> Option<*mut GpPen> {
    let mut p: *mut GpPen = null_mut();
    (GdipCreatePen1(c, w, UnitPixel, &mut p) == 0).then_some(p)
}

unsafe fn fill(gr: *mut GpGraphics, p: *mut GpPath, c: u32) {
    if let Some(b) = brush(c) {
        GdipFillPath(gr, b as *mut GpBrush, p);
        GdipDeleteBrush(b as *mut GpBrush);
    }
}

unsafe fn rrect(x: f32, y: f32, w: f32, h: f32, r: f32) -> Option<*mut GpPath> {
    let d = (r * 2.0).min(w).min(h);
    let mut p: *mut GpPath = null_mut();
    if GdipCreatePath(FillModeAlternate, &mut p) != 0 {
        return None;
    }
    GdipAddPathArc(p, x, y, d, d, 180.0, 90.0);
    GdipAddPathArc(p, x + w - d, y, d, d, 270.0, 90.0);
    GdipAddPathArc(p, x + w - d, y + h - d, d, d, 0.0, 90.0);
    GdipAddPathArc(p, x, y + h - d, d, d, 90.0, 90.0);
    GdipClosePathFigure(p);
    Some(p)
}
