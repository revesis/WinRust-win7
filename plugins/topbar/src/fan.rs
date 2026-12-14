// A folder pinned on the bar unfolds in a J.A.R.V.I.S.-style holographic FUI arc above it.
// Click (or rest a drag on) the pin to unfold; click a file to open it, or click a folder node to drill down in-place.
// Mouse wheel continuously rotates the orbital track for folders with >11 items; right-click pulls back one level or closes.
// Holding a drag over a pin or folder node spring-loads it, and dropping on a folder node moves the dragged files in.
#![allow(unsafe_op_in_unsafe_fn)]

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    mem::{size_of, zeroed},
    os::windows::fs::MetadataExt,
    ptr::null_mut,
    sync::Once,
};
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
const WM_MOUSEWHEEL: u32 = 0x020A;
const PF_ARGB: i32 = 0x0026_200A;
const PF_PARGB: i32 = 0x000E_200B;
const VISIBLE_SLOTS: usize = 11;
const CLOSE_MS: u32 = 400;
const ANIM_MS: u32 = 33;
const UNFOLD_MS: f32 = 180.0;
const SPRING_MS: u64 = 400;
const HIDDEN: u32 = 0x2;
const SYSTEM: u32 = 0x4;

// Fixed J.A.R.V.I.S. / FUI Holographic Palette (RGB)
const CYAN: u32 = 0x0038_E8FF;
const BLUE: u32 = 0x0000_94FF;
const ORANGE: u32 = 0x00FF_9E3D;
const DARK_GLASS: u32 = 0x0004_1221;
const NODE_GLASS: u32 = 0x0005_1424;
const BTN_GLASS: u32 = 0x0008_243E;
const WHITE: u32 = 0x00FF_FFFF;
const ICE_TEXT: u32 = 0x009C_EBFF;

const HOT_NONE: i32 = -1;
const HOT_BACK: i32 = -2;
const HOT_EXPLORER: i32 = -3;

#[derive(Clone, Copy)]
enum DepthAnim {
    Expand,
    PullBack,
}

#[derive(Clone)]
struct Entry {
    path: String,
    name: String,
    dir: bool,
    meta: String,
}

struct CachedIcon {
    img: *mut GpImage,
    _pix: Box<[u32]>,
}

impl Drop for CachedIcon {
    fn drop(&mut self) {
        if !self.img.is_null() {
            unsafe { GdipDisposeImage(self.img) };
            self.img = null_mut();
        }
    }
}

#[derive(Clone)]
struct Geo {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    ox: f32,
    oy: f32,
    r_node: f32,
    r_outer: f32,
    r_label: f32,
    hub_r: f32,
    node_r: f32,
    step: f32,
    half: f32,
    top: bool,
    card_rect: RECT,
    back_rect: RECT,
    explorer_rect: RECT,
}

impl Default for Geo {
    fn default() -> Self {
        Self {
            x: 0,
            y: 0,
            w: 0,
            h: 0,
            ox: 0.0,
            oy: 0.0,
            r_node: 0.0,
            r_outer: 0.0,
            r_label: 0.0,
            hub_r: 0.0,
            node_r: 0.0,
            step: 0.0,
            half: 0.0,
            top: false,
            card_rect: RECT { left: 0, top: 0, right: 0, bottom: 0 },
            back_rect: RECT { left: 0, top: 0, right: 0, bottom: 0 },
            explorer_rect: RECT { left: 0, top: 0, right: 0, bottom: 0 },
        }
    }
}

struct FanState {
    hw: HWND,
    anchor_cx: i32,
    anchor_y: i32,
    root_folder: String,
    stack: Vec<String>,
    entries: Vec<Entry>,
    icons: HashMap<usize, CachedIcon>,
    scroll_pos: f32,
    scroll_target: f32,
    edge_bounce: f32,
    last_wheel_tick: u64,
    wheel_burst: u32,
    depth_anim: DepthAnim,
    geo: Geo,
    hot: i32,
    last_mouse: Option<(i32, i32)>,
    open_tick: u64,
    anim_angle: f32,
}

thread_local! {
    static FAN: RefCell<Option<FanState>> = const { RefCell::new(None) };
    static SPRING: RefCell<(String, u64)> = const { RefCell::new((String::new(), 0)) };
    static WHEEL_HOOK: Cell<HHOOK> = const { Cell::new(null_mut()) };
}

static CLASS: Once = Once::new();

pub fn is_open() -> bool {
    FAN.with_borrow(|f| f.is_some())
}

/// The HUD's window (null while it is closed): a press inside it belongs to the bar, not to whatever is behind it.
pub fn window() -> HWND {
    FAN.with_borrow(|f| f.as_ref().map_or(null_mut(), |s| s.hw))
}

/// The root folder the HUD was opened from (empty when closed).
pub fn folder() -> String {
    FAN.with_borrow(|f| f.as_ref().map(|s| s.root_folder.clone()).unwrap_or_default())
}

/// Opens the J.A.R.V.I.S. HUD above the bar button whose centre is `cx`, or closes it if already open on `folder`.
pub fn toggle(cx: i32, folder: &str) {
    let same = FAN.with_borrow(|f| f.as_ref().is_some_and(|s| s.root_folder.eq_ignore_ascii_case(folder)));
    close();
    if !same {
        unsafe { open_root(cx, crate::bar_top(), folder.to_string()) };
    }
}

unsafe extern "system" fn wheel_hook(n: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    if n >= 0 && w == WM_MOUSEWHEEL as usize {
        let info = *(l as *const MSLLHOOKSTRUCT);
        let delta = ((info.mouseData >> 16) as i16) as i32;
        if delta != 0 {
            let target = FAN.with_borrow(|f| {
                let s = f.as_ref()?;
                let g = &s.geo;
                if info.pt.x >= g.x && info.pt.x < g.x + g.w && info.pt.y >= g.y && info.pt.y < g.y + g.h {
                    Some(s.hw)
                } else {
                    None
                }
            });
            if let Some(hw) = target {
                PostMessageW(hw, WM_MOUSEWHEEL, (delta as i16 as u16 as usize) << 16, 0);
                return 1;
            }
        }
    }
    CallNextHookEx(null_mut(), n, w, l)
}

unsafe fn wheel_watch(on: bool) {
    let old = WHEEL_HOOK.replace(null_mut());
    if !old.is_null() {
        UnhookWindowsHookEx(old);
    }
    if on {
        WHEEL_HOOK.set(SetWindowsHookExW(WH_MOUSE_LL, Some(wheel_hook), GetModuleHandleW(std::ptr::null()), 0));
    }
}

pub fn close() {
    unsafe { wheel_watch(false) };
    let hw = FAN.with_borrow_mut(|f| f.take().map(|s| s.hw));
    if let Some(hw) = hw {
        unsafe {
            KillTimer(hw, 1);
            KillTimer(hw, 2);
            DestroyWindow(hw);
        }
    }
    SPRING.with_borrow_mut(|s| *s = (String::new(), 0));
}

/// Spring-loading: holding a drag over a folder pin opens it; holding over a folder node drills in.
pub fn spring() {
    let down = unsafe { GetAsyncKeyState(VK_LBUTTON as i32) } < 0;
    let (mut p, mut bar_rect): (POINT, RECT) = unsafe { (zeroed(), zeroed()) };
    unsafe { GetCursorPos(&mut p) };
    let bar = crate::BAR.load(std::sync::atomic::Ordering::Relaxed) as HWND;
    unsafe { GetWindowRect(bar, &mut bar_rect) };
    if !down {
        SPRING.with_borrow_mut(|s| *s = (String::new(), 0));
        return;
    }

    let mut cand: Option<(String, i32, i32, bool)> = None;
    if p.x >= bar_rect.left && p.x < bar_rect.right && p.y >= bar_rect.top && p.y < bar_rect.bottom {
        let h = unsafe { crate::hit(bar, p.x - bar_rect.left, p.y - bar_rect.top) };
        if h >= 1 {
            if let Some(f) = crate::pin_folder(h) {
                cand = Some((f, unsafe { crate::tip_cx(&crate::bar_layout(bar), h) }, bar_rect.top, true));
            }
        }
    } else {
        cand = FAN.with_borrow(|f| {
            let s = f.as_ref()?;
            let mut wr: RECT = unsafe { zeroed() };
            unsafe { GetWindowRect(s.hw, &mut wr) };
            let k = hit_at_live(s, p.x - wr.left, p.y - wr.top);
            if k >= 0 {
                let e = s.entries.get(k as usize)?;
                if e.dir {
                    return Some((e.path.clone(), s.anchor_cx, s.anchor_y, false));
                }
            }
            None
        });
    }

    let Some((target, cx, base, is_root)) = cand else {
        SPRING.with_borrow_mut(|s| *s = (String::new(), 0));
        return;
    };

    let already_cur = FAN.with_borrow(|f| f.as_ref().and_then(|s| s.stack.last()).is_some_and(|cur| cur.eq_ignore_ascii_case(&target)));
    if already_cur {
        SPRING.with_borrow_mut(|s| *s = (String::new(), 0));
        return;
    }

    let now = unsafe { GetTickCount64() };
    let ready = SPRING.with_borrow_mut(|s| {
        if !s.0.eq_ignore_ascii_case(&target) {
            *s = (target.clone(), now);
            false
        } else if now.saturating_sub(s.1) < SPRING_MS {
            false
        } else {
            *s = (String::new(), 0);
            true
        }
    });
    if !ready {
        return;
    }

    if is_root {
        close();
        unsafe { open_root(cx, base, target) };
    } else {
        unsafe { drill_into(target) };
    }
}

unsafe fn open_root(cx: i32, base: i32, folder: String) {
    let entries = read_entries(&folder);
    if entries.is_empty() {
        crate::open(&crate::wide(&folder));
        return;
    }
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

    let mut icons = HashMap::new();
    ensure_visible_icons(&entries, &mut icons, 0.0);
    let geo = layout(cx, base, entries.len());
    let now = GetTickCount64();

    FAN.with_borrow_mut(|f| {
        *f = Some(FanState {
            hw,
            anchor_cx: cx,
            anchor_y: base,
            root_folder: folder.clone(),
            stack: vec![folder],
            entries,
            icons,
            scroll_pos: 0.0,
            scroll_target: 0.0,
            edge_bounce: 0.0,
            last_wheel_tick: 0,
            wheel_burst: 0,
            depth_anim: DepthAnim::Expand,
            geo,
            hot: HOT_NONE,
            last_mouse: None,
            open_tick: now,
            anim_angle: 0.0,
        });
    });

    DragAcceptFiles(hw, 1);
    wheel_watch(true);
    SetTimer(hw, 1, ANIM_MS, None);
    composite();
    ShowWindow(hw, SW_SHOWNOACTIVATE);
}

unsafe fn drill_into(folder: String) {
    let entries = read_entries(&folder);
    if entries.is_empty() {
        return;
    }
    let mut icons = HashMap::new();
    ensure_visible_icons(&entries, &mut icons, 0.0);
    let now = GetTickCount64();
    FAN.with_borrow_mut(|f| {
        let Some(s) = f.as_mut() else { return };
        if s.stack.last().is_some_and(|cur| cur.eq_ignore_ascii_case(&folder)) || s.stack.len() >= 12 {
            return;
        }
        s.stack.push(folder);
        s.entries = entries;
        s.icons = icons;
        s.scroll_pos = 0.0;
        s.scroll_target = 0.0;
        s.edge_bounce = 0.0;
        s.wheel_burst = 0;
        s.depth_anim = DepthAnim::Expand;
        s.geo = layout(s.anchor_cx, s.anchor_y, s.entries.len());
        s.hot = s.last_mouse.map(|(mx, my)| hit_at_live(s, mx, my)).unwrap_or(HOT_NONE);
        s.open_tick = now;
    });
    composite();
}

unsafe fn go_back() {
    let prev = FAN.with_borrow_mut(|f| {
        let s = f.as_mut()?;
        if s.stack.len() <= 1 {
            return None;
        }
        s.stack.pop();
        s.stack.last().cloned()
    });
    let Some(folder) = prev else {
        close();
        return;
    };
    let entries = read_entries(&folder);
    let mut icons = HashMap::new();
    ensure_visible_icons(&entries, &mut icons, 0.0);
    let now = GetTickCount64();
    FAN.with_borrow_mut(|f| {
        let Some(s) = f.as_mut() else { return };
        s.entries = entries;
        s.icons = icons;
        s.scroll_pos = 0.0;
        s.scroll_target = 0.0;
        s.edge_bounce = 0.0;
        s.wheel_burst = 0;
        s.depth_anim = DepthAnim::PullBack;
        s.geo = layout(s.anchor_cx, s.anchor_y, s.entries.len());
        s.hot = s.last_mouse.map(|(mx, my)| hit_at_live(s, mx, my)).unwrap_or(HOT_NONE);
        s.open_tick = now;
    });
    composite();
}

unsafe fn handle_wheel(delta: i32) {
    let now = GetTickCount64();
    let changed = FAN.with_borrow_mut(|f| {
        let Some(s) = f.as_mut() else { return false };
        let max_scroll = s.entries.len().saturating_sub(VISIBLE_SLOTS) as f32;
        if max_scroll <= 0.0 {
            return false;
        }
        if now.saturating_sub(s.last_wheel_tick) < 150 {
            s.wheel_burst = (s.wheel_burst + 1).min(4);
        } else {
            s.wheel_burst = 0;
        }
        s.last_wheel_tick = now;
        let step = match s.wheel_burst {
            0 => 1.0,
            1 => 2.0,
            _ => 3.0,
        };
        let dir = if delta > 0 { -1.0 } else { 1.0 };
        let next = (s.scroll_target + dir * step).clamp(0.0, max_scroll);
        if (next - s.scroll_target).abs() < 0.001 {
            s.edge_bounce = (dir * 0.24).clamp(-0.28, 0.28);
        } else {
            s.scroll_target = next;
        }
        ensure_visible_icons(&s.entries, &mut s.icons, s.scroll_target);
        true
    });
    if changed {
        composite();
    }
}

fn layout(cx: i32, base: i32, total_entries: usize) -> Geo {
    let vis_n = total_entries.min(VISIBLE_SLOTS);
    let top = crate::at_top();
    let screen_w = unsafe { GetSystemMetrics(SM_CXSCREEN) }.max(800);
    let screen_h = unsafe { GetSystemMetrics(SM_CYSCREEN) }.max(600);
    let room = if top { screen_h - base } else { base };

    let max_r = (room as f32 - crate::sc(155) as f32).max(crate::sc(140) as f32);
    let r_node = (crate::sc(255) as f32).min(max_r);
    let r_outer = r_node + crate::sc(38) as f32;
    let r_label = r_node + crate::sc(62) as f32;
    let hub_r = (r_node * 0.50).max(crate::sc(112) as f32);
    let node_r = crate::sc(23) as f32;

    let step = if vis_n > 1 { (160.0 / (vis_n - 1) as f32).min(24.0) } else { 0.0 };
    let half = step * (vis_n.saturating_sub(1) as f32) / 2.0;

    let card_w = crate::sc(290);
    let card_h = crate::sc(78);
    let pill_max = crate::sc(176);

    let ext = (r_label as i32 + pill_max + crate::sc(26)).max(card_w / 2 + crate::sc(20));
    let w = (ext * 2).min(screen_w - crate::sc(8));
    let h = (r_outer as i32 + crate::sc(132)).min(room - crate::sc(4)).max(crate::sc(260));

    let x = (cx - w / 2).clamp(crate::sc(4), (screen_w - w - crate::sc(4)).max(crate::sc(4)));
    let y = if top { base } else { base - h };
    let ox = (cx - x) as f32;
    let oy = if top { crate::sc(10) as f32 } else { (h - crate::sc(10)) as f32 };

    let card_left = (ox as i32 - card_w / 2).clamp(crate::sc(8), (w - card_w - crate::sc(8)).max(crate::sc(8)));
    let card_top = if top {
        (oy + r_outer + crate::sc(46) as f32) as i32
    } else {
        (oy - r_outer - crate::sc(46) as f32 - card_h as f32) as i32
    }
    .clamp(crate::sc(6), (h - card_h - crate::sc(6)).max(crate::sc(6)));

    let card_rect = RECT { left: card_left, top: card_top, right: card_left + card_w, bottom: card_top + card_h };

    let btn_w = crate::sc(88);
    let btn_h = crate::sc(24);
    let btn_gap = crate::sc(10);
    let btn_y = if top { oy as i32 + crate::sc(60) } else { oy as i32 - crate::sc(56) };
    let back_left = ox as i32 - btn_w - btn_gap / 2;
    let exp_left = ox as i32 + btn_gap / 2;
    let back_rect = RECT { left: back_left, top: btn_y, right: back_left + btn_w, bottom: btn_y + btn_h };
    let explorer_rect = RECT { left: exp_left, top: btn_y, right: exp_left + btn_w, bottom: btn_y + btn_h };

    Geo {
        x,
        y,
        w,
        h,
        ox,
        oy,
        r_node,
        r_outer,
        r_label,
        hub_r,
        node_r,
        step,
        half,
        top,
        card_rect,
        back_rect,
        explorer_rect,
    }
}

fn pill_rect_for(g: &Geo, entry: &Entry, a: f32) -> RECT {
    let pill_max = crate::sc(176);
    let pill_h = crate::sc(22);
    let (lx, ly) = polar_xy(g.ox, g.oy, a, g.r_label, g.top);
    let text_len = (entry.name.chars().count().min(16) + 3) as i32;
    let pw = (text_len * crate::sc(7) + crate::sc(18)).clamp(crate::sc(90), pill_max);
    let (pl, pt) = if a.abs() < 8.0 {
        (lx as i32 - pw / 2, ly as i32 - pill_h / 2)
    } else if a < 0.0 {
        let hx = lx as i32 - crate::sc(14);
        (hx - pw - crate::sc(2), ly as i32 - pill_h / 2)
    } else {
        let hx = lx as i32 + crate::sc(14);
        (hx + crate::sc(2), ly as i32 - pill_h / 2)
    };
    let pl = pl.clamp(crate::sc(4), (g.w - pw - crate::sc(4)).max(crate::sc(4)));
    let pt = pt.clamp(crate::sc(4), (g.h - pill_h - crate::sc(4)).max(crate::sc(4)));
    RECT { left: pl, top: pt, right: pl + pw, bottom: pt + pill_h }
}

struct VisibleSlot {
    idx: usize,
    a: f32,
    fade: f32,
    pill: RECT,
}

fn visible_slots(g: &Geo, entries: &[Entry], eff_scroll: f32) -> Vec<VisibleSlot> {
    let vis_n = entries.len().min(VISIBLE_SLOTS);
    if vis_n == 0 {
        return Vec::new();
    }
    let max_slot = (vis_n - 1) as f32;
    let mut out = Vec::with_capacity(vis_n + 2);
    for (i, entry) in entries.iter().enumerate() {
        let slot = i as f32 - eff_scroll;
        if slot < -0.95 || slot > max_slot + 0.95 {
            continue;
        }
        let fade = if slot < 0.0 {
            (1.0 + slot).clamp(0.0, 1.0)
        } else if slot > max_slot {
            (1.0 - (slot - max_slot)).clamp(0.0, 1.0)
        } else {
            1.0
        };
        if fade <= 0.04 {
            continue;
        }
        let a = -g.half + g.step * slot;
        let pill = pill_rect_for(g, entry, a);
        out.push(VisibleSlot { idx: i, a, fade, pill });
    }
    out
}

unsafe fn ensure_class() {
    CLASS.call_once(|| {
        let class = crate::wide("topbar_fan");
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(fan_proc),
            hInstance: GetModuleHandleW(std::ptr::null()),
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            lpszClassName: class.as_ptr(),
            ..zeroed()
        });
    });
}

fn in_rect(r: &RECT, x: i32, y: i32) -> bool {
    x >= r.left && x < r.right && y >= r.top && y < r.bottom
}

fn hit_at_live(s: &FanState, x: i32, y: i32) -> i32 {
    let g = &s.geo;
    if in_rect(&g.back_rect, x, y) {
        return HOT_BACK;
    }
    if in_rect(&g.explorer_rect, x, y) {
        return HOT_EXPLORER;
    }
    let slots = visible_slots(g, &s.entries, s.scroll_pos + s.edge_bounce);
    for sl in &slots {
        if sl.fade >= 0.35 && in_rect(&sl.pill, x, y) {
            return sl.idx as i32;
        }
    }
    let hit_r = g.node_r + crate::sc(8) as f32;
    for sl in &slots {
        if sl.fade < 0.35 {
            continue;
        }
        let (nx, ny) = polar_xy(g.ox, g.oy, sl.a, g.r_node, g.top);
        let dx = x as f32 - nx;
        let dy = y as f32 - ny;
        if dx * dx + dy * dy <= hit_r * hit_r {
            return sl.idx as i32;
        }
    }
    HOT_NONE
}

unsafe extern "system" fn fan_proc(hw: HWND, msg: u32, wp: usize, lp: isize) -> isize {
    let matches = FAN.with_borrow(|f| f.as_ref().is_some_and(|s| s.hw == hw));
    if !matches {
        return DefWindowProcW(hw, msg, wp, lp);
    }

    match msg {
        WM_MOUSEMOVE => {
            KillTimer(hw, 2);
            let mut tme = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hw, dwHoverTime: 0 };
            TrackMouseEvent(&mut tme);
            let (mx, my) = ((lp & 0xffff) as i16 as i32, (lp >> 16) as i16 as i32);
            let changed = FAN.with_borrow_mut(|f| {
                let Some(s) = f.as_mut() else { return false };
                s.last_mouse = Some((mx, my));
                let h = hit_at_live(s, mx, my);
                if h != s.hot {
                    s.hot = h;
                    true
                } else {
                    false
                }
            });
            if changed {
                composite();
            }
            0
        }
        WM_MOUSELEAVE => {
            FAN.with_borrow_mut(|f| {
                if let Some(s) = f.as_mut() {
                    s.last_mouse = None;
                }
            });
            SetTimer(hw, 2, CLOSE_MS, None);
            0
        }
        WM_MOUSEWHEEL => {
            KillTimer(hw, 2);
            let delta = ((wp >> 16) as i16) as i32;
            if delta != 0 {
                handle_wheel(delta);
            }
            0
        }
        WM_TIMER if wp == 1 => {
            let mut pt: POINT = zeroed();
            GetCursorPos(&mut pt);
            FAN.with_borrow_mut(|f| {
                let Some(s) = f.as_mut() else { return };
                s.anim_angle = (s.anim_angle + 1.4) % 360.0;

                let diff = s.scroll_target - s.scroll_pos;
                if diff.abs() < 0.01 {
                    s.scroll_pos = s.scroll_target;
                } else {
                    s.scroll_pos += diff * 0.28;
                }
                if s.edge_bounce.abs() < 0.005 {
                    s.edge_bounce = 0.0;
                } else {
                    s.edge_bounce *= 0.72;
                }

                ensure_visible_icons(&s.entries, &mut s.icons, s.scroll_pos);
                let g = &s.geo;
                if pt.x >= g.x && pt.x < g.x + g.w && pt.y >= g.y && pt.y < g.y + g.h {
                    let mx = pt.x - g.x;
                    let my = pt.y - g.y;
                    s.last_mouse = Some((mx, my));
                    s.hot = hit_at_live(s, mx, my);
                } else if let Some((mx, my)) = s.last_mouse {
                    s.hot = hit_at_live(s, mx, my);
                }
            });
            composite();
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
            let (mx, my) = ((lp & 0xffff) as i16 as i32, (lp >> 16) as i16 as i32);
            let action = FAN.with_borrow(|f| {
                let s = f.as_ref()?;
                let h = hit_at_live(s, mx, my);
                if h == HOT_BACK {
                    Some((HOT_BACK, String::new(), false))
                } else if h == HOT_EXPLORER {
                    Some((HOT_EXPLORER, s.stack.last().cloned().unwrap_or_default(), false))
                } else if h >= 0 {
                    let e = s.entries.get(h as usize)?;
                    Some((h, e.path.clone(), e.dir))
                } else {
                    None
                }
            });
            if let Some((code, path, dir)) = action {
                match code {
                    HOT_BACK => go_back(),
                    HOT_EXPLORER => {
                        close();
                        crate::open(&crate::wide(&path));
                    }
                    _ if dir => drill_into(path),
                    _ => {
                        close();
                        crate::open(&crate::wide(&path));
                    }
                }
            }
            0
        }
        WM_RBUTTONDOWN => {
            go_back();
            0
        }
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
            let dest = FAN.with_borrow(|f| {
                let s = f.as_ref()?;
                let i = hit_at_live(s, pt.x, pt.y);
                if i >= 0 {
                    s.entries.get(i as usize).filter(|e| e.dir).map(|e| e.path.clone())
                } else {
                    None
                }
            });
            if let Some(dest) = dest {
                move_into(&files, &dest);
                close();
            }
            0
        }
        _ => DefWindowProcW(hw, msg, wp, lp),
    }
}

fn move_into(files: &[String], dest: &str) {
    if files.is_empty() {
        return;
    }
    let mut from: Vec<u16> = Vec::new();
    for f in files {
        from.extend(f.encode_utf16());
        from.push(0);
    }
    from.push(0);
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

fn format_size(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else if bytes < 1024 * 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else {
        format!("{:.1} GB", bytes as f64 / (1024.0 * 1024.0 * 1024.0))
    }
}

unsafe fn read_entries(folder: &str) -> Vec<Entry> {
    let rd = match std::fs::read_dir(folder) {
        std::result::Result::Ok(r) => r,
        _ => return Vec::new(),
    };
    let mut v: Vec<(bool, String, Entry)> = Vec::new();
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        if name.starts_with('.') || name.eq_ignore_ascii_case("desktop.ini") {
            continue;
        }
        let ft = match e.file_type() {
            std::result::Result::Ok(t) => t,
            _ => continue,
        };
        let md = e.metadata().ok();
        let hidden = md.as_ref().map(|m| m.file_attributes() & (HIDDEN | SYSTEM) != 0).unwrap_or(false);
        if hidden {
            continue;
        }
        let dir = ft.is_dir();
        let path = e.path().to_string_lossy().to_string();
        let meta = if dir {
            "FOLDER".to_string()
        } else {
            let ext = std::path::Path::new(&name)
                .extension()
                .and_then(|s| s.to_str())
                .map(|s| s.to_uppercase())
                .unwrap_or_else(|| "FILE".to_string());
            let sz = md.as_ref().map(|m| format_size(m.len())).unwrap_or_else(|| "--".to_string());
            format!("{ext} · {sz}")
        };
        v.push((dir, name.to_lowercase(), Entry { path, name, dir, meta }));
    }
    v.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    v.into_iter().map(|(_, _, e)| e).collect()
}

unsafe fn ensure_visible_icons(entries: &[Entry], icons: &mut HashMap<usize, CachedIcon>, scroll_pos: f32) {
    if entries.is_empty() {
        return;
    }
    let start = (scroll_pos.floor() as isize - 1).max(0) as usize;
    let end = ((scroll_pos.ceil() as usize) + VISIBLE_SLOTS + 1).min(entries.len());
    let keep_lo = start.saturating_sub(6);
    let keep_hi = (end + 6).min(entries.len());
    icons.retain(|&idx, _| idx >= keep_lo && idx < keep_hi);

    let size = crate::sc(48).max(36);
    for idx in start..end {
        if !icons.contains_key(&idx) {
            let (img, pix) = load_icon(&entries[idx].path, size);
            icons.insert(idx, CachedIcon { img, _pix: pix });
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

// ---------- geometry & drawing ----------

fn polar_xy(ox: f32, oy: f32, a: f32, r: f32, top: bool) -> (f32, f32) {
    let rad = a.to_radians();
    (ox + r * rad.sin(), if top { oy + r * rad.cos() } else { oy - r * rad.cos() })
}

fn ease_out_cubic(t: f32) -> f32 {
    let u = 1.0 - t.clamp(0.0, 1.0);
    1.0 - u * u * u
}

fn truncate_left(s: &str, max_chars: usize) -> String {
    let count = s.chars().count();
    if count <= max_chars {
        s.to_string()
    } else {
        let tail: String = s.chars().skip(count - (max_chars - 3)).collect();
        format!("...{tail}")
    }
}

unsafe fn composite() {
    let now = GetTickCount64();
    struct Snap {
        hw: HWND,
        g: Geo,
        hot: i32,
        anim: f32,
        unfold: f32,
        depth_anim: DepthAnim,
        cur_folder: String,
        can_back: bool,
        scroll_pos: f32,
        eff_scroll: f32,
        slots: Vec<VisibleSlot>,
        entries: Vec<Entry>,
        imgs: Vec<(usize, *mut GpImage)>,
    }

    let snap = FAN.with_borrow(|f| {
        let s = f.as_ref()?;
        let elapsed = now.saturating_sub(s.open_tick) as f32;
        let unfold = ease_out_cubic((elapsed / UNFOLD_MS).min(1.0));
        let eff_scroll = s.scroll_pos + s.edge_bounce;
        let slots = visible_slots(&s.geo, &s.entries, eff_scroll);
        let imgs: Vec<(usize, *mut GpImage)> = slots
            .iter()
            .filter_map(|sl| s.icons.get(&sl.idx).map(|ci| (sl.idx, ci.img)))
            .collect();
        Some(Snap {
            hw: s.hw,
            g: s.geo.clone(),
            hot: s.hot,
            anim: s.anim_angle,
            unfold,
            depth_anim: s.depth_anim,
            cur_folder: s.stack.last().cloned().unwrap_or_default(),
            can_back: s.stack.len() > 1,
            scroll_pos: s.scroll_pos,
            eff_scroll,
            slots,
            entries: s.entries.clone(),
            imgs,
        })
    });

    let Some(sn) = snap else { return };
    let g = &sn.g;
    let (w, h) = (g.w, g.h);
    if sn.hw.is_null() || w <= 0 || h <= 0 {
        return;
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
    GdipSetTextRenderingHint(gr, TextRenderingHintAntiAliasGridFit);

    let r_scale = match sn.depth_anim {
        DepthAnim::Expand => 0.48 + 0.52 * sn.unfold,
        DepthAnim::PullBack => 1.16 - 0.16 * sn.unfold,
    };
    let r_node = g.r_node * r_scale;
    let r_outer = g.r_outer * r_scale;
    let alpha_u = (sn.unfold * 255.0) as u32;

    // 1. Concentric Holographic Rings (outer rings couple with orbital scroll)
    let scroll_phase = sn.eff_scroll * 14.0;
    draw_arc_poly(gr, g.ox, g.oy, r_outer + crate::sc(8) as f32, -88.0, 88.0, g.top, argb(0x40 * alpha_u / 255, BLUE), 1.2, Some((6.0, 7.0)), sn.anim * 0.35 + scroll_phase);
    draw_arc_poly(gr, g.ox, g.oy, r_outer - crate::sc(4) as f32, -88.0, 88.0, g.top, argb(0x70 * alpha_u / 255, CYAN), 1.5, Some((22.0, 8.0)), -sn.anim * 0.25 + scroll_phase * 0.7);

    // Multi-pass glowing orbital track
    draw_arc_poly(gr, g.ox, g.oy, r_node, -86.0, 86.0, g.top, argb(0x22 * alpha_u / 255, CYAN), 6.0, None, 0.0);
    draw_arc_poly(gr, g.ox, g.oy, r_node, -86.0, 86.0, g.top, argb(0x48 * alpha_u / 255, CYAN), 3.0, None, 0.0);
    draw_arc_poly(gr, g.ox, g.oy, r_node, -86.0, 86.0, g.top, argb(0xC8 * alpha_u / 255, CYAN), 1.6, None, 0.0);

    // Inner rings
    draw_arc_poly(gr, g.ox, g.oy, r_node - crate::sc(36) as f32, -85.0, 85.0, g.top, argb(0x55 * alpha_u / 255, BLUE), 1.1, None, 0.0);
    draw_arc_poly(gr, g.ox, g.oy, r_node - crate::sc(52) as f32, -84.0, 84.0, g.top, argb(0x48 * alpha_u / 255, CYAN), 3.2, Some((2.0, 9.0)), 0.0);

    // Degree ticks along outer ring
    let mut deg = -90;
    while deg <= 90 {
        let r1 = r_outer - crate::sc(2) as f32;
        let r2 = r1 + if deg % 15 == 0 { crate::sc(9) } else { crate::sc(4) } as f32;
        let (x1, y1) = polar_xy(g.ox, g.oy, deg as f32, r1, g.top);
        let (x2, y2) = polar_xy(g.ox, g.oy, deg as f32, r2, g.top);
        let a = if deg % 15 == 0 { 0xB0 } else { 0x55 } * alpha_u / 255;
        draw_line(gr, x1, y1, x2, y2, argb(a, CYAN), 1.1);
        deg += 5;
    }

    // 2. Conduit Beam from Taskbar Anchor to Hovered Node (or Apex)
    let beam_a = sn.slots.iter().find(|sl| sl.idx as i32 == sn.hot).map(|sl| sl.a).unwrap_or(0.0);
    let (bx, by) = polar_xy(g.ox, g.oy, beam_a, r_node, g.top);
    draw_line(gr, g.ox, g.oy, bx, by, argb(0x28 * alpha_u / 255, CYAN), 5.0);
    draw_line(gr, g.ox, g.oy, bx, by, argb(0x98 * alpha_u / 255, CYAN), 1.6);
    draw_circle(gr, g.ox, g.oy, crate::sc(5) as f32, argb(0x40, CYAN), argb(0xEE, CYAN), 1.4);

    let mono = FontPack::new("Consolas", crate::sc(11) as f32, true);
    let mono_sm = FontPack::new("Consolas", crate::sc(10) as f32, false);
    let title_f = FontPack::new("Segoe UI", crate::sc(16) as f32, true);
    let path_f = FontPack::new("Consolas", crate::sc(12) as f32, true);

    // 3. Orbital Nodes & Dark-Backed Chamfered Label Pills
    for sl in &sn.slots {
        let entry = &sn.entries[sl.idx];
        let is_hot = sl.idx as i32 == sn.hot;
        let fade_u = (sl.fade * alpha_u as f32) as u32;
        let (nx, ny) = polar_xy(g.ox, g.oy, sl.a, r_node, g.top);
        let nr = (if is_hot { g.node_r * 1.18 } else { g.node_r }) * (0.72 + 0.28 * sl.fade);

        let (sx1, sy1) = polar_xy(g.ox, g.oy, sl.a, (r_node - crate::sc(36) as f32).max(g.hub_r), g.top);
        let (sx2, sy2) = polar_xy(g.ox, g.oy, sl.a, (r_node - nr - 3.0).max(g.hub_r), g.top);
        draw_line(gr, sx1, sy1, sx2, sy2, argb(if is_hot { 0xD8 } else { 0x45 } * fade_u / 255, if is_hot { ORANGE } else { CYAN }), if is_hot { 1.5 } else { 1.0 });

        if is_hot && sl.fade >= 0.4 {
            draw_arc_poly(gr, nx, ny, nr + crate::sc(7) as f32, 0.0, 360.0, false, argb(0xEB * fade_u / 255, ORANGE), 1.8, Some((10.0, 6.0)), sn.anim * 1.6);
            draw_circle(gr, nx, ny, nr, argb(0xF0 * fade_u / 255, NODE_GLASS), argb(0xFF * fade_u / 255, CYAN), 2.0);
        } else {
            draw_circle(gr, nx, ny, nr, argb(0xEB * fade_u / 255, NODE_GLASS), argb(0xB8 * fade_u / 255, CYAN), 1.3);
        }

        if sl.fade >= 0.28 {
            if let Some((_, img)) = sn.imgs.iter().find(|(idx, _)| *idx == sl.idx) {
                if !img.is_null() {
                    let is = nr * 1.24;
                    GdipDrawImageRect(gr, *img, nx - is * 0.5, ny - is * 0.5, is, is);
                }
            }
        }

        let pr = &sl.pill;
        let (ox1, oy1) = polar_xy(g.ox, g.oy, sl.a, r_node + nr + 3.0, g.top);
        let (lx, ly) = polar_xy(g.ox, g.oy, sl.a, g.r_label, g.top);
        let edge_x = if sl.a.abs() < 8.0 {
            (pr.left + pr.right) as f32 * 0.5
        } else if sl.a < 0.0 {
            pr.right as f32
        } else {
            pr.left as f32
        };
        let edge_y = (pr.top + pr.bottom) as f32 * 0.5;
        let lc = argb(if is_hot { 0xEE } else { 0xA8 } * fade_u / 255, if is_hot { ORANGE } else { CYAN });
        draw_line(gr, ox1, oy1, lx, ly, lc, 1.1);
        draw_line(gr, lx, ly, edge_x, edge_y, lc, 1.1);

        let pw = (pr.right - pr.left) as f32;
        let ph = (pr.bottom - pr.top) as f32;
        if let Some(p) = chamfer_path(pr.left as f32, pr.top as f32, pw, ph, crate::sc(5) as f32) {
            fill(gr, p, argb(if is_hot { 0xF5 } else { 0xE6 } * fade_u / 255, NODE_GLASS));
            stroke(gr, p, argb(if is_hot { 0xFF } else { 0x90 } * fade_u / 255, if is_hot { ORANGE } else { CYAN }), if is_hot { 1.5 } else { 1.0 });
            GdipDeletePath(p);
        }
        let label = format!("{:02} {}", sl.idx + 1, entry.name.to_uppercase());
        draw_text(
            gr,
            &label,
            &mono,
            pr.left as f32 + 4.0,
            pr.top as f32,
            pw - 8.0,
            ph,
            argb(fade_u, if is_hot { ORANGE } else { WHITE }),
            1,
            true,
        );
    }

    // 4. Fixed Top TARGET LOCKED Telemetry Card
    let cr = &g.card_rect;
    let cw = (cr.right - cr.left) as f32;
    let ch = (cr.bottom - cr.top) as f32;
    if let Some(p) = chamfer_path(cr.left as f32, cr.top as f32, cw, ch, crate::sc(10) as f32) {
        fill(gr, p, argb(0xF0, 0x0005_1526));
        stroke(gr, p, argb(0xD8, CYAN), 1.6);
        GdipDeletePath(p);
    }
    fill_rect(gr, cr.left as f32 + crate::sc(8) as f32, cr.top as f32 + crate::sc(10) as f32, crate::sc(3) as f32, ch - crate::sc(20) as f32, argb(0xFF, ORANGE));

    let tx = cr.left as f32 + crate::sc(18) as f32;
    let tw = cw - crate::sc(26) as f32;
    if sn.hot >= 0 && (sn.hot as usize) < sn.entries.len() {
        let entry = &sn.entries[sn.hot as usize];
        let head = format!("TARGET LOCKED // {:02}", sn.hot + 1);
        let hint = if entry.dir { "L-CLICK DRILL IN  ·  R-CLICK BACK" } else { "L-CLICK OPEN  ·  R-CLICK BACK" };
        draw_text(gr, &head, &mono_sm, tx, cr.top as f32 + crate::sc(7) as f32, tw, crate::sc(16) as f32, argb(0xFF, ORANGE), 0, true);
        draw_text(gr, &entry.name, &title_f, tx, cr.top as f32 + crate::sc(22) as f32, tw, crate::sc(26) as f32, argb(0xFF, WHITE), 0, true);
        draw_text(gr, &format!("{}  ·  {}", entry.meta, hint), &mono_sm, tx, cr.top as f32 + crate::sc(52) as f32, tw, crate::sc(18) as f32, argb(0xEE, ICE_TEXT), 0, true);
    } else {
        let folder_name = std::path::Path::new(&sn.cur_folder).file_name().and_then(|s| s.to_str()).unwrap_or(&sn.cur_folder);
        draw_text(gr, "HOLO-ARC // READY", &mono_sm, tx, cr.top as f32 + crate::sc(7) as f32, tw, crate::sc(16) as f32, argb(0xFF, CYAN), 0, true);
        draw_text(gr, folder_name, &title_f, tx, cr.top as f32 + crate::sc(22) as f32, tw, crate::sc(26) as f32, argb(0xFF, WHITE), 0, true);
        draw_text(gr, &format!("{} ITEMS  ·  HOVER NODE TO LOCK", sn.entries.len()), &mono_sm, tx, cr.top as f32 + crate::sc(52) as f32, tw, crate::sc(18) as f32, argb(0xDD, ICE_TEXT), 0, true);
    }

    // 5. Central Semicircular Holographic Hub + Arc Scrollbar
    draw_hub_arc(gr, g.ox, g.oy, g.hub_r, g.top, argb(0xEB, DARK_GLASS), argb(0xD0, CYAN));
    let total_cnt = sn.entries.len();
    if total_cnt > VISIBLE_SLOTS {
        let sb_r = g.hub_r - crate::sc(8) as f32;
        draw_arc_poly(gr, g.ox, g.oy, sb_r, -66.0, 66.0, g.top, argb(0x38, CYAN), 2.5, None, 0.0);
        let t0 = (sn.scroll_pos / total_cnt as f32).clamp(0.0, 1.0);
        let t1 = ((sn.scroll_pos + VISIBLE_SLOTS as f32) / total_cnt as f32).clamp(0.0, 1.0);
        let a0 = -66.0 + 132.0 * t0;
        let a1 = -66.0 + 132.0 * t1;
        draw_arc_poly(gr, g.ox, g.oy, sb_r, a0, a1, g.top, argb(0xEE, CYAN), 3.4, None, 0.0);
    }

    let hub_w = g.hub_r * 1.75;
    let hub_x = g.ox - hub_w * 0.5;
    let dir_y = if g.top { g.oy + crate::sc(14) as f32 } else { g.oy - crate::sc(102) as f32 };
    let path_y = if g.top { g.oy + crate::sc(32) as f32 } else { g.oy - crate::sc(82) as f32 };
    let hint_y = if g.top { g.oy + crate::sc(92) as f32 } else { g.oy - crate::sc(24) as f32 };

    let badge = if total_cnt > VISIBLE_SLOTS {
        let first = (sn.scroll_pos.round() as usize + 1).min(total_cnt);
        let last = (first + VISIBLE_SLOTS - 1).min(total_cnt);
        format!("ACTIVE DIR  ·  {first:02}-{last:02} / {total_cnt}")
    } else {
        format!("ACTIVE DIR  ·  {total_cnt} ITEMS")
    };
    draw_text(gr, &badge, &mono_sm, hub_x, dir_y, hub_w, crate::sc(16) as f32, argb(0xFF, CYAN), 1, true);
    draw_text(gr, &truncate_left(&sn.cur_folder, 28), &path_f, hub_x, path_y, hub_w, crate::sc(22) as f32, argb(0xFF, WHITE), 1, true);

    let br = &g.back_rect;
    let bw = (br.right - br.left) as f32;
    let bh = (br.bottom - br.top) as f32;
    if let Some(p) = chamfer_path(br.left as f32, br.top as f32, bw, bh, crate::sc(5) as f32) {
        let on = sn.hot == HOT_BACK;
        fill(gr, p, argb(if on { 0xFA } else { 0xEC }, BTN_GLASS));
        stroke(gr, p, argb(if sn.can_back { if on { 0xFF } else { 0xB8 } } else { 0x45 }, if on { ORANGE } else { CYAN }), 1.2);
        GdipDeletePath(p);
    }
    draw_text(gr, "< BACK", &mono_sm, br.left as f32, br.top as f32, bw, bh, argb(if sn.can_back { 0xFF } else { 0x60 }, WHITE), 1, true);

    let er = &g.explorer_rect;
    let ew = (er.right - er.left) as f32;
    let eh = (er.bottom - er.top) as f32;
    if let Some(p) = chamfer_path(er.left as f32, er.top as f32, ew, eh, crate::sc(5) as f32) {
        let on = sn.hot == HOT_EXPLORER;
        fill(gr, p, argb(if on { 0xFA } else { 0xEC }, BTN_GLASS));
        stroke(gr, p, argb(if on { 0xFF } else { 0xB8 }, if on { ORANGE } else { CYAN }), 1.2);
        GdipDeletePath(p);
    }
    draw_text(gr, "EXPLORER", &mono_sm, er.left as f32, er.top as f32, ew, eh, argb(0xFF, CYAN), 1, true);

    draw_text(gr, "[WHEEL] ROTATE   [R-CLICK] BACK", &mono_sm, hub_x, hint_y, hub_w, crate::sc(16) as f32, argb(0xB8, ICE_TEXT), 1, true);

    GdipDeleteGraphics(gr);
    GdipDisposeImage(bmp as *mut GpImage);

    let px = std::slice::from_raw_parts_mut(bits as *mut u32, (w * h) as usize);
    premultiply(px);

    let mdc = CreateCompatibleDC(null_mut());
    let old = SelectObject(mdc, dib as HGDIOBJ);
    let sdc = GetDC(null_mut());
    let dst = POINT { x: g.x, y: g.y };
    let size = SIZE { cx: w, cy: h };
    let src = POINT { x: 0, y: 0 };
    let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: 255, AlphaFormat: AC_SRC_ALPHA as u8 };
    UpdateLayeredWindow(sn.hw, sdc, &dst, &size, mdc, &src, 0, &blend, ULW_ALPHA);
    SelectObject(mdc, old);
    DeleteDC(mdc);
    ReleaseDC(null_mut(), sdc);
    DeleteObject(dib);
}

// ---------- GDI+ primitives ----------

struct FontPack {
    family: *mut GpFontFamily,
    font: *mut GpFont,
}

impl FontPack {
    unsafe fn new(name: &str, px: f32, bold: bool) -> Self {
        let mut family: *mut GpFontFamily = null_mut();
        let w = crate::wide(name);
        GdipCreateFontFamilyFromName(w.as_ptr(), null_mut(), &mut family);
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

unsafe fn draw_text(gr: *mut GpGraphics, text: &str, fp: &FontPack, x: f32, y: f32, w: f32, h: f32, color: u32, align: i32, ellipsis: bool) {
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
    if ellipsis {
        GdipSetStringFormatTrimming(fmt, 3);
    }
    if let Some(b) = brush(color) {
        let wt: Vec<u16> = text.encode_utf16().collect();
        let rect = RectF { X: x, Y: y, Width: w, Height: h };
        GdipDrawString(gr, wt.as_ptr(), wt.len() as i32, fp.font, &rect, fmt, b as *const GpBrush);
        GdipDeleteBrush(b as *mut GpBrush);
    }
    GdipDeleteStringFormat(fmt);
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

fn argb(a: u32, rgb: u32) -> u32 {
    (a & 255) << 24 | (rgb & 0x00FF_FFFF)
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

unsafe fn draw_arc_poly(gr: *mut GpGraphics, ox: f32, oy: f32, r: f32, a1: f32, a2: f32, top: bool, c: u32, w: f32, dash: Option<(f32, f32)>, phase: f32) {
    let Some(pn) = pen(c, w) else { return };
    if let Some((on, off)) = dash {
        let pat = [on / w.max(1.0), off / w.max(1.0)];
        GdipSetPenDashArray(pn, pat.as_ptr(), 2);
        GdipSetPenDashOffset(pn, phase);
    }
    let mut pts: Vec<PointF> = Vec::new();
    let steps = ((a2 - a1).abs() / 4.0).ceil().max(8.0) as i32;
    for s in 0..=steps {
        let a = a1 + (a2 - a1) * (s as f32 / steps as f32);
        let (px, py) = polar_xy(ox, oy, a, r, top);
        pts.push(PointF { X: px, Y: py });
    }
    GdipDrawLines(gr, pn, pts.as_ptr(), pts.len() as i32);
    GdipDeletePen(pn);
}

unsafe fn draw_hub_arc(gr: *mut GpGraphics, ox: f32, oy: f32, r: f32, top: bool, fill_c: u32, stroke_c: u32) {
    let mut p: *mut GpPath = null_mut();
    if GdipCreatePath(FillModeAlternate, &mut p) != 0 {
        return;
    }
    let mut pts: Vec<PointF> = Vec::new();
    for s in 0..=45 {
        let a = -88.0 + 176.0 * (s as f32 / 45.0);
        let (px, py) = polar_xy(ox, oy, a, r, top);
        pts.push(PointF { X: px, Y: py });
    }
    GdipAddPathPolygon(p, pts.as_ptr(), pts.len() as i32);
    fill(gr, p, fill_c);
    stroke(gr, p, stroke_c, 1.5);
    GdipDeletePath(p);
}

unsafe fn chamfer_path(x: f32, y: f32, w: f32, h: f32, c: f32) -> Option<*mut GpPath> {
    let c = c.min(w * 0.4).min(h * 0.4);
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
