// Design mock: a macOS-style Dock for the WinRust bar — centred translucent pill, 0.75 icon/bar ratio,
// magnification (1.55x on the hovered icon, ~1.14x on its neighbours) and the tray folded into the pill's end.
// cargo run --release --example dock-mock -p topbar -- <out.png>
#![allow(unsafe_op_in_unsafe_fn)]

use std::{mem::*, ptr::*};
use windows::Win32::{System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED}, UI::Shell::{IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_BIGGERSIZEOK, SIIGBF_ICONONLY}};
use windows_sys::Win32::{
    Foundation::*,
    Graphics::{Gdi::*, GdiPlus::*},
    UI::WindowsAndMessaging::*,
};

const W: i32 = 1400;
const H: i32 = 300;
const BAR_H: f32 = 64.0;
const ICON: f32 = 48.0; // 0.75 of the bar height
const HOVER: i32 = 5;
const PF_ARGB: i32 = 0x0026_200A;
const PF_PARGB: i32 = 0x000E_200B;

fn argb(a: u32, c: u32) -> u32 {
    (a & 255) << 24 | (c & 255) << 16 | (c & 0xFF00) | (c >> 16 & 255)
}

fn mix(a: u32, b: u32, t: f32) -> u32 {
    let ch = |s: u32| (((a >> s) & 255) as f32 * (1.0 - t) + ((b >> s) & 255) as f32 * t).round() as u32;
    ch(0) | ch(8) << 8 | ch(16) << 16
}

unsafe fn icon(path: &str, size: i32) -> (*mut GpImage, Box<[u32]>) {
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

unsafe fn brush(c: u32) -> *mut GpBrush {
    let mut b: *mut GpSolidFill = null_mut();
    GdipCreateSolidFill(c, &mut b);
    b as *mut GpBrush
}

unsafe fn rrect(x: f32, y: f32, w: f32, h: f32, r: f32) -> *mut GpPath {
    let mut p: *mut GpPath = null_mut();
    GdipCreatePath(FillModeAlternate, &mut p);
    let d = (r * 2.0).min(w).min(h);
    GdipAddPathArc(p, x, y, d, d, 180.0, 90.0);
    GdipAddPathArc(p, x + w - d, y, d, d, 270.0, 90.0);
    GdipAddPathArc(p, x + w - d, y + h - d, d, d, 0.0, 90.0);
    GdipAddPathArc(p, x, y + h - d, d, d, 90.0, 90.0);
    GdipClosePathFigure(p);
    p
}

fn main() {
    let out = std::env::args().nth(1).unwrap_or_else(|| r"D:\rust\WinRust-win7\docs\dock-mock\macos-dock.png".to_string());
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let (mut tok, mut inp): (usize, GdiplusStartupInput) = (0, zeroed());
        inp.GdiplusVersion = 1;
        GdiplusStartup(&mut tok, &inp, null_mut());
        SetProcessDPIAware();

        let apps = [
            (r"C:\Windows\explorer.exe", true),
            (r"C:\Program Files\Mozilla Firefox\firefox.exe", true),
            (r"C:\Program Files\Google\Chrome\Application\chrome.exe", false),
            (r"C:\Git\git-bash.exe", true),
            (r"C:\Windows\System32\notepad.exe", false),
            (r"C:\Program Files\Notepad++\notepad++.exe", true),
            (r"C:\Program Files (x86)\Tencent\WeChat\WeChat.exe", true),
            (r"C:\Windows\System32\taskmgr.exe", false),
            (r"C:\Program Files\Windows NT\Accessories\wordpad.exe", false),
            (r"C:\Windows\System32\control.exe", false),
        ];
        let icons: Vec<(*mut GpImage, Box<[u32]>)> = apps.iter().map(|(p, _)| icon(p, 96)).collect();

        // magnification: eased bell around the hovered slot
        let scale = |i: usize| -> f32 {
            let d = i as f32 - HOVER as f32;
            1.0 + 0.55 * (-d * d / 0.81).exp()
        };
        let slots: Vec<f32> = (0..apps.len()).map(|i| ICON * scale(i) + 10.0).collect();
        let apps_w: f32 = slots.iter().sum::<f32>();
        let tray_w: f32 = 210.0;
        let pad: f32 = 16.0;
        let pill_w = apps_w + tray_w + pad * 2.0 + 14.0;
        let pill_x = (W as f32 - pill_w) * 0.5;
        let pill_y = H as f32 - BAR_H - 20.0; // a gap under the pill, like macOS

        let bi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER { biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: W, biHeight: -H, biPlanes: 1, biBitCount: 32, biCompression: BI_RGB, ..zeroed() },
            ..zeroed()
        };
        let mut bits: *mut core::ffi::c_void = null_mut();
        let dib = CreateDIBSection(null_mut(), &bi, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
        let mut bmp: *mut GpBitmap = null_mut();
        assert_eq!(GdipCreateBitmapFromScan0(W, H, W * 4, PF_ARGB, bits as *const u8, &mut bmp), 0);
        let mut g: *mut GpGraphics = null_mut();
        GdipGetImageGraphicsContext(bmp as *mut GpImage, &mut g);
        GdipSetSmoothingMode(g, SmoothingModeAntiAlias);
        GdipSetPixelOffsetMode(g, PixelOffsetModeHalf);
        GdipSetInterpolationMode(g, InterpolationModeHighQualityBilinear);

        // backdrop: a warm desktop gradient, so the glass reads the way it would on the wallpaper
        for y in 0..H {
            let c = mix(0x241A16, 0x7A5238, y as f32 / H as f32);
            let b = brush(argb(0xFF, c));
            GdipFillRectangle(g, b, 0.0, y as f32, W as f32, 1.0);
            GdipDeleteBrush(b);
        }

        // shadow and glass
        let sh = rrect(pill_x + 1.0, pill_y + 3.0, pill_w, BAR_H, 20.0);
        GdipFillPath(g, brush(argb(0x38, 0x000000)), sh);
        GdipDeletePath(sh);
        let pill = rrect(pill_x, pill_y, pill_w, BAR_H, 20.0);
        GdipFillPath(g, brush(argb(0xD8, 0x1B2027)), pill);
        GdipDeletePath(pill);
        let hi = rrect(pill_x + 1.0, pill_y + 1.0, pill_w - 2.0, BAR_H * 0.48, 20.0);
        GdipFillPath(g, brush(argb(0x16, 0xFFFFFF)), hi);
        GdipDeletePath(hi);
        let edge = pill; // rebuilt below
        let _ = edge;
        let border = rrect(pill_x, pill_y, pill_w, BAR_H, 20.0);
        let mut pen: *mut GpPen = null_mut();
        GdipCreatePen1(argb(0x50, 0xFFFFFF), 1.0, UnitPixel, &mut pen);
        GdipDrawPath(g, pen, border);
        GdipDeletePen(pen);
        GdipDeletePath(border);

        // app icons: their centres are pushed apart by the magnification, the pill grows with them
        let mut x = pill_x + pad;
        let mid = pill_y + BAR_H * 0.5;
        for (i, (img, _)) in icons.iter().enumerate() {
            let s = ICON * scale(i);
            let cx = x + slots[i] * 0.5;
            if i == HOVER as usize {
                let glow = brush(argb(0x20, 0x38E8FF));
                GdipFillEllipse(g, glow, cx - s * 0.78, mid - s * 0.78, s * 1.56, s * 1.56);
                GdipDeleteBrush(glow);
            }
            if !img.is_null() {
                GdipDrawImageRect(g, *img, cx - s * 0.5, mid - s * 0.5, s, s);
            }
            if apps[i].1 {
                let dot = brush(argb(0xD0, 0xF2F2F2));
                GdipFillEllipse(g, dot, cx - 2.0, pill_y + BAR_H - 8.0, 4.0, 4.0);
                GdipDeleteBrush(dot);
            }
            x += slots[i];
        }

        // the tray folded into the dock's end: separator, then the same icons as the bar
        let sep_x = pill_x + pill_w - pad - tray_w - 6.0;
        let mut pen: *mut GpPen = null_mut();
        GdipCreatePen1(argb(0x44, 0xFFFFFF), 1.0, UnitPixel, &mut pen);
        GdipDrawLine(g, pen, sep_x, pill_y + 12.0, sep_x, pill_y + BAR_H - 12.0);
        GdipDeletePen(pen);

        let dc = CreateCompatibleDC(null_mut());
        SelectObject(dc, dib as HGDIOBJ);
        SetBkMode(dc, TRANSPARENT as i32);
        let face: Vec<u16> = "Segoe UI".encode_utf16().chain([0]).collect();
        let f = CreateFontW(-16, 0, 0, 0, 400, 0, 0, 0, 1, 0, 0, 5, 0, face.as_ptr());
        SelectObject(dc, f);
        SetTextColor(dc, 0x00_F2F2F2u32);
        let lang: Vec<u16> = "EN".encode_utf16().collect();
        TextOutW(dc, sep_x as i32 + 12, mid as i32 - 8, lang.as_ptr(), lang.len() as i32);
        // wifi and speaker drawn as lines, like the bar's own tray icons
        let mut tp: *mut GpPen = null_mut();
        GdipCreatePen1(argb(0xE0, 0xF2F2F2), 1.4, UnitPixel, &mut tp);
        let (wx, wy) = (sep_x + 64.0, mid);
        for r in [5.0, 9.0, 13.0] {
            GdipDrawArc(g, tp, wx - r, wy - r, r * 2.0, r * 2.0, 215.0, 110.0);
        }
        let (sx, sy) = (sep_x + 96.0, mid);
        GdipDrawLine(g, tp, sx - 7.0, sy - 3.0, sx - 3.0, sy - 3.0);
        GdipDrawLine(g, tp, sx - 3.0, sy - 3.0, sx + 2.0, sy - 8.0);
        GdipDrawLine(g, tp, sx + 2.0, sy - 8.0, sx + 2.0, sy + 8.0);
        GdipDrawLine(g, tp, sx + 2.0, sy + 8.0, sx - 3.0, sy + 3.0);
        GdipDrawLine(g, tp, sx - 3.0, sy + 3.0, sx - 7.0, sy + 3.0);
        GdipDrawLine(g, tp, sx - 7.0, sy + 3.0, sx - 7.0, sy - 3.0);
        GdipDrawArc(g, tp, sx + 5.0, sy - 6.0, 10.0, 12.0, 290.0, 140.0);
        GdipDeletePen(tp);
        let clock: Vec<u16> = "10:15 AM".encode_utf16().collect();
        let date: Vec<u16> = "12/11/2026".encode_utf16().collect();
        TextOutW(dc, sep_x as i32 + 116, mid as i32 - 18, clock.as_ptr(), clock.len() as i32);
        TextOutW(dc, sep_x as i32 + 116, mid as i32 + 2, date.as_ptr(), date.len() as i32);
        SelectObject(dc, f);
        DeleteObject(f as HGDIOBJ);
        DeleteDC(dc);

        // caption
        let dc2 = CreateCompatibleDC(null_mut());
        SelectObject(dc2, dib as HGDIOBJ);
        SetBkMode(dc2, TRANSPARENT as i32);
        let mono: Vec<u16> = "Consolas".encode_utf16().chain([0]).collect();
        let fc = CreateFontW(-13, 0, 0, 0, 400, 0, 0, 0, 1, 0, 0, 5, 0, mono.as_ptr());
        SelectObject(dc2, fc);
        SetTextColor(dc2, 0x00_C8D8E8u32);
        let cap: Vec<u16> = "WINRUST // DOCK STUDY  64px bar / 48px icons (0.75) / hover 1.55x + neighbours 1.16x / tray in dock".encode_utf16().collect();
        TextOutW(dc2, 20, 18, cap.as_ptr(), cap.len() as i32);
        DeleteObject(fc as HGDIOBJ);
        DeleteDC(dc2);

        GdipDeleteGraphics(g);
        for p in std::slice::from_raw_parts_mut(bits as *mut u32, (W * H) as usize) {
            *p |= 0xFF00_0000;
        }
        let png = windows_sys::core::GUID { data1: 0x557c_f406, data2: 0x1a04, data3: 0x11d3, data4: [0x9a, 0x73, 0x00, 0x00, 0xf8, 0x1e, 0xf3, 0x2e] };
        let path: Vec<u16> = out.encode_utf16().chain([0]).collect();
        println!("saved {out} rc={}", GdipSaveImageToFile(bmp as *mut GpImage, path.as_ptr(), &png, null()));
        GdipDisposeImage(bmp as *mut GpImage);
        for (img, _) in icons {
            if !img.is_null() { GdipDisposeImage(img); }
        }
        DeleteObject(dib);
    }
}
