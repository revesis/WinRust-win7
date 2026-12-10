// A folder pinned on the bar unfolds in an arc above it: the macOS Dock stack gesture drawn in WinRust's glass.
// Click the pin to unfold, click an item to open it, move away or click elsewhere to close. The fan is a per-pixel
// alpha window (UpdateLayeredWindow), so the rounded tiles and the icons keep clean antialiased edges on Windows 7.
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
    System::LibraryLoader::GetModuleHandleW,
    UI::{
        Input::KeyboardAndMouse::{TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT},
        WindowsAndMessaging::*,
    },
};

const WM_MOUSELEAVE: u32 = 0x02A3;
const PF_ARGB: i32 = 0x0026_200A; // PixelFormat32bppARGB
const PF_PARGB: i32 = 0x000E_200B; // PixelFormat32bppPARGB: the shell hands its icons over premultiplied
const MAX_ITEMS: usize = 11; // icons in the arc; the rest fold into one "+N" tile
const CLOSE_MS: u32 = 400; // grace for the pointer to travel from the bar into the fan
const HIDDEN: u32 = 0x2; // FILE_ATTRIBUTE_HIDDEN
const SYSTEM: u32 = 0x4; // FILE_ATTRIBUTE_SYSTEM

/// One entry of the fan: a child of the folder, or the "+N" tile that stands for the ones that did not fit.
struct Item {
    path: String,            // what a click opens
    name: String,            // the pill on hover
    img: Cell<*mut GpImage>, // owned; drawn scaled
    pix: Box<[u32]>,         // the buffer `img` points into, kept alive next to it
}

#[derive(Clone, Copy)]
struct Geo {
    x: i32,
    y: i32, // window position on screen
    w: i32,
    h: i32,
    ox: i32,   // the pin's centre inside the window: the origin of the fan
    r: f32,    // radius to a tile's centre
    step: f32, // degrees between two tiles
    half: f32, // half the angle the outermost tiles span
    tile: i32,
    top: bool, // the bar is at the top of the screen: the fan opens downward
}

impl Geo {
    const EMPTY: Geo = Geo { x: 0, y: 0, w: 0, h: 0, ox: 0, r: 0.0, step: 0.0, half: 0.0, tile: 0, top: false };
}

thread_local! {
    static WND: Cell<HWND> = const { Cell::new(null_mut()) };
    static ITEMS: RefCell<Vec<Item>> = const { RefCell::new(Vec::new()) };
    static FOLDER: RefCell<String> = const { RefCell::new(String::new()) };
    static GEO: Cell<Geo> = const { Cell::new(Geo::EMPTY) };
    static HOT: Cell<i32> = const { Cell::new(-1) };
}

static CLASS: Once = Once::new();

pub fn is_open() -> bool {
    WND.get() != null_mut()
}

/// The folder on show (lower-case, empty when folded): a bar click on any other button folds it first.
pub fn folder() -> String {
    FOLDER.with_borrow(|f| f.clone())
}

/// Unfolds `folder` above the bar button whose centre is `cx`, or folds it back when it is already out.
pub fn toggle(cx: i32, folder: &str) {
    let same = is_open() && FOLDER.with_borrow(|f| f == folder);
    close();
    if !same {
        unsafe { show(cx, folder) };
    }
}

pub fn close() {
    let hw = WND.get();
    if hw.is_null() {
        return;
    }
    WND.set(null_mut());
    unsafe { DestroyWindow(hw) };
    ITEMS.with_borrow_mut(|v| {
        for it in v.drain(..) {
            let img = it.img.get();
            if !img.is_null() {
                unsafe { GdipDisposeImage(img) };
            }
        }
    });
    FOLDER.with_borrow_mut(String::clear);
    HOT.set(-1);
}

unsafe fn show(cx: i32, folder: &str) {
    let items = read_items(folder);
    if items.is_empty() {
        crate::open(&crate::wide(folder)); // an empty folder has nothing to unfold
        return;
    }
    let n = items.len();
    let tile = crate::sc(46);
    let gap = crate::sc(58) as f32;
    let step = if n > 1 { (148.0 / (n - 1) as f32).min(30.0) } else { 0.0 };
    // keep the tiles a tile apart along the arc; past the screen's height the fan tightens and they overlap a little
    let need = if n > 1 { gap / step.to_radians() } else { crate::sc(96) as f32 };
    let screen_h = GetSystemMetrics(SM_CYSCREEN);
    let avail = if crate::at_top() { (screen_h - crate::bar_h()) as f32 } else { crate::bar_top() as f32 };
    let limit = (avail - tile as f32).max(crate::sc(80) as f32);
    let r = need.min(limit).max(crate::sc(74) as f32);
    let half = step * (n - 1) as f32 / 2.0;
    let ao = (half + step * 0.5).to_radians().abs();
    let ext = ((r + tile as f32 * 0.62) * ao.sin()).round() as i32 + crate::sc(6);
    let (w, h) = (ext * 2, (r + tile as f32 * 0.62) as i32 + crate::sc(4));
    let base = if crate::at_top() { crate::bar_h() } else { crate::bar_top() };
    let x = (cx - ext).clamp(crate::sc(4), (GetSystemMetrics(SM_CXSCREEN) - w - crate::sc(4)).max(crate::sc(4)));
    let y = if crate::at_top() { base } else { base - h };
    GEO.set(Geo { x, y, w, h, ox: cx - x, r, step, half, tile, top: crate::at_top() });
    ITEMS.with_borrow_mut(|v| *v = items);
    FOLDER.with_borrow_mut(|f| *f = folder.to_string());
    HOT.set(-1);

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
    WND.set(hw);
    composite(hw);
    ShowWindow(hw, SW_SHOWNOACTIVATE);
}

unsafe fn ensure_class() {
    CLASS.call_once(|| {
        let class = crate::wide("topbar_fan");
        RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(fan_proc), hInstance: GetModuleHandleW(std::ptr::null()), hCursor: LoadCursorW(null_mut(), IDC_ARROW), lpszClassName: class.as_ptr(), ..zeroed() });
    });
}

unsafe extern "system" fn fan_proc(hw: HWND, msg: u32, wp: usize, lp: isize) -> isize {
    match msg {
        WM_MOUSEMOVE => {
            KillTimer(hw, 2);
            let mut tme = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hw, dwHoverTime: 0 };
            TrackMouseEvent(&mut tme);
            let i = hit((lp & 0xffff) as i16 as i32, (lp >> 16) as i16 as i32);
            if i != HOT.replace(i) {
                composite(hw); // the grown tile and the name pill follow the pointer
            }
            0
        }
        // the pointer left: fold back, unless it comes right back (it has to cross the bar's edge to do that)
        WM_MOUSELEAVE => {
            SetTimer(hw, 2, CLOSE_MS, None);
            0
        }
        WM_TIMER if wp == 2 => {
            let (mut p, mut r): (POINT, RECT) = (zeroed(), zeroed());
            GetCursorPos(&mut p);
            GetWindowRect(hw, &mut r);
            if !(p.x >= r.left && p.x < r.right && p.y >= r.top && p.y < r.bottom) {
                close();
            }
            0
        }
        WM_LBUTTONDOWN => {
            let i = hit((lp & 0xffff) as i16 as i32, (lp >> 16) as i16 as i32);
            if i >= 0 {
                let path = ITEMS.with_borrow(|v| v.get(i as usize).map(|it| it.path.clone()));
                close();
                if let Some(p) = path {
                    crate::open(&crate::wide(&p));
                }
            }
            0
        }
        WM_RBUTTONDOWN => {
            close();
            0
        }
        _ => DefWindowProcW(hw, msg, wp, lp),
    }
}

/// Index of the tile under a point in window coordinates, -1 for the air between them.
unsafe fn hit(x: i32, y: i32) -> i32 {
    let g = GEO.get();
    let n = ITEMS.with_borrow(|v| v.len()) as i32;
    if n == 0 {
        return -1;
    }
    let yu = if g.top { y } else { g.h - y }; // distance above the bar
    let (dx, dy) = ((x - g.ox) as f32, yu as f32);
    let a = dx.atan2(dy).to_degrees(); // 0 = straight up, positive to the right
    let i = if g.step > 0.0 { ((a + g.half) / g.step).round() } else { 0.0 } as i32;
    let i = i.clamp(0, n - 1);
    // inside that tile's own square, not just inside its slot
    let (tx, ty) = polar(&g, -g.half + g.step * i as f32, g.r);
    let s = g.tile as f32 * 0.62;
    if (x as f32 - tx).abs() <= s && (y as f32 - ty).abs() <= s { i } else { -1 }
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
        .map(|(_, lower, p)| {
            let name = std::path::Path::new(p).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| lower.clone());
            new_item(&name, p)
        })
        .collect();
    if rest > 0 {
        out.push(new_item(&format!("+{rest}"), folder));
    }
    out
}

unsafe fn new_item(label: &str, path: &str) -> Item {
    let size = crate::sc(64).max(48);
    let (img, pix) = load_icon(path, size);
    Item { path: path.to_string(), name: label.to_string(), img: Cell::new(img), pix }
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

unsafe fn composite(hw: HWND) {
    let g = GEO.get();
    let (w, h) = (g.w, g.h);
    if w <= 0 || h <= 0 {
        return;
    }
    let hot = HOT.get();
    let tile = g.tile as f32;

    // the name pill under the pointer's tile, laid out first so the tiles are drawn over it
    let mut pill = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    let mut label = String::new();
    if hot >= 0 {
        label = ITEMS.with_borrow(|v| v.get(hot as usize).map(|it| it.name.clone())).unwrap_or_default();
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
            fill(gr, p, argb(0xFF, mix(pal().bg, rgb(0, 0, 0), 0.35)));
            GdipDeletePath(p);
        }
    }

    // a glass tile per item along the arc: the pointer's one grows and brightens, as a Dock icon does
    ITEMS.with_borrow(|items| {
        for (i, it) in items.iter().enumerate() {
            let i = i as i32;
            let on = i == hot;
            let s = if on { tile * 1.1 } else { tile };
            let (x, y) = polar(&g, -g.half + g.step * i as f32, g.r);
            let (left, top) = (x - s * 0.5, y - s * 0.5);
            if let Some(p) = rrect(left + 1.0, top + 2.0, s, s, crate::sc(11) as f32) {
                fill(gr, p, argb(0x22, rgb(0, 0, 0)));
                GdipDeletePath(p);
            }
            if let Some(p) = rrect(left, top, s, s, crate::sc(11) as f32) {
                let a = if on { 0xF8 } else { 0xE8 };
                fill(gr, p, argb(a, mix(pal().bg, pal().text, if on { 0.28 } else { 0.16 })));
                let edge = if on { argb(0xB0, pal().accent) } else { argb(0x58, mix(pal().bg, pal().text, 0.50)) };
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
