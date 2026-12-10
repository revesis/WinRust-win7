// Design mock: renders the folder fan in J.A.R.V.I.S. / FUI Holographic Arc style to a PNG, at real size and with real icons.
// cargo run --release --example fan-mock -p topbar -- <folder> <out.png> [items]
#![allow(unsafe_op_in_unsafe_fn)]

use std::{mem::*, ptr::*};
use windows::Win32::{
    System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx},
    UI::Shell::{IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_BIGGERSIZEOK, SIIGBF_ICONONLY},
};
use windows_sys::Win32::{
    Graphics::{Gdi::*, GdiPlus::*},
    UI::WindowsAndMessaging::*,
};

const W: i32 = 1360;
const H: i32 = 640;
const BAR: i32 = 48;
const PF_ARGB: i32 = 0x0026_200A;
const PF_PARGB: i32 = 0x000E_200B;

const CYAN: u32 = 0x0038_E8FF;
const BLUE: u32 = 0x0000_94FF;
const ORANGE: u32 = 0x00FF_9E3D;
const DARK_GLASS: u32 = 0x0004_1221;
const NODE_GLASS: u32 = 0x0005_1424;
const BTN_GLASS: u32 = 0x0008_243E;
const WHITE: u32 = 0x00FF_FFFF;
const ICE_TEXT: u32 = 0x009C_EBFF;

fn argb(a: u32, rgb: u32) -> u32 {
    (a & 255) << 24 | (rgb & 0x00FF_FFFF)
}

struct Item {
    name: String,
    meta: String,
    img: *mut GpImage,
    _pix: Box<[u32]>,
}

impl Drop for Item {
    fn drop(&mut self) {
        if !self.img.is_null() {
            unsafe { GdipDisposeImage(self.img) };
            self.img = null_mut();
        }
    }
}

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

fn read(folder: &str, n: usize) -> Vec<Item> {
    let mut v: Vec<(bool, String, String)> = Vec::new();
    if let std::result::Result::Ok(rd) = std::fs::read_dir(folder) {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if name.starts_with('.') {
                continue;
            }
            let dir = e.file_type().map(|t| t.is_dir()).unwrap_or(false);
            v.push((dir, name.to_lowercase(), e.path().to_string_lossy().to_string()));
        }
    }
    v.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    v.truncate(n);
    unsafe {
        v.iter()
            .map(|(dir, _, p)| {
                let name = std::path::Path::new(p).file_name().map(|x| x.to_string_lossy().to_string()).unwrap_or_default();
                let meta = if *dir { "FOLDER".to_string() } else { "FILE".to_string() };
                let (img, pix) = load_icon(p, 56);
                Item { name, meta, img, _pix: pix }
            })
            .collect()
    }
}

fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    if a.len() < 2 {
        eprintln!("fan-mock <folder> <out.png> [items]");
        return;
    }
    let folder = a[0].clone();
    let out = a[1].clone();
    let n: usize = a.get(2).and_then(|s| s.parse().ok()).unwrap_or(11);
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let (mut tok, mut inp): (usize, GdiplusStartupInput) = (0, zeroed());
        inp.GdiplusVersion = 1;
        GdiplusStartup(&mut tok, &inp, null_mut());
        SetProcessDPIAware();

        let items = read(&folder, n);
        let bi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER { biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: W, biHeight: -H, biPlanes: 1, biBitCount: 32, biCompression: BI_RGB, ..zeroed() },
            ..zeroed()
        };
        let mut bits: *mut core::ffi::c_void = null_mut();
        let dib = CreateDIBSection(null_mut(), &bi, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
        let mut bmp: *mut GpBitmap = null_mut();
        assert_eq!(GdipCreateBitmapFromScan0(W, H, W * 4, PF_ARGB, bits as *const u8, &mut bmp), 0, "bitmap");
        let mut gr: *mut GpGraphics = null_mut();
        GdipGetImageGraphicsContext(bmp as *mut GpImage, &mut gr);
        GdipSetSmoothingMode(gr, SmoothingModeAntiAlias);
        GdipSetPixelOffsetMode(gr, PixelOffsetModeHalf);
        GdipSetInterpolationMode(gr, InterpolationModeHighQualityBilinear);
        GdipSetTextRenderingHint(gr, TextRenderingHintAntiAliasGridFit);

        // Desktop + bright window + dark taskbar
        GdipGraphicsClear(gr, argb(0xFF, 0x0C1018));
        fill_rect(gr, 50.0, 60.0, 440.0, 490.0, argb(0xF5, 0xF3F6FA));
        fill_rect(gr, 0.0, (H - BAR) as f32, W as f32, BAR as f32, argb(0xF0, 0x050B14));
        draw_line(gr, 0.0, (H - BAR) as f32, W as f32, (H - BAR) as f32, argb(0x55, CYAN), 1.0);

        let ox = (W / 2) as f32;
        let oy = (H - BAR - 8) as f32;
        let r_node = 265.0;
        let r_outer = r_node + 40.0;
        let r_label = r_node + 66.0;
        let hub_r = 132.0;
        let node_r = 24.0;
        let step = if items.len() > 1 { (160.0 / (items.len() - 1) as f32).min(24.0) } else { 0.0 };
        let half = step * (items.len().saturating_sub(1) as f32) / 2.0;

        // Concentric rings
        draw_arc_poly(gr, ox, oy, r_outer + 8.0, -88.0, 88.0, argb(0x45, BLUE), 1.2, Some((6.0, 7.0)));
        draw_arc_poly(gr, ox, oy, r_outer - 4.0, -88.0, 88.0, argb(0x75, CYAN), 1.5, Some((22.0, 8.0)));
        draw_arc_poly(gr, ox, oy, r_node, -86.0, 86.0, argb(0x28, CYAN), 6.0, None);
        draw_arc_poly(gr, ox, oy, r_node, -86.0, 86.0, argb(0xC8, CYAN), 1.6, None);
        draw_arc_poly(gr, ox, oy, r_node - 36.0, -85.0, 85.0, argb(0x55, BLUE), 1.1, None);

        let hot_idx: i32 = (items.len() as i32 / 2).min(5);
        let beam_a = if !items.is_empty() { -half + step * hot_idx as f32 } else { 0.0 };
        let (bx, by) = polar_xy(ox, oy, beam_a, r_node);
        draw_line(gr, ox, oy, bx, by, argb(0x98, CYAN), 1.6);

        let mono = FontPack::new("Consolas", 11.0, true);
        let mono_sm = FontPack::new("Consolas", 9.5, false);
        let title_f = FontPack::new("Segoe UI", 16.0, true);

        for (i, it) in items.iter().enumerate() {
            let is_hot = i as i32 == hot_idx;
            let a = -half + step * i as f32;
            let (nx, ny) = polar_xy(ox, oy, a, r_node);
            let nr = if is_hot { node_r * 1.18 } else { node_r };
            if is_hot {
                draw_arc_poly_circle(gr, nx, ny, nr + 7.0, argb(0xEB, ORANGE), 1.8);
                draw_circle(gr, nx, ny, nr, argb(0xF0, NODE_GLASS), argb(0xFF, CYAN), 2.0);
            } else {
                draw_circle(gr, nx, ny, nr, argb(0xEB, NODE_GLASS), argb(0xB8, CYAN), 1.3);
            }
            if !it.img.is_null() {
                let is = nr * 1.24;
                GdipDrawImageRect(gr, it.img, nx - is * 0.5, ny - is * 0.5, is, is);
            }
            let (ox1, oy1) = polar_xy(ox, oy, a, r_node + nr + 3.0);
            let (lx, ly) = polar_xy(ox, oy, a, r_label);
            let pw = 136.0;
            let ph = 22.0;
            let pl = if a.abs() < 8.0 {
                lx - pw * 0.5
            } else if a < 0.0 {
                lx - 14.0 - pw
            } else {
                lx + 14.0
            };
            let pt = ly - ph * 0.5;
            draw_line(gr, ox1, oy1, lx, ly, argb(0xA8, if is_hot { ORANGE } else { CYAN }), 1.1);
            if let Some(p) = chamfer_path(pl, pt, pw, ph, 5.0) {
                fill(gr, p, argb(0xE8, NODE_GLASS));
                stroke(gr, p, argb(0xB0, if is_hot { ORANGE } else { CYAN }), 1.1);
                GdipDeletePath(p);
            }
            let label = format!("{:02} {}", i + 1, it.name.to_uppercase());
            draw_text(gr, &label, &mono, pl + 4.0, pt, pw - 8.0, ph, argb(0xFF, if is_hot { ORANGE } else { WHITE }), 1);
        }

        // Fixed Top TARGET LOCKED Card
        let (cx0, cy0, cw, ch) = (ox - 150.0, oy - r_outer - 128.0, 300.0, 78.0);
        if let Some(p) = chamfer_path(cx0, cy0, cw, ch, 10.0) {
            fill(gr, p, argb(0xF0, 0x0005_1526));
            stroke(gr, p, argb(0xD8, CYAN), 1.6);
            GdipDeletePath(p);
        }
        fill_rect(gr, cx0 + 8.0, cy0 + 10.0, 3.0, ch - 20.0, argb(0xFF, ORANGE));
        if let Some(it) = items.get(hot_idx as usize) {
            draw_text(gr, &format!("TARGET LOCKED // {:02}", hot_idx + 1), &mono_sm, cx0 + 18.0, cy0 + 7.0, cw - 26.0, 16.0, argb(0xFF, ORANGE), 0);
            draw_text(gr, &it.name, &title_f, cx0 + 18.0, cy0 + 22.0, cw - 26.0, 26.0, argb(0xFF, WHITE), 0);
            draw_text(gr, &format!("{}  ·  L-CLICK DRILL IN", it.meta), &mono_sm, cx0 + 18.0, cy0 + 52.0, cw - 26.0, 18.0, argb(0xEE, ICE_TEXT), 0);
        }

        // Central Hub
        draw_hub_arc(gr, ox, oy, hub_r, argb(0xEB, DARK_GLASS), argb(0xD0, CYAN));
        draw_text(gr, "ACTIVE DIR  ·  PAGE 1/2", &mono_sm, ox - 110.0, oy - 102.0, 220.0, 16.0, argb(0xFF, CYAN), 1);
        draw_text(gr, &folder, &mono, ox - 115.0, oy - 82.0, 230.0, 22.0, argb(0xFF, WHITE), 1);
        for (bx0, txt, col) in [(ox - 93.0, "< BACK", WHITE), (ox + 5.0, "EXPLORER", CYAN)] {
            if let Some(p) = chamfer_path(bx0, oy - 54.0, 88.0, 24.0, 5.0) {
                fill(gr, p, argb(0xEC, BTN_GLASS));
                stroke(gr, p, argb(0xB8, CYAN), 1.2);
                GdipDeletePath(p);
            }
            draw_text(gr, txt, &mono_sm, bx0, oy - 54.0, 88.0, 24.0, argb(0xFF, col), 1);
        }
        draw_text(gr, "[WHEEL] PAGE   [R-CLICK] BACK", &mono_sm, ox - 110.0, oy - 24.0, 220.0, 16.0, argb(0xB8, ICE_TEXT), 1);

        GdipDeleteGraphics(gr);
        for p in std::slice::from_raw_parts_mut(bits as *mut u32, (W * H) as usize) {
            let a = *p >> 24;
            if a != 0 && a != 255 {
                let m = |c: u32| (c & 255) * a / 255;
                *p = a << 24 | m(*p >> 16) << 16 | m(*p >> 8) << 8 | m(*p & 255);
            }
        }
        let png = windows_sys::core::GUID { data1: 0x557c_f406, data2: 0x1a04, data3: 0x11d3, data4: [0x9a, 0x73, 0x00, 0x00, 0xf8, 0x1e, 0xf3, 0x2e] };
        let path: Vec<u16> = out.encode_utf16().chain([0]).collect();
        let rc = GdipSaveImageToFile(bmp as *mut GpImage, path.as_ptr(), &png, null());
        println!("saved {out} rc={rc} items={}", items.len());
        GdipDisposeImage(bmp as *mut GpImage);
        DeleteObject(dib);
    }
}

fn polar_xy(ox: f32, oy: f32, a: f32, r: f32) -> (f32, f32) {
    (ox + r * a.to_radians().sin(), oy - r * a.to_radians().cos())
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

struct FontPack {
    family: *mut GpFontFamily,
    font: *mut GpFont,
}

impl FontPack {
    unsafe fn new(name: &str, px: f32, bold: bool) -> Self {
        let mut family: *mut GpFontFamily = null_mut();
        GdipCreateFontFamilyFromName(wide(name).as_ptr(), null_mut(), &mut family);
        let mut font: *mut GpFont = null_mut();
        if !family.is_null() {
            GdipCreateFont(family, px, if bold { 1 } else { 0 }, UnitPixel, &mut font);
        }
        Self { family, font }
    }
}

impl Drop for FontPack {
    fn drop(&mut self) {
        unsafe {
            if !self.font.is_null() {
                GdipDeleteFont(self.font);
            }
            if !self.family.is_null() {
                GdipDeleteFontFamily(self.family);
            }
        }
    }
}

unsafe fn draw_text(gr: *mut GpGraphics, text: &str, fp: &FontPack, x: f32, y: f32, w: f32, h: f32, color: u32, align: i32) {
    if fp.font.is_null() || text.is_empty() {
        return;
    }
    let mut fmt: *mut GpStringFormat = null_mut();
    GdipCreateStringFormat(0, 0, &mut fmt);
    if fmt.is_null() {
        return;
    }
    GdipSetStringFormatAlign(fmt, align);
    GdipSetStringFormatLineAlign(fmt, 1);
    GdipSetStringFormatFlags(fmt, 0x0000_1000);
    GdipSetStringFormatTrimming(fmt, 3);
    if let Some(b) = brush(color) {
        let wt: Vec<u16> = text.encode_utf16().collect();
        let rect = RectF { X: x, Y: y, Width: w, Height: h };
        GdipDrawString(gr, wt.as_ptr(), wt.len() as i32, fp.font, &rect, fmt, b as *const GpBrush);
        GdipDeleteBrush(b as *mut GpBrush);
    }
    GdipDeleteStringFormat(fmt);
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

unsafe fn stroke(gr: *mut GpGraphics, p: *mut GpPath, c: u32, w: f32) {
    if let Some(pn) = pen(c, w) {
        GdipDrawPath(gr, pn, p);
        GdipDeletePen(pn);
    }
}

unsafe fn fill_rect(gr: *mut GpGraphics, x: f32, y: f32, w: f32, h: f32, c: u32) {
    if let Some(b) = brush(c) {
        GdipFillRectangle(gr, b as *mut GpBrush, x, y, w, h);
        GdipDeleteBrush(b as *mut GpBrush);
    }
}

unsafe fn draw_line(gr: *mut GpGraphics, x1: f32, y1: f32, x2: f32, y2: f32, c: u32, w: f32) {
    if let Some(pn) = pen(c, w) {
        GdipDrawLine(gr, pn, x1, y1, x2, y2);
        GdipDeletePen(pn);
    }
}

unsafe fn draw_circle(gr: *mut GpGraphics, cx: f32, cy: f32, r: f32, fill_c: u32, stroke_c: u32, w: f32) {
    if let Some(b) = brush(fill_c) {
        GdipFillEllipse(gr, b as *mut GpBrush, cx - r, cy - r, r * 2.0, r * 2.0);
        GdipDeleteBrush(b as *mut GpBrush);
    }
    if let Some(pn) = pen(stroke_c, w) {
        GdipDrawEllipse(gr, pn, cx - r, cy - r, r * 2.0, r * 2.0);
        GdipDeletePen(pn);
    }
}

unsafe fn draw_arc_poly(gr: *mut GpGraphics, ox: f32, oy: f32, r: f32, a1: f32, a2: f32, c: u32, w: f32, dash: Option<(f32, f32)>) {
    let Some(pn) = pen(c, w) else { return };
    if let Some((on, off)) = dash {
        let pat = [on / w.max(1.0), off / w.max(1.0)];
        GdipSetPenDashArray(pn, pat.as_ptr(), 2);
    }
    let mut pts: Vec<PointF> = Vec::new();
    for s in 0..=44 {
        let a = a1 + (a2 - a1) * (s as f32 / 44.0);
        let (px, py) = polar_xy(ox, oy, a, r);
        pts.push(PointF { X: px, Y: py });
    }
    GdipDrawLines(gr, pn, pts.as_ptr(), pts.len() as i32);
    GdipDeletePen(pn);
}

unsafe fn draw_arc_poly_circle(gr: *mut GpGraphics, cx: f32, cy: f32, r: f32, c: u32, w: f32) {
    let Some(pn) = pen(c, w) else { return };
    let pat = [10.0 / w.max(1.0), 6.0 / w.max(1.0)];
    GdipSetPenDashArray(pn, pat.as_ptr(), 2);
    GdipDrawEllipse(gr, pn, cx - r, cy - r, r * 2.0, r * 2.0);
    GdipDeletePen(pn);
}

unsafe fn draw_hub_arc(gr: *mut GpGraphics, ox: f32, oy: f32, r: f32, fill_c: u32, stroke_c: u32) {
    let mut p: *mut GpPath = null_mut();
    if GdipCreatePath(FillModeAlternate, &mut p) != 0 {
        return;
    }
    let mut pts: Vec<PointF> = Vec::new();
    for s in 0..=45 {
        let a = -88.0 + 176.0 * (s as f32 / 45.0);
        let (px, py) = polar_xy(ox, oy, a, r);
        pts.push(PointF { X: px, Y: py });
    }
    GdipAddPathPolygon(p, pts.as_ptr(), pts.len() as i32);
    fill(gr, p, fill_c);
    stroke(gr, p, stroke_c, 1.5);
    GdipDeletePath(p);
}

unsafe fn chamfer_path(x: f32, y: f32, w: f32, h: f32, c: f32) -> Option<*mut GpPath> {
    let mut p: *mut GpPath = null_mut();
    if GdipCreatePath(FillModeAlternate, &mut p) != 0 {
        return None;
    }
    let pts = [
        PointF { X: x + c, Y: y },
        PointF { X: x + w - c, Y: y },
        PointF { X: x + w, Y: y + c },
        PointF { X: x + w, Y: y + h - c },
        PointF { X: x + w - c, Y: y + h },
        PointF { X: x + c, Y: y + h },
        PointF { X: x, Y: y + h - c },
        PointF { X: x, Y: y + c },
    ];
    GdipAddPathPolygon(p, pts.as_ptr(), pts.len() as i32);
    Some(p)
}
