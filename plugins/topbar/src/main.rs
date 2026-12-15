// topbar: replaces the Windows taskbar with a panel on the chosen screen edge,
// drawn in the Windows 11 taskbar palette: Start, pinned apps and open windows in the center; tray apps, language, wifi,
// volume, battery and date/time on the right. `--restore` brings the normal taskbar back (used by uninstall).
#![windows_subsystem = "windows"]
#![allow(unsafe_op_in_unsafe_fn)]
use std::{
    cell::{Cell, RefCell},
    mem::{size_of, zeroed},
    os::windows::process::CommandExt,
    path::PathBuf,
    process::Command,
    ptr::{null, null_mut},
    thread,
    sync::Mutex,
    collections::HashMap,
    sync::atomic::{AtomicBool, AtomicIsize, Ordering::Relaxed},
};
#[macro_use]
extern crate winrust_common;
use winrust_common as i18n;
use winrust_common::style::{card, on_accent, pal, rgb, style, ui_face};
mod clip;
mod widgets; // the mods' widgets on the bar
mod hist;
mod fly;
mod quick;
mod tray;
mod unread; // an app's unread state, read from its own window (WeChat paints its count itself)
mod status;
mod run;
mod shot;
mod lang;
mod settings;
mod second; // a bar on every other monitor
mod notif; // notifications under the calendar
mod thumbs;
mod wmi;
mod fan; // a pinned folder unfolds in an arc above the bar
use {tray::*, status::*, run::*, shot::*, lang::*, settings::*};
use windows::{
    Win32::{
        Media::Audio::{Endpoints::IAudioEndpointVolume, IMMDeviceEnumerator, MMDeviceEnumerator, eConsole, eRender},
        System::Com::{CLSCTX_ALL, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize, IPersistFile, STGM},
        UI::Shell::{IShellLinkW, ShellLink},
    },
    core::{Interface, PCWSTR},
};
use windows_sys::Win32::{
    Foundation::*,
    Globalization::{GetDateFormatW, GetLocaleInfoW, GetTimeFormatW},
    Graphics::{
        Dwm::{DwmGetWindowAttribute, DwmSetWindowAttribute},
        Gdi::*,
        GdiPlus::{
            FillModeAlternate, GdipAddPathArc, GdipClosePathFigure, GdipCreateFromHDC, GdipCreatePath, GdipCreateSolidFill, GdipDeleteBrush, GdipDeleteGraphics, GdipDeletePath, GdipFillPath, GdipSetPixelOffsetMode,
            GdipSetSmoothingMode, GdiplusStartup, GdiplusStartupInput, GpBrush, GpGraphics, GpPath, GpSolidFill, PixelOffsetModeHalf, SmoothingModeAntiAlias,
            GdipCreatePen1, GdipDeletePen, GdipDrawArc, GdipDrawLine, GdipFillEllipse, GdipSetPenEndCap, GdipSetPenStartCap, GpPen, LineCapRound, UnitPixel,
            GdipCreateFont, GdipCreateFontFamilyFromName, GdipCreateStringFormat, GdipDrawString, GdipDeleteFont, GdipDeleteFontFamily, GdipDeleteStringFormat,
            GdipSetPageUnit, GdipSetStringFormatAlign, GdipSetStringFormatLineAlign, GdipSetTextRenderingHint, GpFont, GpFontFamily, GpStringFormat, RectF,
            StringAlignmentCenter, TextRenderingHintAntiAlias,
        },
    },
    NetworkManagement::WiFi::*,
    System::{
        LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW},
        Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS},
        SystemInformation::{GetLocalTime, GetTickCount64},
        Threading::{OpenProcess, QueryFullProcessImageNameW, TerminateProcess},
    },
    UI::{Input::KeyboardAndMouse::*, Shell::*, WindowsAndMessaging::*},
};

/// A corner radius in logical px, 0 in the square styles.
fn rr(v: i32) -> i32 {
    if style().square() { 0 } else { sc(v) }
}
/// The bar sits at the top of the screen (by position setting).
fn at_top() -> bool {
    !vert() && i18n::style::side() == i18n::style::Side::Top
}
/// The bar stands on the left or right edge of the screen (its "width" is bar_h(), it spans the screen height).
fn vert() -> bool {
    matches!(i18n::style::side(), i18n::style::Side::Left | i18n::style::Side::Right)
}
/// The floating dock (a pill in the middle of the bottom edge), or a pill floating in the middle of the screen.
pub(crate) fn dock() -> bool {
    matches!(i18n::style::side(), i18n::style::Side::Bottom | i18n::style::Side::Middle)
}
/// The pill floats in the middle of the screen instead of standing on an edge.
pub(crate) fn middle() -> bool {
    i18n::style::side() == i18n::style::Side::Middle
}
/// The middle pill is not resident: it is summoned with a double Ctrl and put away again (a middle bar that always sat
/// there would cover whatever is being read or watched).
static SUMMONED: AtomicBool = AtomicBool::new(false);
fn summoned() -> bool {
    SUMMONED.load(Relaxed)
}
/// Screen x of a side bar's current left edge, slid away by the show/hide animation.
unsafe fn bar_x() -> i32 {
    if i18n::style::side() == i18n::style::Side::Left { -bar_off() } else { GetSystemMetrics(SM_CXSCREEN) - bar_h() + bar_off() }
}
/// Top-left of the bar window now.
unsafe fn bar_pos() -> (i32, i32) {
    if vert() { (bar_x(), 0) } else { (bar_x_w().0, bar_y()) }
}
/// Screen x of a popup of width `w` next to a side bar.
unsafe fn side_x(w: i32) -> i32 {
    if i18n::style::side() == i18n::style::Side::Left { bar_h() + sc(8) } else { GetSystemMetrics(SM_CXSCREEN) - bar_h() - sc(8) - w }
}
/// Length of the bar's long axis: the screen height for a side bar, the width otherwise.
unsafe fn axis_len() -> i32 {
    GetSystemMetrics(if vert() { SM_CYSCREEN } else { SM_CXSCREEN })
}
/// Gap under the floating dock.
fn dock_gap() -> i32 {
    if dock() { sc(8) } else { 0 }
}
/// Screen x and width of the bar: the whole screen, or the dock in the middle.
unsafe fn bar_x_w() -> (i32, i32) {
    let cx = GetSystemMetrics(SM_CXSCREEN);
    if dock() {
        // the whole screen: the pointer's lens swells the pill outward, and a fixed-width window would clip the glass
        // (and the Start orb) at its edges. Clicks outside the capsule still pass through (WM_NCHITTEST).
        let w = cx;
        ((cx - w) / 2, w)
    } else {
        (0, cx)
    }
}
/// Screen y of the bar's current top edge, slid away by the show/hide animation.
unsafe fn bar_y() -> i32 {
    if at_top() {
        -bar_off()
    } else {
        bar_top() - (win_h() - bar_h()) + bar_off() // the dock's pill stays at bar_top(), its window reaches higher
    }
}
/// Screen y of a popup of height `h` next to the bar: above it, or below it when the bar is at the top.
unsafe fn pop_y(h: i32) -> i32 {
    if vert() { GetSystemMetrics(SM_CYSCREEN) - sc(8) - h } else if at_top() { bar_h() + sc(8) } else { bar_top() - sc(8) - h }
}
const GOOD: u32 = winrust_common::style::GOOD;
const BAD: u32 = winrust_common::style::BAD;
const WARN: u32 = winrust_common::style::WARN;
const CALLBACK: u32 = WM_APP + 1;
const WM_MOUSELEAVE: u32 = 0x02A3; // not exported under the enabled features
const NO_WINDOW: u32 = 0x0800_0000;
const BAR_H: i32 = 40;
// hit-test results. Buttons (Start, pins, windows) are >= 0 in left-to-right order; tray apps are TAPP + index.
const NONE: i32 = -1;
const CLOCK: i32 = -4;
const LANG: i32 = -6;
const WIFI_I: i32 = -7;
const VOL_I: i32 = -8;
const BAT_I: i32 = -9;
const TAPP: i32 = -1000;
const AURA: i32 = TAPP + 300;
const LENS_KEY: i32 = TAPP + 400; // the lens's fade-in/out state, off every other hover key's range // hover keys of the tray icons' unread light: the slot's own glow uses TAPP + i
const SHOWDESK: i32 = -13; // the thin strip right of the clock: show desktop (#87)
const KEYB: i32 = -17; // touch keyboard button, in the pill next to the clock (#195)
// The right group: the language label, then one pill with the wifi, the volume and (on a laptop) the battery with its
// percentage. layout() adds these up and paint() draws them at the same offsets, so the group is as wide as it draws.
const SYS_LANG: i32 = 42; // the language label's slot
const SYS_WIFI: i32 = 32; // the wifi icon's slot
const SYS_VOL: i32 = 22; // the volume glyph
const SYS_BAT_W: i32 = 22; // the battery itself
const SYS_BAT_PCT: i32 = 40; // the percentage next to it
const SYS_BAT: i32 = SYS_BAT_W + 8 + SYS_BAT_PCT; // 70: the battery and the percentage
const SYS_END: i32 = 2; // air after the last icon, inside the pill
const CLOCK_PAD: i32 = 10; // air on each side of the clock block
const CLOCK_MIN: i32 = 72; // a short date ("1/1/2026") must not make the block hug its edges
const SYS_GRP: i32 = -11; // hover key of the one pill around wifi + volume + battery (they open the same panel)
const WIN_START: u32 = WM_APP + 10; // posted by the keyboard hook: Win key pressed alone
const ALT_TAB: u32 = WM_APP + 11; // posted by the keyboard hook: Alt+Tab (wp 1 = Shift held: backwards)
const ALT_UP: u32 = WM_APP + 12; // posted by the keyboard hook: Alt released while switching (wp 1 = Esc: cancel)
static SWITCHING: AtomicBool = AtomicBool::new(false); // Alt+Tab switcher open (the hook thread reads it)
static SW_SHOWN: AtomicBool = AtomicBool::new(false); // ...and its window really on screen (only then does the hook own the keys)
static FULLSCREEN: AtomicBool = AtomicBool::new(false);
static DESK_HIDE: AtomicBool = AtomicBool::new(false); // the desktop in front and the pointer away from the bar for 2 s
static WIN_ALONE: AtomicBool = AtomicBool::new(false);
static BAR: AtomicIsize = AtomicIsize::new(0); // the bar window, for the hook thread
const WIN_NUM: u32 = WM_APP + 15; // posted by the keyboard hook: Win+1..9 (wp 0..8) = the n-th button of the bar
const WIN_X: u32 = WM_APP + 17; // posted by the keyboard hook: Win+X = our power-user menu (start_menu)
const TOAST: u32 = WM_APP + 20; // posted by notif::poll: new notifications wait in notif::FRESH
const NEXT_LANG: u32 = WM_APP + 16; // posted by the keyboard hook: Win+Space with no explorer (wp 1 = Shift held: previous layout)
const TILE_WINDOWS: u32 = WM_APP + 19; // posted by the keyboard hook: Ctrl+Alt+Shift+T
const OPEN_TERMINAL: u32 = WM_APP + 21; // posted by the keyboard hook: Ctrl+Alt+T = start a terminal window
const SUMMON: u32 = WM_APP + 22; // posted by the keyboard hook: double Ctrl = show or put away the middle bar
const DISMISS: u32 = WM_APP + 23; // Esc, a click elsewhere or a fullscreen window puts the summoned middle bar away
const VOLKEY: u32 = WM_APP + 14; // posted by the keyboard hook: a volume key (wp 0 up, 1 down, 2 mute)
const WIN_V: u32 = WM_APP + 18; // posted by the keyboard hook: Win+V with no explorer (our clipboard history, #171)
const SNIP: u32 = WM_APP + 13; // posted by the keyboard hook: PrtSc / Win+Shift+S with no explorer to handle them
static EXPLORER_UP: AtomicBool = AtomicBool::new(true); // explorer's taskbar exists (it handles PrtSc itself then); refreshed by the bar

struct Pin {
    lnk: Vec<u16>,
    target: String, // lower-case exe path, "" if unknown
    args: String,   // what the shortcut passes to it (browser profile), "" if none
    aumid: String,  // lower-case AppUserModelID the shortcut carries (a browser profile's own, #132), "" if none
    icon: HICON,
}
struct Btn {
    pin: Option<usize>,
    wins: Vec<HWND>,
    icon: HICON, // the window's icon for unpinned buttons, looked up on refresh, not every animation frame
    mon: isize, // the other monitor whose bar alone shows it; 0 = primary
}

/// One notification-area icon, as an app registered it through Shell_NotifyIcon (we own the "Shell_TrayWnd" they talk to).
struct TIcon {
    hwnd: HWND, // the app's callback window
    uid: u32,
    guid: [u8; 16], // zero unless the app identifies the icon by GUID
    icon: HICON,    // our own copy
    cb: u32,        // uCallbackMessage
    ver: u32,       // NIM_SETVERSION value; >= 4 means the NOTIFYICON_VERSION_4 message format
    hidden: bool,
    tip: String,
    key: String, // owner exe file name, lower-case: what the "keep on the bar" choice is stored under
    alert: bool, // something unread (probed, see unread.rs): the icon gets the soft light instead of a badge
}
const WM_COPYDATA: u32 = 0x4A;
#[repr(C)]
struct Cds {
    dw: usize,
    cb: u32,
    p: *const u8,
}
static USAGE: Mutex<Option<HashMap<String, u32>>> = Mutex::new(None); // launches per shortcut name, lower-case

fn appdata_file(name: &str) -> PathBuf {
    PathBuf::from(std::env::var_os("APPDATA").unwrap_or_default()).join(name)
}

/// The bar's small settings: a number in a file of its own, 0 = the default. Read once, the paint code asks for them all the time.
#[derive(Clone, Copy)]
pub(crate) enum Opt { Keyboard, BigAltTab, HideDelay, FontPct, NoToasts, CpuWidget, MemWidget, NoStore, NoAltHover, ClickPreview, OwnMonitor, PrtScRegion }
pub(crate) const OPTS: [(Opt, &str); 12] = [
    (Opt::Keyboard, "topbar-keyboard.txt"),
    (Opt::BigAltTab, "topbar-big-alttab.txt"),
    (Opt::HideDelay, "topbar-hide-delay.txt"),
    (Opt::FontPct, "topbar-font-percent.txt"),
    (Opt::NoToasts, "topbar-no-toasts.txt"),
    (Opt::CpuWidget, "topbar-widget-cpu.txt"),
    (Opt::MemWidget, "topbar-widget-memory.txt"),
    (Opt::NoStore, "topbar-no-store.txt"),
    (Opt::NoAltHover, "topbar-no-alttab-hover.txt"),
    (Opt::ClickPreview, "topbar-click-preview.txt"),
    (Opt::OwnMonitor, "topbar-own-monitor.txt"),
    (Opt::PrtScRegion, "topbar-prtsc-region.txt"),
];
static OPT_VALS: std::sync::OnceLock<[std::sync::atomic::AtomicU32; 12]> = std::sync::OnceLock::new();

fn opt_vals() -> &'static [std::sync::atomic::AtomicU32; 12] {
    OPT_VALS.get_or_init(|| OPTS.map(|(_, f)| std::fs::read_to_string(appdata_file(f)).ok().and_then(|s| s.trim().parse().ok()).unwrap_or(0).into()))
}

pub(crate) fn opt(o: Opt) -> u32 {
    opt_vals()[o as usize].load(Relaxed)
}

pub(crate) fn set_opt(o: Opt, v: u32) {
    opt_vals()[o as usize].store(v, Relaxed);
    let f = appdata_file(OPTS[o as usize].1);
    let _ = if v == 0 { std::fs::remove_file(f) } else { std::fs::write(f, v.to_string()) };
}

fn uses(name: &str) -> u32 {
    USAGE
        .lock()
        .unwrap()
        .get_or_insert_with(|| std::fs::read_to_string(appdata_file("topbar-usage.txt")).unwrap_or_default().lines().filter_map(|l| l.rsplit_once('\t')).filter_map(|(k, n)| Some((k.to_string(), n.parse().ok()?))).collect())
        .get(name)
        .copied()
        .unwrap_or(0)
}
/// Counts one launch of the shortcut at `path` (by file name, so the same app pinned and in Start counts together).
fn bump(path: &str) {
    bump_name(&std::path::Path::new(path).file_stem().unwrap_or_default().to_string_lossy());
}
/// Counts one launch of the app called `name` (Start search ranks by it).
fn bump_name(name: &str) {
    let name = name.to_lowercase();
    uses(&name); // loads the file first
    let mut g = USAGE.lock().unwrap();
    let m = g.as_mut().unwrap();
    *m.entry(name).or_insert(0) += 1;
    let _ = std::fs::write(appdata_file("topbar-usage.txt"), m.iter().map(|(k, n)| format!("{k}\t{n}\n")).collect::<String>());
}
fn lnk_uses(lnk: &std::path::Path) -> u32 {
    uses(&lnk.file_stem().unwrap_or_default().to_string_lossy().to_lowercase())
}

thread_local! {
    static HOST: Cell<HWND> = const { Cell::new(null_mut()) };
    static SKIP: RefCell<Vec<HWND>> = const { RefCell::new(Vec::new()) }; // windows their app took off the taskbar (ITaskbarList::DeleteTab)
    static TIPWND: Cell<HWND> = const { Cell::new(null_mut()) };
    static SWWND: Cell<HWND> = const { Cell::new(null_mut()) }; // the Alt+Tab switcher
    static SW: RefCell<(Vec<HWND>, usize)> = const { RefCell::new((Vec::new(), 0)) }; // its windows (z-order) and selection
    static TIP: RefCell<String> = const { RefCell::new(String::new()) };
    static PINS: RefCell<Vec<Pin>> = const { RefCell::new(Vec::new()) };
    static BTNS: RefCell<Vec<Btn>> = const { RefCell::new(Vec::new()) }; // [0] is always Start (pin None, no wins)
    static BUTTON_ORDER: RefCell<Vec<DragButton>> = const { RefCell::new(Vec::new()) };
    static TAPPS: RefCell<Vec<TIcon>> = const { RefCell::new(Vec::new()) };
    static SHOWN: RefCell<Option<Vec<String>>> = const { RefCell::new(None) }; // tray icons kept on the bar (by exe); None = none: every tray icon lives in the chevron flyout
    static TRAYFLY: Cell<HWND> = const { Cell::new(null_mut()) };
    static TF_ANIM: Cell<(u64, i32, i32)> = const { Cell::new((0, 0, 0)) }; // tray flyout: when it opened, its final x, y
    static FHOT: Cell<i32> = const { Cell::new(-1) };
    static HOT: Cell<i32> = const { Cell::new(NONE) };
    static ORDER: RefCell<Vec<HWND>> = const { RefCell::new(Vec::new()) }; // unpinned windows in the order their buttons were added
    static HV: RefCell<HashMap<i32, (f32, u64)>> = RefCell::new(HashMap::new()); // hover fade per element: (0..1, last update ms)
    static ICON_RECTS: RefCell<Vec<(RECT, i32)>> = const { RefCell::new(Vec::new()) }; // where the Dock drew each icon, and its button
    static BUSY: Cell<bool> = const { Cell::new(false) }; // a fade is still running: the painter asks for another frame
    static BAR_P: Cell<f32> = const { Cell::new(0.0) }; // bar slide: 0 = off screen, 1 = in place
    static BAR_T: Cell<u64> = const { Cell::new(0) };
    static DESK_T: Cell<u64> = const { Cell::new(0) }; // last moment the bar had a reason to stay on the desktop
    static SCALE: Cell<f32> = const { Cell::new(1.0) };
    static FS_WND: Cell<isize> = const { Cell::new(0) }; // the window last seen fullscreen (fullscreen_now)
    static FS_OFF: Cell<u64> = const { Cell::new(0) }; // when a fullscreen window was last missing, ms (0 = it is there)
    static OLD_STATE: Cell<usize> = const { Cell::new(ABS_ALWAYSONTOP as usize) };
    static BAT: Cell<(i32, bool)> = const { Cell::new((-1, false)) }; // (percent or -1 = no battery, on AC)
    static VOL: Cell<(i32, bool)> = const { Cell::new((-1, false)) }; // (percent or -1 = unknown, muted)
    static WIFI: Cell<i32> = const { Cell::new(-1) }; // signal quality 0..100, -1 = not on wifi
    static INET: Cell<bool> = const { Cell::new(true) }; // Windows sees a way to the internet (any adapter)
    static TICK: Cell<u32> = const { Cell::new(0) };
    static EP: RefCell<Option<IAudioEndpointVolume>> = const { RefCell::new(None) };
    static TB_MSG: Cell<u32> = const { Cell::new(0) }; // "TaskbarCreated"
    static SH_MSG: Cell<u32> = const { Cell::new(0) }; // "SHELLHOOK": window events for the shell (we are the shell hook window without explorer)
    static EXP_TRAY: Cell<HWND> = const { Cell::new(null_mut()) }; // explorer's taskbar we registered with
    static FLASH: RefCell<Vec<HWND>> = const { RefCell::new(Vec::new()) }; // windows asking for attention (FlashWindowEx) until activated (#129)
    static AURAS: RefCell<Vec<(i32, i32, f32, f32)>> = const { RefCell::new(Vec::new()) };
    static LENS_C: Cell<i32> = const { Cell::new(0) }; // the dock's lens: where it was last seen (its fade-out centre) // unread light of the tray icons: centre x / y, radius, strength (bar coords)
    static APP_FG: Cell<HWND> = const { Cell::new(null_mut()) }; // last foreground window that is not ours: the language button acts on it
    static LANG_TRY: Cell<(u32, usize, usize)> = const { Cell::new((0, 0, 0)) }; // (thread, layout before, layout asked for) of the last switch, checked by timer 7
    static BAR_WORK: Cell<(i32, i32, i32, i32)> = const { Cell::new((-1, -1, -1, -1)) }; // last work area reserved by place()
}

/// A `...W` buffer: icon codepoints are translated to the bundled font where that is the one in use (see
/// `winrust_common::iconfont`).
fn wide(s: &str) -> Vec<u16> {
    winrust_common::iconfont::wide(s)
}
fn sc(v: i32) -> i32 {
    (v as f32 * SCALE.get()) as i32
}
/// Taskbar symbols use the chosen size; slots and hit targets stay unchanged.
fn icon_sc(v: i32) -> i32 {
    sc((v as f32 * i18n::style::icon_size() as f32 / 100.0).round() as i32).max(1)
}
/// The bar window's height: the dock's window is taller than its pill, so a magnified icon can rise above the glass.
fn win_h() -> i32 {
    if dock() { bar_h() + dock_lift() } else { bar_h() }
}
fn bar_h() -> i32 {
    let d = [-6, 0, 8][i18n::style::bar_size() as usize % 3]; // small / normal / large
    if dock() {
        sc(64 + d) // the macOS-style pill: 48px icons in a 64px bar (0.75)
    } else if vert() {
        sc(60 + d)
    } else {
        sc(BAR_H + d)
    }
}

/// Extra window height above the dock's pill: a magnified icon rises above it, as on a Mac (the pill itself keeps
/// `bar_h()`; nothing reserves this strip, so maximized windows are unaffected). As tall as the biggest icon needs.
fn dock_lift() -> i32 {
    // the lens swells the whole pill upward from its floor: room for the tallest thing it can lift
    ((bar_h() - sc(6)) as f32 * DOCK_GROW) as i32 + sc(12)
}
/// How much the dock's lens magnifies at its middle (1 + this) and how wide the lens is, in slots.
const DOCK_GROW: f32 = 0.65;

/// The dock's lens: an abstract one, as on the Mac — it only decides how far an element is from the pointer and how
/// much it swells. Every element (app icon, Start orb, tray icon, the volume glyph, the clock's text) is scaled as a
/// whole and pushed outward; nothing is stretched, sheared, bent or half-magnified, and the pill's own height and
/// edges never change.
struct Lens {
    c: f32,    // the pointer, along the bar
    r: f32,    // half the lens's reach
    a: f32, // how much it magnifies at its middle
    k: f32, // how much of that spread actually happens (1, or less when the row would leave the screen)
}

/// The lens the dock is drawn through right now, or None when the pointer is not over the dock.
fn lens_now() -> Option<Lens> {
    if !dock() {
        return None;
    }
    // `TOPBAR_LENS_AT=x`: hold the lens at a fixed spot, for trying the dock out without a mouse
    let fixed: Option<i32> = match std::env::var("TOPBAR_LENS_AT").ok().as_deref() {
        // `TOPBAR_LENS_AT=file` follows %TEMP%\lens-at.txt, so the spot can be moved without a restart
        Some("file") => std::fs::read_to_string(std::env::temp_dir().join("lens-at.txt")).ok().and_then(|v| v.trim().parse().ok()),
        Some(v) => v.parse().ok(),
        None => None,
    };
    let sw = unsafe { if vert() { GetSystemMetrics(SM_CYSCREEN) } else { GetSystemMetrics(SM_CXSCREEN) } };
    let (cur, ramp) = match fixed {
        Some(x) => (x, 1.0),
        None => unsafe {
            let cur = dock_cursor();
            let cx = cur.unwrap_or(LENS_C.get());
            // The bar's window now spans the whole screen width so the pill can grow without being clipped. That is not
            // where the lens lives: it starts only when the pointer is on the pill — on the glass itself, or on an icon
            // that has already risen out of it. Otherwise the Start orb swelled while the mouse was still on its way.
            let mut p: POINT = zeroed();
            GetCursorPos(&mut p);
            let mut wr: RECT = zeroed();
            GetWindowRect(BAR.load(Relaxed) as HWND, &mut wr);
            let lift = dock_lift();
            let glass_h = (win_h() - lift).max(1) as f32;
            let py = p.y - wr.top;
            let (pl, pr) = pill_span_rest(sw);
            let on_glass = capsule_cover(cx as f32, (py - lift) as f32, pl as f32, pr as f32, glass_h) > 0.5;
            let on_icon = ICON_RECTS.with_borrow(|v| v.iter().any(|&(r, _)| cx >= r.left && cx < r.right && py >= r.top && py < r.bottom));
            // The lens is not switched on and off: it grows in and out over the same 130/180 ms glide the hover uses, so
            // sliding into the pill from the side does not snap the icons to their magnified sizes.
            let t = hv(LENS_KEY, cur.is_some() && (on_glass || on_icon));
            if t <= 0.02 {
                return None;
            }
            let c = cur.unwrap_or(LENS_C.get());
            LENS_C.set(c);
            BUSY.set(true); // a frame every 16 ms while the lens is on: the pointer's position is read afresh each one
            (c, t)
        },
    };
    let l = layout(sw);
    // 2.6 slots: the element under the pointer plus two on either side, as the mac's lens does
    let mut lens = Lens { c: cur as f32, r: (l.bw + l.gap) as f32 * 2.6, a: DOCK_GROW * ramp, k: 1.0 };
    // the row may not spread off the screen (the clock sits at its very end): squeeze the push when it would
    let n = primary_n().max(1) as i32;
    let (first, last) = ((l.btn_pos(0) + l.bw / 2) as f32, (l.btn_pos(n - 1) + l.bw / 2) as f32);
    let (lo, hi) = (l.bw as f32 / 2.0 + sc(6) as f32, sw as f32 - sc(6) as f32);
    let mut k = 1.0f32;
    let d0 = lens.c - lens.dst_of(first);
    if d0 > 0.0 {
        k = k.min((lens.c - lo) / d0);
    }
    let d1 = lens.dst_of(last) - lens.c;
    if d1 > 0.0 {
        k = k.min((hi - lens.c) / d1);
    }
    lens.k = k.clamp(0.0, 1.0);
    Some(lens)
}

/// How much an element whose middle sits at `x` swells: the whole element, one factor, never a stretched piece.
fn lens_scale(lens: Option<&Lens>, x: i32) -> f32 {
    lens.map_or(1.0, |l| l.m(x as f32))
}

/// Where that element is drawn: pushed outward from the pointer exactly as far as the lens says.
fn lens_at(lens: Option<&Lens>, x: i32) -> i32 {
    lens.map_or(x, |l| l.dst_of(x as f32).round() as i32)
}

/// A cell through the lens: as wide and as far out as its icon, so a highlight is never left behind at the old size.
/// Only the width follows the lens — the pill's own height never changes.
fn lens_cell(lens: Option<&Lens>, r: RECT) -> RECT {
    let Some(l) = lens else { return r };
    let cx = (r.left + r.right) / 2;
    let s = l.m(cx as f32);
    let dx = lens_place(lens, cx, r.right - r.left) - cx;
    let hw = ((r.right - r.left) as f32 * s * 0.5) as i32;
    RECT { left: cx - hw + dx, top: r.top, right: cx + hw + dx, bottom: r.bottom }
}

/// Where an element `width` wide is drawn: the lens's image of its middle, and nothing else. The room its swelling
/// needs is already in that image (see `lens_span`): an element that added half its own growth on the far side of the
/// pointer jumped by that growth the instant the pointer crossed it, which is what made the tray, the speaker and the
/// clock snap as the mouse slid along the dock.
fn lens_place(lens: Option<&Lens>, x: i32, _width: i32) -> i32 {
    lens.map_or(x, |l| l.dst_of(x as f32).round() as i32)
}

/// Where an element `width` wide sits under the lens, and how wide it is drawn: the lens's image of its two edges. The
/// edge an element ends on is the edge its neighbour starts on, so the row stays exactly edge to edge: no gap, no
/// overlap, and nothing to jump when the pointer passes an element (the old `own` term, added to the far side of the
/// pointer, made every cell of the right end move by its own growth at the instant the pointer crossed it). Kept inside
/// the screen, so the clock at the far right grows inward instead of running off it.
fn lens_span(lens: Option<&Lens>, x: i32, width: i32, win: i32) -> (i32, i32) {
    let Some(l) = lens else { return (x, width) };
    let (l0, r0) = (l.dst_of(x as f32), l.dst_of((x + width) as f32));
    let wider = ((r0 - l0).round() as i32).max(1);
    let left = (l0.round() as i32).min((win - wider).max(0)).max(0);
    (left, wider)
}

/// A label or glyph of the bar's right end (the language, the speaker, the clock) drawn through the lens. The world
/// transform scales the GDI outlines, so a swollen label stays crisp: GDI+ cannot reach the icon font at all (it is a
/// private font of this process), and re-hinting a text at every step of the swell would make it snap.
unsafe fn lens_label(dc: HDC, s: &str, rest: RECT, c: u32, lens: Option<&Lens>, font: HFONT) {
    SelectObject(dc, font);
    let scaled = lens_begin(dc, lens, rest);
    text(dc, s, rest, c, DT_CENTER);
    if scaled {
        lens_end(dc);
    }
}

/// Text and glyphs are re-rendered at the lens's scale through the world transform: the outlines are scaled, so a
/// magnified label stays crisp (a stretched bitmap would not).
unsafe fn lens_begin(dc: HDC, lens: Option<&Lens>, rect: RECT) -> bool {
    let x = (rect.left + rect.right) / 2;
    let cy = (rect.top + rect.bottom) / 2;
    let (mid, s) = lens.map_or((x as f32, 1.0), |l| label_geometry(l, rect.left, rect.right, GetSystemMetrics(SM_CXSCREEN)));
    let push = mid - x as f32;
    if (s - 1.0).abs() < 0.01 && push == 0.0 {
        return false;
    }
    if SetGraphicsMode(dc, GM_ADVANCED) == 0 {
        return false;
    }
    let xf = XFORM { eM11: s, eM12: 0.0, eM21: 0.0, eM22: s, eDx: x as f32 * (1.0 - s) + push, eDy: cy as f32 * (1.0 - s) };
    SetWorldTransform(dc, &xf);
    true
}

/// Text through GDI+ instead of GDI. GDI hints glyphs to the pixel grid, so a label grown by the dock's lens snapped from
/// one hinted size to the next; GDI+ scales the outlines without hinting, and the label grows smoothly instead.
unsafe fn gp_text(dc: HDC, s: &str, r: RECT, c: u32, face: &str, px: f32, bold: bool) {
    if s.is_empty() || r.right <= r.left || px < 1.0 {
        return;
    }
    let mut g: *mut GpGraphics = null_mut();
    if GdipCreateFromHDC(dc, &mut g) != 0 || g.is_null() {
        return;
    }
    GdipSetPageUnit(g, UnitPixel);
    GdipSetTextRenderingHint(g, TextRenderingHintAntiAlias);
    let name = wide(face);
    let mut fam: *mut GpFontFamily = null_mut();
    if GdipCreateFontFamilyFromName(name.as_ptr(), null_mut(), &mut fam) != 0 || fam.is_null() {
        GdipDeleteGraphics(g);
        return;
    }
    let mut f: *mut GpFont = null_mut();
    if GdipCreateFont(fam, px, if bold { 1 } else { 0 }, UnitPixel, &mut f) != 0 || f.is_null() {
        GdipDeleteFontFamily(fam);
        GdipDeleteGraphics(g);
        return;
    }
    let mut fmt: *mut GpStringFormat = null_mut();
    GdipCreateStringFormat(0, 0, &mut fmt);
    GdipSetStringFormatAlign(fmt, StringAlignmentCenter);
    GdipSetStringFormatLineAlign(fmt, StringAlignmentCenter);
    let mut br: *mut GpSolidFill = null_mut();
    // the bar's colours are COLORREF (0x00BBGGRR); GDI+ wants ARGB
    GdipCreateSolidFill(0xFF00_0000 | (c & 255) << 16 | (c & 0xFF00) | (c >> 16 & 255), &mut br);
    let ws = wide(s);
    let lr = RectF { X: r.left as f32, Y: r.top as f32, Width: (r.right - r.left) as f32, Height: (r.bottom - r.top) as f32 };
    GdipDrawString(g, ws.as_ptr(), -1, f, &lr, fmt, br as *mut GpBrush);
    GdipDeleteBrush(br as *mut GpBrush);
    GdipDeleteStringFormat(fmt);
    GdipDeleteFont(f);
    GdipDeleteFontFamily(fam);
    GdipDeleteGraphics(g);
}

unsafe fn lens_end(dc: HDC) {
    // GM_COMPATIBLE makes GDI ignore the transform, but GDI+ still reads the one the context keeps: leave it at the
    // identity, or the next GDI+ text (a fill, a label) would come out scaled a second time
    let identity = XFORM { eM11: 1.0, eM12: 0.0, eM21: 0.0, eM22: 1.0, eDx: 0.0, eDy: 0.0 };
    if SetGraphicsMode(dc, GM_ADVANCED) != 0 {
        SetWorldTransform(dc, &identity);
    }
    SetGraphicsMode(dc, GM_COMPATIBLE);
}

impl Lens {
    /// Magnification of the glass at `src`: 1 + a in the middle of the lens, exactly 1 at its rim (a cosine window, so
    /// the bulge covers the icon under the pointer and two on each side, and nothing beyond them).
    fn m(&self, src: f32) -> f32 {
        let t = ((src - self.c).abs() / self.r.max(1.0)).min(1.0);
        1.0 + self.a * (0.5 + 0.5 * (std::f32::consts::PI * t).cos())
    }

    /// How far `src` is drawn from the lens's middle (its image under the lens).
    fn dst_of(&self, src: f32) -> f32 {
        let n = 48;
        let (a, b) = if src >= self.c { (self.c, src) } else { (src, self.c) };
        let step = (b - a) / n as f32;
        let mut sum = 0.0;
        for i in 0..n {
            sum += self.m(a + (i as f32 + 0.5) * step);
        }
        let integral = sum * step * self.k;
        if src >= self.c { self.c + integral } else { self.c - integral }
    }

    /// Which source column is drawn at `dst`: the inverse of `dst_of`, by bisection (monotonic).
    fn src_of(&self, dst: f32) -> f32 {
        let (mut lo, mut hi) = (self.c - 8.0 * self.r, self.c + 8.0 * self.r);
        for _ in 0..20 {
            let mid = 0.5 * (lo + hi);
            if self.dst_of(mid) < dst {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        0.5 * (lo + hi)
    }
}

/// Where the pointer is along the bar (window coordinates), as long as it is over the dock's window.
///
/// It asks the cursor rather than HOT: a tooltip or a live preview opens above the bar and takes the hover away, and the
/// icons must not snap back to rest under the pointer while the preview of what is under it is up.
unsafe fn dock_cursor() -> Option<i32> {
    let mut p = POINT { x: 0, y: 0 };
    let mut wr: RECT = zeroed();
    if GetCursorPos(&mut p) == 0 || GetWindowRect(BAR.load(Relaxed) as HWND, &mut wr) == 0 {
        return None;
    }
    if p.y < wr.top || p.y >= wr.bottom || p.x < wr.left || p.x >= wr.right {
        return None; // the pointer left the dock altogether
    }
    Some(p.x - wr.left)
}

/// A metric of the bar's right side (the tray, the system icons, the clock). The floating dock is twice as tall as a
/// plain strip and has 48 px app icons next to it, so at a plain strip's sizes the whole right half looks lost there.
fn rs(v: i32) -> i32 {
    sc(if dock() { v * 3 / 2 } else { v })
}

/// The slot a tray icon takes along the bar, and the size it is drawn at.
fn tray_pitch() -> i32 {
    rs(24)
}
fn tray_icon() -> i32 {
    if dock() { sc(20) } else { icon_sc(16) }
}

/// The wifi slot's width: a wired connection has no icon of its own, so its slot goes away instead of leaving a hole.
fn wifi_w() -> i32 {
    match net() {
        Link::Cable => 0,
        _ => rs(SYS_WIFI),
    }
}

/// The width of the right group: exactly what paint() draws at those offsets. A wider slot was a hole between the
/// volume icon and the clock (and a click on empty space opened the battery panel).
fn sys_w() -> i32 {
    rs(SYS_LANG + SYS_VOL + SYS_END + if BAT.get().0 >= 0 { SYS_BAT } else { 0 }) + wifi_w()
}
/// Width and height of `s` in the font `f` of `dc`.
unsafe fn text_size(dc: HDC, f: HFONT, s: &str) -> (i32, i32) {
    SelectObject(dc, f);
    let w = wide(s);
    let mut sz: SIZE = zeroed();
    GetTextExtentPoint32W(dc, w.as_ptr(), w.len() as i32 - 1, &mut sz);
    (sz.cx, sz.cy)
}
/// The clock cell: the wider of the time and the date in the bar's own fonts (the ones it paints them with), with the
/// same air on both sides, so a narrow clock ("9:05") and a wide date sit the same in it.
fn clock_w() -> i32 {
    unsafe {
        let [_, f_small, _, f_bold] = bar_fonts();
        let dc = CreateCompatibleDC(null_mut());
        let (tm, dt) = clock_texts();
        let w = clock_cell_w(text_size(dc, f_bold, &tm).0, text_size(dc, f_small, &dt).0);
        DeleteDC(dc);
        w
    }
}
/// The cell of the clock: the wider of its two lines plus the same air on both sides.
fn clock_cell_w(tw: i32, dw: i32) -> i32 {
    (tw.max(dw) + 2 * sc(CLOCK_PAD)).max(sc(CLOCK_MIN))
}
/// Screen y of the bar's top edge when it is in place (bottom of the primary monitor, its middle for the middle dock,
/// or its top in the tiling style).
unsafe fn bar_top() -> i32 {
    let sh = GetSystemMetrics(SM_CYSCREEN);
    if at_top() {
        0
    } else if middle() {
        (sh - bar_h()) / 2
    } else {
        sh - bar_h() - dock_gap()
    }
}

// ---------- taskbar / appbar ----------

const FCELL: i32 = 38;

/// (columns, window width, window height) for the current number of icons.
fn fly_size() -> (usize, i32, i32) {
    let n = over_idx().len().max(1);
    let cols = n.min(6);
    (cols, sc(FCELL) * cols as i32 + sc(16), sc(FCELL) * n.div_ceil(cols) as i32 + sc(16) + sc(26))
}

unsafe fn fly_toggle() {
    let w = TRAYFLY.get();
    if IsWindowVisible(w) != 0 {
        ShowWindow(w, SW_HIDE);
        InvalidateRect(BAR.load(Relaxed) as HWND, null(), 0); // the bar's chevron turns with it
        return;
    }
    let (_, fw, fh) = fly_size();
    FHOT.set(-1);
    let scr = GetSystemMetrics(SM_CXSCREEN);
    let (bx, bw) = bar_x_w();
    let cx = bx + layout(if vert() { axis_len() } else { bw }).apps.0 + sc(12); // above the chevron
    SetWindowRgn(w, CreateRoundRectRgn(0, 0, fw + 1, fh + 1, rr(12), rr(12)), 1);
    let (x, y) = if vert() { (side_x(fw), (cx - fh / 2).min(GetSystemMetrics(SM_CYSCREEN) - fh - sc(8)).max(sc(8))) } else { ((cx - fw / 2).min(scr - fw - sc(8)).max(sc(8)), pop_y(fh)) };
    TF_ANIM.set((now_ms(), x, y));
    SetLayeredWindowAttributes(w, 0, 0, LWA_ALPHA); // tf_step fades it in
    SetWindowPos(w, HWND_TOPMOST, x, y + tf_slide(0.0), fw, fh, SWP_SHOWWINDOW);
    InvalidateRect(BAR.load(Relaxed) as HWND, null(), 0); // the bar's chevron turns with it
    SetTimer(w, 1, 15, None);
    SetForegroundWindow(w); // so that WM_ACTIVATE tells us when the user clicks elsewhere
}

/// How far the tray flyout still is from its place at opening progress `e` (0..1): it rises toward the bar's far side.
unsafe fn tf_slide(e: f32) -> i32 {
    let d = ((1.0 - e) * sc(14) as f32) as i32;
    if at_top() { -d } else { d }
}

/// Opening progress 0..1 of the tray flyout, eased, and of its icon `n` (each one starts 25 ms after the previous).
unsafe fn tf_progress(n: i32) -> f32 {
    let age = now_ms().saturating_sub(TF_ANIM.get().0) as f32;
    ease(((age - 25.0 * n as f32) / 200.0).clamp(0.0, 1.0))
}

/// A tray icon held down in the overflow panel: dragging it onto the bar moves it to the visible tray, a plain click
/// still activates the app. Mouse capture keeps the whole gesture inside fly_proc even after the pointer leaves the panel.
struct TrayDrag {
    t: (HWND, u32, u32, u32),
    key: String,
    x: i32,
    y: i32,
    moved: bool,
}
thread_local! { static FDRAG: RefCell<Option<TrayDrag>> = const { RefCell::new(None) }; }

// The mirror gesture on the bar itself: a tray icon kept on the bar, held down and dragged onto the chevron (or the
// open overflow panel) goes back into the panel. A plain click still goes to the app on release.
thread_local! { static BDRAG: RefCell<Option<TrayDrag>> = const { RefCell::new(None) }; }

/// The tray icon of a bar hit (`TAPP` + slot, 1 = the first kept icon): its click tuple and the exe key it is kept under.
fn tray_at(h: i32) -> Option<((HWND, u32, u32, u32), String)> {
    let slot = h - TAPP;
    if !(1..100).contains(&slot) {
        return None;
    }
    bar_idx().get((slot - 1) as usize).and_then(|&i| TAPPS.with_borrow(|t| t.get(i).map(|x| ((x.hwnd, x.uid, x.cb, x.ver), x.key.clone()))))
}

/// Whether a point of the bar is over the open overflow panel: dropping a tray icon there hides it too, so the gesture
/// does not have to end on the chevron's narrow slot.
unsafe fn over_fly(hwnd: HWND, x: i32, y: i32) -> bool {
    let f = TRAYFLY.get();
    if f.is_null() || IsWindowVisible(f) == 0 {
        return false;
    }
    let mut p = POINT { x, y };
    ClientToScreen(hwnd, &mut p);
    let mut r: RECT = zeroed();
    GetWindowRect(f, &mut r);
    p.x >= r.left && p.x < r.right && p.y >= r.top && p.y < r.bottom
}

unsafe extern "system" fn fly_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let cell_at = |lp: LPARAM| -> i32 {
        let (x, y) = ((lp & 0xffff) as i16 as i32 - sc(8), ((lp >> 16) & 0xffff) as i16 as i32 - sc(8));
        let (cols, _, _) = fly_size();
        let n = over_idx().len() as i32;
        if x < 0 || y < 0 || x >= sc(FCELL) * cols as i32 {
            return -1;
        }
        let i = (y / sc(FCELL)) * cols as i32 + x / sc(FCELL);
        if i < n { i } else { -1 }
    };
    match msg {
        WM_PAINT => {
            let mut ps: PAINTSTRUCT = zeroed();
            let wdc = BeginPaint(hwnd, &mut ps);
            let mut r: RECT = zeroed();
            GetClientRect(hwnd, &mut r);
            // drawn off screen first: painting every animation frame straight to the window flickered (#199)
            let (dc, bmp) = (CreateCompatibleDC(wdc), CreateCompatibleBitmap(wdc, r.right, r.bottom));
            let screen_bmp = SelectObject(dc, bmp);
            fill(dc, r, pal().line, sc(12));
            fill(dc, RECT { left: 1, top: 1, right: r.right - 1, bottom: r.bottom - 1 }, pal().bg, sc(12));
            let (cols, _, _) = fly_size();
            let f = tip_font();
            let of = SelectObject(dc, f);
            SetBkMode(dc, TRANSPARENT as i32);
            SetTextColor(dc, pal().dim);
            let mut tip = String::new();
            let over = over_idx();
            TAPPS.with_borrow(|t| {
                for (n, ti) in over.iter().map(|&i| &t[i]).enumerate() {
                    let (x, y) = (sc(8) + (n % cols) as i32 * sc(FCELL), sc(8) + (n / cols) as i32 * sc(FCELL));
                    if FHOT.get() == n as i32 {
                        fill(dc, RECT { left: x, top: y, right: x + sc(FCELL), bottom: y + sc(FCELL) }, pal().hover, sc(6));
                        tip = ti.tip.clone();
                    }
                    if !ti.icon.is_null() {
                        // 16 logical px, the small-icon size apps make theirs for: any other size gets resampled and blurs
                        DrawIconEx(dc, x + sc(19) - sc(16) / 2, y + sc(18) - sc(16) / 2, ti.icon, sc(16), sc(16), 0, null_mut(), DI_NORMAL);
                    }
                }
            });
            if tip.is_empty() {
                tip = if over.is_empty() { t!("Больше значков нет", "No more icons", ja: "これ以上アイコンはありません", pt: "Não há mais ícones", zh: "没有更多图标").into() } else { t!("Средняя кнопка: перенести на панель", "Middle click: move to the bar", ja: "中クリック: バーに移動", pt: "Clique do meio: mover para a barra", zh: "中键单击：移到任务栏").into() };
            }
            let mut tr = RECT { left: sc(10), top: r.bottom - sc(26), right: r.right - sc(10), bottom: r.bottom - sc(4) };
            DrawTextW(dc, wide(&tip).as_ptr(), -1, &mut tr, DT_LEFT | DT_NOPREFIX | DT_SINGLELINE | DT_END_ELLIPSIS | DT_VCENTER);
            SelectObject(dc, of);
            DeleteObject(f);
            BitBlt(wdc, 0, 0, r.right, r.bottom, dc, 0, 0, SRCCOPY);
            SelectObject(dc, screen_bmp);
            DeleteObject(bmp);
            DeleteDC(dc);
            EndPaint(hwnd, &ps);
            0
        }
        WM_ERASEBKGND => 1,
        WM_MOUSEMOVE => {
            let mut tme = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
            TrackMouseEvent(&mut tme);
            if FDRAG.with_borrow(|d| d.is_some()) {
                let (x, y) = ((lp & 0xffff) as i16 as i32, (lp >> 16) as i16 as i32);
                FDRAG.with_borrow_mut(|d| {
                    if let Some(d) = d {
                        if (x - d.x).abs() >= sc(4) || (y - d.y).abs() >= sc(4) {
                            d.moved = true;
                        }
                    }
                });
            } else if FHOT.replace(cell_at(lp)) != cell_at(lp) {
                InvalidateRect(hwnd, null(), 0);
            }
            0
        }
        WM_MOUSELEAVE => {
            FHOT.set(-1);
            InvalidateRect(hwnd, null(), 0);
            0
        }
        WM_LBUTTONDOWN => {
            let i = cell_at(lp);
            let ti = over_idx().get(i.max(0) as usize).and_then(|&k| TAPPS.with_borrow(|t| t.get(k).map(|x| ((x.hwnd, x.uid, x.cb, x.ver), x.key.clone()))));
            if let (true, Some((t, key))) = (i >= 0, ti) {
                FDRAG.set(Some(TrayDrag { t, key, x: (lp & 0xffff) as i16 as i32, y: (lp >> 16) as i16 as i32, moved: false }));
                SetCapture(hwnd);
            }
            0
        }
        WM_LBUTTONUP => {
            // take first: ReleaseCapture sends WM_CAPTURECHANGED, which otherwise clears the drag before we read it
            let drag = FDRAG.take();
            ReleaseCapture();
            if let Some(d) = drag {
                let (x, y) = ((lp & 0xffff) as i16 as i32, (lp >> 16) as i16 as i32);
                let mut p = POINT { x, y };
                ClientToScreen(hwnd, &mut p);
                let bar = BAR.load(Relaxed) as HWND;
                let mut r: RECT = zeroed();
                GetWindowRect(bar, &mut r);
                let over_bar = p.x >= r.left && p.x < r.right && p.y >= r.top && p.y < r.bottom;
                if d.moved && over_bar {
                    toggle_shown(&d.key); // dragged out of the overflow onto the bar: the same thing middle click does
                    InvalidateRect(bar, null(), 0);
                } else {
                    ShowWindow(hwnd, SW_HIDE);
                    InvalidateRect(bar, null(), 0); // the bar's chevron turns with it
                    tray_click(d.t, true);
                }
            }
            0
        }
        WM_CAPTURECHANGED => {
            FDRAG.take();
            0
        }
        WM_RBUTTONDOWN | WM_MBUTTONDOWN => {
            let i = cell_at(lp);
            let ti = over_idx().get(i.max(0) as usize).and_then(|&k| TAPPS.with_borrow(|t| t.get(k).map(|x| (x.hwnd, x.uid, x.cb, x.ver))));
            if let (true, Some(t)) = (i >= 0, ti) {
                if msg == WM_MBUTTONDOWN {
                    let key = over_idx().get(i as usize).and_then(|&k| TAPPS.with_borrow(|t| t.get(k).map(|x| x.key.clone())));
                    if let Some(key) = key { toggle_shown(&key); }
                    InvalidateRect(hwnd, null(), 0);
                } else {
                    ShowWindow(hwnd, SW_HIDE);
                    InvalidateRect(BAR.load(Relaxed) as HWND, null(), 0); // the bar's chevron turns with it
                    tray_click(t, false);
                }
            }
            0
        }
        WM_ACTIVATE if wp & 0xffff == 0 => {
            ShowWindow(hwnd, SW_HIDE);
            InvalidateRect(BAR.load(Relaxed) as HWND, null(), 0); // the bar's chevron turns with it
            0
        }
        WM_TIMER => {
            let (_, x, y) = TF_ANIM.get();
            let e = tf_progress(0);
            SetLayeredWindowAttributes(hwnd, 0, (255.0 * e) as u8, LWA_ALPHA);
            SetWindowPos(hwnd, null_mut(), x, y + tf_slide(e), 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
            InvalidateRect(hwnd, null(), 0);
            if e >= 1.0 {
                KillTimer(hwnd, 1);
            }
            0
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

// ---------- tray tooltip: a small popup under the icon after the mouse rests on it ----------

unsafe fn tip_font() -> HFONT {
    CreateFontW(-sc(12), 0, 0, 0, 400, 0, 0, 0, 1, 0, 0, 5, 0, wide(ui_face()).as_ptr())
}

unsafe extern "system" fn tip_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg != WM_PAINT {
        return DefWindowProcW(hwnd, msg, wp, lp);
    }
    let mut ps: PAINTSTRUCT = zeroed();
    let dc = BeginPaint(hwnd, &mut ps);
    let mut r: RECT = zeroed();
    GetClientRect(hwnd, &mut r);
    fill(dc, r, pal().line, sc(8));
    fill(dc, RECT { left: 1, top: 1, right: r.right - 1, bottom: r.bottom - 1 }, pal().bg, sc(8));
    let f = tip_font();
    let of = SelectObject(dc, f);
    SetBkMode(dc, TRANSPARENT as i32);
    SetTextColor(dc, pal().text);
    let mut tr = RECT { left: sc(8), top: sc(5), right: r.right - sc(8), bottom: r.bottom - sc(5) };
    TIP.with_borrow(|s| DrawTextW(dc, wide(s).as_ptr(), -1, &mut tr, DT_LEFT | DT_NOPREFIX | DT_WORDBREAK));
    SelectObject(dc, of);
    DeleteObject(f);
    EndPaint(hwnd, &ps);
    0
}

/// Tooltip text of a bar element ("" = none).
unsafe fn tip_text(h: i32) -> String {
    match h {
        KEYB => t!("Сенсорная клавиатура", "Touch keyboard", ja: "タッチ キーボード", pt: "Teclado virtual", zh: "触摸键盘").into(),
        0 => "Start".into(),
        TAPP => "Hidden icons".into(),
        SHOWDESK => t!("Показать рабочий стол", "Show desktop", ja: "デスクトップを表示", pt: "Mostrar a área de trabalho", zh: "显示桌面").into(),
        CLOCK => {
            let mut t: SYSTEMTIME = zeroed();
            GetLocalTime(&mut t);
            let mut b = [0u16; 80];
            let n = GetDateFormatW(0x0400, 2, &t, null(), b.as_mut_ptr(), 80).max(1) as usize - 1; // DATE_LONGDATE
            String::from_utf16_lossy(&b[..n])
        }
        LANG => tf!("Язык ввода: {}", "Input language: {}", ja: "入力言語: {}", pt: "Idioma de entrada: {}", zh: "输入语言：{}", layout_names(layouts().1).0),
        WIFI_I => match net() {
            Link::Wifi(q) => tf!("Wi‑Fi · сигнал {q}%", "Wi‑Fi · signal {q}%", ja: "Wi‑Fi · 信号 {q}%", pt: "Wi‑Fi · sinal {q}%", zh: "Wi‑Fi · 信号 {q}%"),
            Link::NoInternet(_) => t!("Wi‑Fi подключён, но интернета нет", "Wi‑Fi connected, no internet", ja: "Wi‑Fi 接続済み、インターネットなし", pt: "Wi‑Fi conectado, sem internet", zh: "Wi‑Fi 已连接，无 Internet").into(),
            Link::Cable => t!("Интернет по кабелю", "Internet over a cable", ja: "有線のインターネット", pt: "Internet por cabo", zh: "有线网络").into(),
            Link::Offline => t!("Нет подключения к сети", "Not connected", ja: "未接続", pt: "Não conectado", zh: "未连接").into(),
        },
        VOL_I => vol_tip(),
        BAT_I => match BAT.get() {
            (p, ac) if p >= 0 => format!("Battery {p}%{}", if ac { " · plugged in" } else { "" }),
            _ => String::new(),
        },
        t if t > TAPP && t < TAPP + 100 => bar_idx().get((t - TAPP - 1) as usize).and_then(|&i| TAPPS.with_borrow(|t| t.get(i).map(|i| i.tip.clone()))).unwrap_or_default(),
        i if i >= 1 => {
            let (wins, lnk) = BTNS.with_borrow(|b| b.get(i as usize).map(|b| (b.wins.clone(), b.pin.and_then(|p| PINS.with_borrow(|p2| p2.get(p).map(|x| wstr_of(&x.lnk))))))).unwrap_or_default();
            let title = |w: HWND| {
                let mut b = [0u16; 256];
                let n = GetWindowTextW(w, b.as_mut_ptr(), 256).max(0) as usize;
                String::from_utf16_lossy(&b[..n])
            };
            match (wins.first(), lnk) {
                (Some(&w), _) if wins.len() > 1 => format!("{}  (+{})", title(w), wins.len() - 1),
                (Some(&w), _) => title(w),
                (None, Some(l)) => std::path::Path::new(&l).file_stem().unwrap_or_default().to_string_lossy().into(),
                _ => String::new(),
            }
        }
        _ => String::new(),
    }
}

fn vol_tip() -> String {
    match VOL.get() {
        (v, false) if v >= 0 => format!("Volume {v}%"),
        (_, true) => "Muted".into(),
        _ => "Volume".into(),
    }
}

/// Shows `s` in a small rounded popup above the bar, centered on screen x `cx`.
unsafe fn show_tip(s: String, cx: i32) {
    let tw = TIPWND.get();
    if s.is_empty() || tw.is_null() {
        return;
    }
    let (dc, f) = (GetDC(tw), tip_font());
    let of = SelectObject(dc, f);
    let mut r = RECT { left: 0, top: 0, right: sc(280), bottom: 0 };
    DrawTextW(dc, wide(&s).as_ptr(), -1, &mut r, DT_CALCRECT | DT_NOPREFIX | DT_WORDBREAK);
    SelectObject(dc, of);
    DeleteObject(f);
    ReleaseDC(tw, dc);
    let (w, h) = (r.right + sc(16), r.bottom + sc(10));
    TIP.set(s);
    SetWindowRgn(tw, CreateRoundRectRgn(0, 0, w + 1, h + 1, rr(8), rr(8)), 1);
    if vert() {
        let y = (cx - h / 2).min(GetSystemMetrics(SM_CYSCREEN) - h - sc(4)).max(sc(4));
        SetWindowPos(tw, HWND_TOPMOST, side_x(w), y, w, h, SWP_NOACTIVATE | SWP_SHOWWINDOW);
        InvalidateRect(tw, null(), 1);
        return;
    }
    let x = (cx - w / 2).min(GetSystemMetrics(SM_CXSCREEN) - w - sc(4)).max(sc(4));
    let clear = if dock() { dock_lift() } else { 0 }; // above the pill, clear of a magnified icon
    SetWindowPos(tw, HWND_TOPMOST, x, if at_top() { bar_h() - bar_off() + sc(6) } else { bar_top() + bar_off() - h - sc(6) - clear }, w, h, SWP_NOACTIVATE | SWP_SHOWWINDOW);
    InvalidateRect(tw, null(), 1);
}

// ---------- Alt+Tab switcher: a grid of the open windows with live previews, most recently used first (#92) ----------

const SW_CLIP_TIMER: usize = 9;
const SW_PEEK_TIMER: usize = 10;

thread_local! {
    static SW_HOVER: Cell<Option<usize>> = const { Cell::new(None) };
    static SW_PEEK: Cell<Option<(HWND, isize)>> = const { Cell::new(None) };
}

// Hover never changes the keyboard target, even when Alt is released during a peek.
unsafe fn sw_hover(sw: HWND, card: Option<usize>) {
    if SW_HOVER.replace(card) == card { return; }
    KillTimer(sw, SW_PEEK_TIMER);
    if let Some((host, id)) = SW_PEEK.take() {
        windows_sys::Win32::Graphics::Dwm::DwmUnregisterThumbnail(id);
        DestroyWindow(host);
    }
    if card.is_some() {
        SetTimer(sw, SW_PEEK_TIMER, 300, None);
    }
    InvalidateRect(sw, null(), 0);
}

// Show a live copy behind the grid without raising or restoring the real window.
unsafe fn sw_peek(sw: HWND) {
    use windows_sys::Win32::Graphics::Dwm::*;
    KillTimer(sw, SW_PEEK_TIMER);
    let Some(k) = SW_HOVER.get() else { return };
    let Some(w) = SW.with_borrow(|(v, _)| v.get(k).copied()) else { return };
    let mut r: RECT = zeroed();
    if IsIconic(w) != 0 || GetWindowRect(w, &mut r) == 0 { return; }
    let (width, height) = (r.right - r.left, r.bottom - r.top);
    if width <= 0 || height <= 0 { return; }
    let host = CreateWindowExW(WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT,
        wide("STATIC").as_ptr(), null(), WS_POPUP | WS_DISABLED, r.left, r.top, width, height,
        null_mut(), null_mut(), GetModuleHandleW(null()), null());
    if host.is_null() { return; }
    let mut id = 0;
    if DwmRegisterThumbnail(host, w, &mut id) != 0 {
        DestroyWindow(host);
        return;
    }
    let props = DWM_THUMBNAIL_PROPERTIES {
        dwFlags: DWM_TNP_RECTDESTINATION | DWM_TNP_VISIBLE,
        rcDestination: RECT { left: 0, top: 0, right: width, bottom: height },
        fVisible: 1,
        ..zeroed()
    };
    if DwmUpdateThumbnailProperties(id, &props) != 0 {
        DwmUnregisterThumbnail(id);
        DestroyWindow(host);
        return;
    }
    SW_PEEK.set(Some((host, id)));
    SetWindowPos(host, sw, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW);
}

thread_local! {
    static SW_MON: Cell<RECT> = const { Cell::new(RECT { left: 0, top: 0, right: 0, bottom: 0 }) }; // the monitor it is shown on
    static SW_CARDS: RefCell<(Vec<RECT>, Vec<isize>)> = const { RefCell::new((Vec::new(), Vec::new())) }; // card rects, DWM previews
    // where the pointer was when the switcher opened: a window appearing under a still pointer gets a WM_MOUSEMOVE,
    // which must not pick the card under it (#183, #116); None once the pointer really moved
    static SW_PT: Cell<Option<(i32, i32)>> = const { Cell::new(None) };
    // a game's cursor clip when the switcher opened, and its window: put back on close when we return to it
    static SW_CLIP: Cell<Option<(RECT, HWND)>> = const { Cell::new(None) };
}

unsafe fn cursor() -> (i32, i32) {
    let mut p: POINT = zeroed();
    GetCursorPos(&mut p);
    (p.x, p.y)
}

/// A clip smaller than the whole virtual desktop: a game (or another app) has confined the pointer.
unsafe fn clipped(c: &RECT) -> bool {
    c.left > GetSystemMetrics(SM_XVIRTUALSCREEN)
        || c.top > GetSystemMetrics(SM_YVIRTUALSCREEN)
        || c.right < GetSystemMetrics(SM_XVIRTUALSCREEN) + GetSystemMetrics(SM_CXVIRTUALSCREEN)
        || c.bottom < GetSystemMetrics(SM_YVIRTUALSCREEN) + GetSystemMetrics(SM_CYVIRTUALSCREEN)
}

unsafe fn alt_tab(back: bool) {
    let sw = SWWND.get();
    sw_hover(sw, None);
    SW_PT.set(Some(cursor()));
    if IsWindowVisible(sw) == 0 {
        let mut v: Vec<HWND> = Vec::new();
        EnumWindows(Some(collect), &mut v as *mut _ as LPARAM); // z-order: the active window first, then the one before it
        // per monitor: only the windows on the active window's monitor (when there is another one to switch to), shown on that monitor
        let mut mon = RECT { left: 0, top: 0, right: GetSystemMetrics(SM_CXSCREEN), bottom: GetSystemMetrics(SM_CYSCREEN) };
        if i18n::style::alttab_per_monitor() && !v.is_empty() {
            let of = |w: HWND| MonitorFromWindow(w, MONITOR_DEFAULTTONEAREST);
            let m0 = of(v[0]);
            let mut mi: MONITORINFO = zeroed();
            mi.cbSize = size_of::<MONITORINFO>() as u32;
            if GetMonitorInfoW(m0, &mut mi) != 0 {
                let same: Vec<HWND> = v.iter().copied().filter(|&w| of(w) == m0).collect();
                if same.len() > 1 {
                    v = same;
                    mon = mi.rcMonitor;
                }
            }
        }
        let n = v.len();
        if n == 0 {
            return SWITCHING.store(false, Relaxed);
        }
        SW.set((v, if n == 1 { 0 } else if back { n - 1 } else { 1 }));
        SW_MON.set(mon);
        // a game in mouse-look clips the pointer to a pixel at its center and re-clips it while it keeps the focus, so the
        // pointer snaps back the moment it leaves the cards. Take the focus (as the system switcher does) so the game lets
        // the pointer go anywhere, and release the clip too in case it keeps it without the focus.
        let mut c: RECT = zeroed();
        let fg = GetForegroundWindow();
        SW_CLIP.set(None);
        if GetClipCursor(&mut c) != 0 && clipped(&c) {
            SW_CLIP.set(Some((c, fg)));
            ClipCursor(null());
            SetTimer(sw, SW_CLIP_TIMER, 10, None);
        }
        sw_layout(sw);
        if SW_CLIP.get().is_some() {
            let ex = GetWindowLongW(sw, GWL_EXSTYLE) as u32;
            SetWindowLongW(sw, GWL_EXSTYLE, (ex & !WS_EX_NOACTIVATE) as i32);
            force_fg(sw);
        }
    } else {
        SW.with_borrow_mut(|(v, i)| *i = if back { (*i + v.len() - 1) % v.len() } else { (*i + 1) % v.len() });
    }
    InvalidateRect(sw, null(), 0);
    SW_SHOWN.store(SW.with_borrow(|(v, _)| !v.is_empty()), Relaxed); // sw_layout showed it
}

/// Sizes the switcher for its windows (centered on its monitor) and puts the live previews on the cards.
unsafe fn sw_layout(sw: HWND) {
    let mon = SW_MON.get();
    let (scr, sch) = (mon.right - mon.left, mon.bottom - mon.top);
    let pad = sc(thumbs::GAP) + sc(4);
    let wins = SW.with_borrow(|(v, _)| v.clone());
    let k = if opt(Opt::BigAltTab) != 0 { 5 } else { 3 }; // halves: bigger than the hover previews (#190)
    let (mut rects, tw, th) = thumbs::grid(wins.len(), scr * 9 / 10 - 2 * pad, sch * 8 / 10 - 2 * pad, sc(thumbs::CARD_W * k / 2), sc(thumbs::CARD_H * k / 2), sc(thumbs::GAP));
    rects.iter_mut().for_each(|r| *r = RECT { left: r.left + pad, top: r.top + pad, right: r.right + pad, bottom: r.bottom + pad });
    let (w, h) = (tw + 2 * pad, th + 2 * pad);
    SW_CARDS.with_borrow_mut(|(_, ids)| thumbs::unregister(sw, ids));
    SetWindowRgn(sw, CreateRoundRectRgn(0, 0, w + 1, h + 1, rr(18), rr(18)), 1);
    SetWindowPos(sw, HWND_TOPMOST, mon.left + (scr - w) / 2, mon.top + (sch - h) / 2, w, h, SWP_NOACTIVATE | SWP_SHOWWINDOW);
    let ids = thumbs::register(sw, &wins, &rects);
    SW_CARDS.set((rects, ids));
}

/// Delete (or a click on ×) in the switcher: closes the selected window and takes it off the list.
unsafe fn alt_close(clicked: Option<usize>) {
    sw_hover(SWWND.get(), None);
    let w = SW.with_borrow_mut(|(v, i)| {
        let k = clicked.unwrap_or(*i);
        let w = v.get(k).copied();
        if w.is_some() {
            v.remove(k);
            if k < *i { *i -= 1; }
            *i = (*i).min(v.len().saturating_sub(1));
        }
        w
    });
    if let Some(w) = w {
        PostMessageW(w, WM_CLOSE, 0, 0);
    }
    if SW.with_borrow(|(v, _)| v.is_empty()) {
        alt_done(true);
        SWITCHING.store(false, Relaxed);
    } else {
        sw_layout(SWWND.get());
        InvalidateRect(SWWND.get(), null(), 0);
    }
}

/// Alt released: switch to the selected window (restored if minimized). Esc: just close.
unsafe fn alt_done(cancel: bool) {
    // Nothing is on screen any more, so the hook must stop owning the arrows, Enter and Delete: the switcher's keys
    // go straight back to the program in front (a flag left set here would cost the user Enter everywhere).
    SWITCHING.store(false, Relaxed);
    SW_SHOWN.store(false, Relaxed);
    sw_hover(SWWND.get(), None);
    ShowWindow(SWWND.get(), SW_HIDE);
    KillTimer(SWWND.get(), SW_CLIP_TIMER);
    SW_CARDS.with_borrow_mut(|(r, ids)| {
        thumbs::unregister(SWWND.get(), ids);
        r.clear();
    });
    let (v, i) = SW.take();
    let target = v.get(i).copied().filter(|_| !cancel);
    if let Some(w) = target {
        if w as isize != FS_WND.get() {
            FS_LEFT.set(now_ms()); // the user left the fullscreen window: no settling wait (#269)
        }
        bring(w);
    }
    // we took the focus and made the switcher activatable because a game was clipping the pointer: put the style back,
    // return the focus to that game on Esc, and give it its mouse-look clip back when we stay on / return to it
    if let Some((c, fg)) = SW_CLIP.take() {
        let sw = SWWND.get();
        let ex = GetWindowLongW(sw, GWL_EXSTYLE) as u32;
        SetWindowLongW(sw, GWL_EXSTYLE, (ex | WS_EX_NOACTIVATE) as i32);
        if cancel {
            force_fg(fg);
        }
        if cancel || target == Some(fg) {
            ClipCursor(&c);
        }
    }
}

unsafe extern "system" fn sw_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let (x, y) = ((lp & 0xffff) as i16 as i32, (lp >> 16) as i16 as i32);
    let at = || SW_CARDS.with_borrow(|(r, _)| thumbs::card_at(r, x, y));
    match msg {
        WM_PAINT => SW.with_borrow(|(v, sel)| SW_CARDS.with_borrow(|(r, ids)| thumbs::paint(hwnd, v, r, ids, Some(*sel), SW_HOVER.get()))),
        WM_MOUSEACTIVATE => return MA_NOACTIVATE as isize,
        // Only a left click commits the pointed-at card.
        WM_MOUSEMOVE => {
            if opt(Opt::NoAltHover) != 0 || SW_PT.get().is_some_and(|p| p == cursor()) {
                return 0;
            }
            SW_PT.set(None);
            let card = at();
            if card.is_some() && SW_HOVER.get().is_none() {
                let mut tme = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
                TrackMouseEvent(&mut tme);
            }
            sw_hover(hwnd, card);
        }
        WM_MOUSELEAVE => sw_hover(hwnd, None),
        WM_TIMER if wp == SW_PEEK_TIMER => sw_peek(hwnd),
        WM_LBUTTONUP | WM_MBUTTONUP => {
            let Some(k) = at() else { return 0 };
            let c = SW_CARDS.with_borrow(|(r, _)| thumbs::close_rect(&r[k]));
            if msg == WM_MBUTTONUP || (x >= c.left && x < c.right && y >= c.top && y < c.bottom) {
                alt_close(Some(k));
            } else {
                SW.with_borrow_mut(|(_, i)| *i = k);
                SWITCHING.store(false, Relaxed);
                if GetAsyncKeyState(VK_MENU as i32) < 0 {
                    keys(&[0xE8]); // Alt is still down: its release must not open the menu bar of the app we switch to
                }
                alt_done(false);
            }
        }
        WM_MOUSEWHEEL => return 0,
        WM_TIMER if wp == SW_CLIP_TIMER => { ClipCursor(null()); }
        _ => return DefWindowProcW(hwnd, msg, wp, lp),
    }
    0
}

unsafe fn hide_tip(bar: HWND) {
    KillTimer(bar, 2);
    ShowWindow(TIPWND.get(), SW_HIDE);
}

unsafe fn set_state(hwnd: HWND, state: usize) {
    let mut ab: APPBARDATA = zeroed();
    ab.cbSize = size_of::<APPBARDATA>() as u32;
    ab.hWnd = hwnd;
    ab.lParam = state as isize;
    SHAppBarMessage(ABM_SETSTATE, &mut ab);
}

/// Hides the real taskbar and sets it to auto-hide so Windows gives its work-area strip back.
unsafe fn hide_taskbar() {
    set_state(tray()[0], ABS_AUTOHIDE as usize);
    for t in ours_to_hide() {
        ShowWindow(t, SW_HIDE);
    }
}

/// Explorer's taskbars the bar replaces: the other monitors' ones only while it has a bar of its own there.
unsafe fn ours_to_hide() -> Vec<HWND> {
    let mut t = tray();
    t.truncate(if second::enabled() { usize::MAX } else { 1 });
    t.retain(|t| !t.is_null());
    t
}

fn taskbar_state_file() -> PathBuf {
    appdata_file("topbar-taskbar-state.txt")
}

/// The taskbar mode (always on top / auto-hide bits) the user had before the bar hid it. It lives in a file so that
/// `--restore` (reshell's watchdog after a crash) puts back the user's own mode, not the Windows default.
fn saved_taskbar_state() -> Option<usize> {
    std::fs::read_to_string(taskbar_state_file()).ok()?.trim().parse().ok()
}

fn forget_taskbar_state() {
    let _ = std::fs::remove_file(taskbar_state_file());
}

/// At start: the mode to give back later. A file left by a crashed run wins (explorer's current mode is then our own
/// auto-hide); otherwise the current mode is the user's and is written down. Without explorer's taskbar: the default.
unsafe fn remember_taskbar_state() -> usize {
    if let Some(s) = saved_taskbar_state() {
        return s;
    }
    let tb = tray()[0];
    if tb.is_null() {
        return ABS_ALWAYSONTOP as usize;
    }
    let mut ab: APPBARDATA = zeroed();
    ab.cbSize = size_of::<APPBARDATA>() as u32;
    ab.hWnd = tb;
    let s = SHAppBarMessage(ABM_GETSTATE, &mut ab);
    let _ = std::fs::write(taskbar_state_file(), s.to_string());
    s
}

unsafe fn show_taskbar(state: usize) {
    set_state(tray()[0], state);
    for t in tray().into_iter().filter(|t| !t.is_null()) {
        ShowWindow(t, SW_SHOWNA);
    }
}

// explorer re-shows its taskbar on hover / restart; hide it again
unsafe fn hide_taskbar_if_shown() {
    if ours_to_hide().into_iter().any(|t| IsWindowVisible(t) != 0) {
        hide_taskbar();
    }
}

/// Reserves a strip on the bar's screen edge so maximized windows stay clear of it.
unsafe fn place(hwnd: HWND) {
    // place() runs before BAR is stored, so the guard in apply_opacity cannot recognise the main bar yet
    if !dock() {
        apply_opacity(hwnd);
    }
    if !middle() {
        // any other position is resident: a middle bar left summoned must not follow to the edge
        SUMMONED.store(false, Relaxed);
        KillTimer(hwnd, 8);
    }
    let (cx, cy) = (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN));
    let mut ab: APPBARDATA = zeroed();
    ab.cbSize = size_of::<APPBARDATA>() as u32;
    ab.hWnd = hwnd;
    // the reserved strip: the bar itself plus the dock's gap under it
    // the dock reserves nothing: maximized windows take the whole screen and the dock slides away over them
    let strip = if dock() || i18n::style::autohide() { 0 } else { bar_h() };
    if vert() {
        let left = i18n::style::side() == i18n::style::Side::Left;
        ab.uEdge = if left { ABE_LEFT } else { ABE_RIGHT };
        ab.rc = if left { RECT { left: 0, top: 0, right: strip, bottom: cy } } else { RECT { left: cx - strip, top: 0, right: cx, bottom: cy } };
        SHAppBarMessage(ABM_QUERYPOS, &mut ab);
        if left { ab.rc.left = sane_edge(ab.rc.left, cx) } else { ab.rc.right = cx - sane_edge(cx - ab.rc.right, cx) }
        if left { ab.rc.right = ab.rc.left + strip } else { ab.rc.left = ab.rc.right - strip }
    } else if at_top() {
        ab.uEdge = ABE_TOP;
        ab.rc = RECT { left: 0, top: 0, right: cx, bottom: strip };
        SHAppBarMessage(ABM_QUERYPOS, &mut ab);
        ab.rc.top = sane_edge(ab.rc.top, cy);
        ab.rc.bottom = ab.rc.top + strip;
    } else {
        ab.uEdge = ABE_BOTTOM;
        ab.rc = RECT { left: 0, top: cy - strip, right: cx, bottom: cy };
        SHAppBarMessage(ABM_QUERYPOS, &mut ab);
        ab.rc.bottom = cy - sane_edge(cy - ab.rc.bottom, cy);
        ab.rc.top = ab.rc.bottom - strip;
    }
    SHAppBarMessage(ABM_SETPOS, &mut ab);
    // No explorer (rs-shell / rust-explorer): nobody handles appbars, so set the work area ourselves. Without it maximized
    // windows slide under the bar and, covering the whole monitor, count as "fullscreen" and hide the bar.
    // Also with Explorer: it does not always honour the appbar when its own taskbar is hidden (#89).
    let work = if vert() { if ab.uEdge == ABE_LEFT { RECT { left: ab.rc.right, top: 0, right: cx, bottom: cy } } else { RECT { left: 0, top: 0, right: ab.rc.left, bottom: cy } } } else if at_top() { RECT { left: 0, top: ab.rc.bottom, right: cx, bottom: cy } } else { RECT { left: 0, top: 0, right: cx, bottom: ab.rc.top } };
    BAR_WORK.set((work.left, work.top, work.right, work.bottom));
    set_work_area(work);
    let (x, w) = bar_x_w();
    // DWM's rounded corners are Windows 10's; on Windows 7 the pill's outline is the per-pixel alpha paint() writes.
    let corner: i32 = if dock() { 2 } else { 0 }; // DWMWA_WINDOW_CORNER_PREFERENCE: round / default
    let _ = DwmSetWindowAttribute(hwnd, 33, &corner as *const i32 as _, 4); // Windows 10 rounds too; harmless if it does
    // the dock's capsule outline comes from the per-pixel alpha paint() writes (a window region is a 1-bit mask and left a
    // staircase, #349); WM_NCHITTEST lets clicks through the transparent ends. DWM's own rounding is only for Windows 10.
    SetWindowRgn(hwnd, null_mut(), 1);
    // No Aero blur behind the dock. DWM blurs only under a window that is transparent by colour key, and the dock cannot
    // be: its icons, text and highlights need per-pixel alpha, so UpdateLayeredWindow would stop taking effect. What the
    // call did leave behind was its tint, in a region that went stale the moment the pill moved with the clock — a visible
    // seam across the glass. paint() frosts the desktop itself instead.
    if vert() {
        SetWindowPos(hwnd, HWND_TOPMOST, bar_x(), 0, bar_h(), cy, SWP_NOACTIVATE | SWP_NOZORDER);
    } else {
        // SWP_NOZORDER: the bar is topmost from its creation on. Raising it again here (this runs on every display change, which
        // a game switching into fullscreen causes) put it over the game and knocked that out of fullscreen, in a loop.
        SetWindowPos(hwnd, HWND_TOPMOST, x, bar_y(), w, win_h(), SWP_NOACTIVATE | SWP_NOZORDER);
    }
    InvalidateRect(hwnd, null(), 0);
    shadow_follow(hwnd);
    second::sync();
}

/// How far from its screen edge the bar may sit after ABM_QUERYPOS (room left for other appbars). Explorer sometimes answers
/// with a far-off edge (a stale or huge appbar entry), and the work area then shrank to half the screen (#106): past a
/// quarter of the screen, or off it, the bar goes back to the edge.
fn sane_edge(offset: i32, size: i32) -> i32 {
    if (0..=size / 4).contains(&offset) { offset } else { 0 }
}

unsafe fn set_work_area(mut want: RECT) {
    let mut mi: MONITORINFO = zeroed();
    mi.cbSize = size_of::<MONITORINFO>() as u32;
    GetMonitorInfoW(MonitorFromRect(&want, MONITOR_DEFAULTTONEAREST), &mut mi);
    let cur = mi.rcWork;
    if (cur.left, cur.top, cur.right, cur.bottom) != (want.left, want.top, want.right, want.bottom) {
        // SPIF_SENDCHANGE waits for every top-level window (took ~3 s, #94): set quietly and post the notice instead
        SystemParametersInfoW(SPI_SETWORKAREA, 0, &mut want as *mut _ as *mut _, 0);
        PostMessageW(HWND_BROADCAST, WM_SETTINGCHANGE, SPI_SETWORKAREA as usize, 0);
        EnumWindows(Some(fit_maximized), &want as *const RECT as isize);
    }
}

/// Explorer and display changes can reset the work area after the bar has already claimed its edge.
unsafe fn work_area_drifted() -> bool {
    let want = BAR_WORK.get();
    if want.0 < 0 { return false; }
    let mut current: RECT = zeroed();
    SystemParametersInfoW(SPI_GETWORKAREA, 0, &mut current as *mut _ as *mut _, 0) != 0
        && (current.left, current.top, current.right, current.bottom) != want
}

/// Explorer can insist on its own work area and answer every correction with another change: maximized windows then
/// resized without end (#312). Three corrections a minute, then Explorer's answer stays until the minute is over.
fn drift_gate((start, n): (u64, u32), now: u64) -> ((u64, u32), bool) {
    if n == 0 || now.saturating_sub(start) > 60_000 { ((now, 1), true) } else { ((start, n.min(3) + 1), n < 3) }
}

unsafe fn may_fix_drift() -> bool {
    thread_local! { static GATE: Cell<(u64, u32)> = const { Cell::new((0, 0)) }; }
    let (next, ok) = drift_gate(GATE.get(), now_ms());
    GATE.set(next);
    ok
}

/// A window that was already maximized keeps its old height when the work area shrinks: trim it (size only, no restore).
unsafe extern "system" fn fit_maximized(h: HWND, lp: isize) -> i32 {
    let want = &*(lp as *const RECT);
    // the work area belongs to one monitor: a window maximized on another one would be cut to a sliver
    if IsWindowVisible(h) == 0 || IsZoomed(h) == 0 || MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST) != MonitorFromRect(want, MONITOR_DEFAULTTONEAREST) {
        return 1;
    }
    let mut r: RECT = zeroed();
    GetWindowRect(h, &mut r);
    let f =GetSystemMetrics(SM_CXFRAME) + GetSystemMetrics(SM_CXPADDEDBORDER); // a maximized window overhangs by its border
    let n = RECT { left: r.left.max(want.left - f), top: r.top.max(want.top - f), right: r.right.min(want.right + f), bottom: r.bottom.min(want.bottom + f) };
    if (n.left, n.top, n.right, n.bottom) != (r.left, r.top, r.right, r.bottom) && n.right > n.left && n.bottom > n.top {
        SetWindowPos(h, null_mut(), n.left, n.top, n.right - n.left, n.bottom - n.top, SWP_NOZORDER | SWP_NOACTIVATE);
    }
    fit_normal(h);
    1
}

/// Shrink `n` (a restore rectangle) into `work`, keeping it as large as still fits. Returns true if it changed.
fn clamp_rect(n: &mut RECT, work: RECT) -> bool {
    let maxw = work.right - work.left;
    let maxh = work.bottom - work.top;
    let nw = (n.right - n.left).min(maxw);
    let nh = (n.bottom - n.top).min(maxh);
    let x = n.left.max(work.left).min(work.right - nw);
    let y = n.top.max(work.top).min(work.bottom - nh);
    if (n.left, n.top, n.right, n.bottom) == (x, y, x + nw, y + nh) {
        return false;
    }
    *n = RECT { left: x, top: y, right: x + nw, bottom: y + nh };
    true
}

/// `rcNormalPosition` is in workspace coordinates: shifted by what bars take on the top and left.
fn workspace(work: RECT, monitor: RECT) -> RECT {
    let (dx, dy) = (work.left - monitor.left, work.top - monitor.top);
    RECT { left: work.left - dx, top: work.top - dy, right: work.right - dx, bottom: work.bottom - dy }
}

/// A window maximized while the work area was the whole monitor keeps that size as its restore rectangle, so
/// restoring it later leaves it past the screen edge and under the bar (#268). Clamp a maximized window's normal
/// placement into its monitor's work area; the next restore then lands inside it. Only maximized windows: a
/// borderless fullscreen game or a window spanning monitors is not zoomed and is left alone.
unsafe fn fit_normal(w: HWND) {
    if IsWindowVisible(w) == 0 || IsIconic(w) != 0 || IsZoomed(w) == 0 || IsHungAppWindow(w) != 0 {
        return;
    }
    let mut mi: MONITORINFO = zeroed();
    mi.cbSize = size_of::<MONITORINFO>() as u32;
    if GetMonitorInfoW(MonitorFromWindow(w, MONITOR_DEFAULTTONEAREST), &mut mi) == 0 {
        return;
    }
    let mut wp: WINDOWPLACEMENT = zeroed();
    wp.length = size_of::<WINDOWPLACEMENT>() as u32;
    if GetWindowPlacement(w, &mut wp) == 0 {
        return;
    }
    if clamp_rect(&mut wp.rcNormalPosition, workspace(mi.rcWork, mi.rcMonitor)) {
        wp.showCmd = 8; // SW_SHOWNA: SW_SHOWMAXIMIZED would steal the focus
        wp.flags |= 4; // WPF_ASYNCWINDOWPLACEMENT: a busy app must not stall the bar
        let _ = SetWindowPlacement(w, &wp);
    }
}

/// A window restored from maximized keeps the maximized frame (the monitor plus its invisible resize border), which
/// leaves it past the screen edge and under the bar (#268); being restored, fit_normal no longer sees it. Shrink exactly
/// that shape to the work area: larger than the monitor on both axes but by no more than the border. A window spanning
/// monitors or one genuinely larger is much bigger and left alone.
unsafe fn fit_restored(w: HWND) {
    let framed = GetWindowLongW(w, GWL_STYLE) as u32 & (WS_CAPTION | WS_THICKFRAME) == WS_CAPTION | WS_THICKFRAME;
    if !framed || IsWindowVisible(w) == 0 || IsIconic(w) != 0 || IsZoomed(w) != 0 || IsHungAppWindow(w) != 0 {
        return;
    }
    let mut r: RECT = zeroed();
    if GetWindowRect(w, &mut r) == 0 {
        return;
    }
    let mut mi: MONITORINFO = zeroed();
    mi.cbSize = size_of::<MONITORINFO>() as u32;
    if GetMonitorInfoW(MonitorFromWindow(w, MONITOR_DEFAULTTONEAREST), &mut mi) == 0 {
        return;
    }
    let (ww, wh) = (r.right - r.left, r.bottom - r.top);
    let (mw, mh) = (mi.rcMonitor.right - mi.rcMonitor.left, mi.rcMonitor.bottom - mi.rcMonitor.top);
    if ww < mw + 8 || wh < mh + 8 || ww > mw + 32 || wh > mh + 32 {
        return;
    }
    let work = mi.rcWork;
    SetWindowPos(w, null_mut(), work.left, work.top, work.right - work.left, work.bottom - work.top, SWP_NOZORDER | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS);
}

// ---------- data: windows, pins, tray apps, volume, wifi, battery ----------

thread_local! {
    static EXE_CACHE: RefCell<HashMap<usize, (u32, String)>> = RefCell::new(HashMap::new()); // hwnd -> (pid, exe): refresh runs twice a second
}

unsafe fn exe_of(h: HWND) -> String {
    let mut pid = 0u32;
    GetWindowThreadProcessId(h, &mut pid);
    if let Some(e) = EXE_CACHE.with_borrow(|c| c.get(&(h as usize)).filter(|(p, e)| *p == pid && !e.is_empty()).map(|(_, e)| e.clone())) {
        return e;
    }
    let p = OpenProcess(0x1000, 0, pid); // PROCESS_QUERY_LIMITED_INFORMATION
    if p.is_null() {
        return String::new();
    }
    let (mut b, mut n) = ([0u16; 520], 520u32);
    let ok = QueryFullProcessImageNameW(p, 0, b.as_mut_ptr(), &mut n);
    CloseHandle(p);
    let exe = if ok == 0 { String::new() } else { String::from_utf16_lossy(&b[..n as usize]).to_lowercase() };
    EXE_CACHE.with_borrow_mut(|c| {
        if c.len() > 512 {
            c.clear(); // closed windows never leave on their own
        }
        c.insert(h as usize, (pid, exe.clone()));
    });
    exe
}

unsafe extern "system" fn collect(h: HWND, lp: LPARAM) -> i32 {
    let ex = GetWindowLongW(h, GWL_EXSTYLE) as u32;
    let mut cloaked = 0u32; // UWP windows that are suspended / on another desktop are visible but cloaked
    DwmGetWindowAttribute(h, 14, &mut cloaked as *mut _ as *mut _, 4);
    let mut cls = [0u16; 32];
    let n = GetClassNameW(h, cls.as_mut_ptr(), 32) as usize;
    let ours = String::from_utf16_lossy(&cls[..n]) == "topbar";
    let skipped = SKIP.with_borrow(|s| s.contains(&h));
    if IsWindowVisible(h) != 0 && GetWindow(h, GW_OWNER).is_null() && cloaked == 0 && !ours && GetWindowTextLengthW(h) > 0 && (ex & WS_EX_TOOLWINDOW == 0 || ex & WS_EX_APPWINDOW != 0) && !skipped {
        (*(lp as *mut Vec<HWND>)).push(h);
    }
    1
}

/// "%windir%\explorer.exe" -> "C:\Windows\explorer.exe" (unknown variables stay as they are).
/// A Run-box command ("cmd", "%appdata%", "control") as a real path the shell can draw an icon for: environment
/// variables expanded, a bare name looked up on PATH like Win+R does. Anything else comes back as it was.
unsafe fn resolve_cmd(s: &str) -> String {
    use windows_sys::Win32::Storage::FileSystem::SearchPathW;
    let e = expand_env(s);
    if e.contains(['\\', '/', ':']) {
        return e;
    }
    let mut b = [0u16; 520];
    let n = SearchPathW(null(), wide(&e).as_ptr(), wide(".exe").as_ptr(), b.len() as u32, b.as_mut_ptr(), null_mut()) as usize;
    if n > 0 && n < b.len() { String::from_utf16_lossy(&b[..n]) } else { e }
}

fn expand_env(s: &str) -> String {
    let parts: Vec<&str> = s.split('%').collect();
    let mut out = String::new();
    for (i, p) in parts.iter().enumerate() {
        match std::env::var(p) {
            // odd pieces sit between two '%': a variable name
            Ok(v) if i % 2 == 1 && i + 1 < parts.len() => out.push_str(&v),
            _ if i % 2 == 1 && i + 1 < parts.len() => out.push_str(&format!("%{p}%")),
            _ if i % 2 == 1 => out.push_str(&format!("%{p}")), // a lone '%' with nothing to close it
            _ => out.push_str(p),
        }
    }
    out
}

/// Target exe of a shortcut (lower-case), "" if it has none (e.g. Store apps).
unsafe fn lnk_target(lnk: &[u16]) -> String {
    (|| -> Option<String> {
        let sl: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        sl.cast::<IPersistFile>().ok()?.Load(PCWSTR(lnk.as_ptr()), STGM(0)).ok()?;
        let mut b = [0u16; 520];
        sl.GetPath(&mut b, null_mut(), 0).ok()?;
        let path = String::from_utf16_lossy(&b[..b.iter().position(|&c| c == 0)?]);
        if !path.is_empty() {
            return Some(path.to_lowercase());
        }
        // shell links without a file target (the File Explorer pin) usually take their icon from the app's exe:
        // "%windir%\explorer.exe,0" -> match the app's windows by that exe
        let mut idx = 0;
        sl.GetIconLocation(&mut b, &mut idx).ok()?;
        let icon = String::from_utf16_lossy(&b[..b.iter().position(|&c| c == 0)?]);
        let icon = expand_env(&icon).to_lowercase();
        icon.ends_with(".exe").then_some(icon)
    })()
    .unwrap_or_default()
}

/// The target's own icon: SHGetFileInfo on the .lnk adds the shortcut arrow, so that is only the fallback.
unsafe fn lnk_icon(lnk: &[u16], target: &str) -> HICON {
    let ic = item_icon(&resolve_cmd(&wstr_of(lnk)), icon_px());
    if !ic.is_null() {
        return ic;
    }
    let mut icon: HICON = null_mut();
    if !target.is_empty() {
        ExtractIconExW(wide(target).as_ptr(), 0, null_mut(), &mut icon, 1);
    }
    if icon.is_null() {
        let mut sfi: SHFILEINFOW = zeroed();
        SHGetFileInfoW(lnk.as_ptr(), 0, &mut sfi, size_of::<SHFILEINFOW>() as u32, SHGFI_ICON | SHGFI_SMALLICON);
        icon = sfi.hIcon;
    }
    icon
}

/// Size app icons are drawn at. Icons are loaded at exactly this size:
/// a 32 px icon stretched by DrawIconEx comes out jagged.
fn icon_px() -> i32 {
    if dock() { sc(48) } else { icon_sc(24) }
}

/// Icon of a file, shortcut (its target's icon, no arrow) or shell item ("shell:AppsFolder\<app id>") rendered by the
/// shell at exactly `px` pixels, the way Explorer gets its icons. Null if the shell has none.
unsafe fn item_icon(path: &str, px: i32) -> HICON {
    use windows::Win32::{
        Foundation::SIZE,
        UI::Shell::{IShellItem, IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_ICONONLY},
    };
    let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(wide(path).as_ptr()), None) else { return null_mut() };
    let Ok(f) = item.cast::<IShellItemImageFactory>() else { return null_mut() };
    let Ok(bmp) = f.GetImage(SIZE { cx: px, cy: px }, SIIGBF_ICONONLY) else { return null_mut() };
    let color = bmp.0 as HBITMAP;
    let mask = CreateBitmap(px, px, 1, 1, null()); // ignored: the 32-bit colour bitmap carries the alpha
    let mut ii = ICONINFO { fIcon: 1, xHotspot: 0, yHotspot: 0, hbmMask: mask, hbmColor: color };
    let ic = CreateIconIndirect(&mut ii);
    DeleteObject(mask);
    DeleteObject(color);
    ic
}

thread_local! {
    static EXE_ICONS: RefCell<HashMap<String, HICON>> = RefCell::new(HashMap::new()); // crisp icons of running apps, by exe
}

/// Recreate cached app icons after the size changes so they remain crisp.
unsafe fn reload_icons() {
    PINS.with_borrow_mut(|pins| {
        for pin in pins.iter_mut() {
            let icon = lnk_icon(&pin.lnk, &pin.target);
            if !pin.icon.is_null() { DestroyIcon(pin.icon); }
            pin.icon = icon;
        }
    });
    EXE_ICONS.with_borrow_mut(|icons| {
        for icon in icons.values() {
            if !icon.is_null() { DestroyIcon(*icon); }
        }
        icons.clear();
    });
    refresh_buttons();
}

/// Icon of a running window for its bar button: its exe's icon at the exact size (cached), else what the window reports.
/// Apps run by a generic host (Store apps in ApplicationFrameHost, Java games in javaw, scripts in python...) would all
/// get the host's icon: those keep the window's own icon.
unsafe fn win_icon(w: HWND) -> HICON {
    let exe = exe_of(w);
    let own = |w| {
        let i = icon_of(w);
        if i.is_null() { LoadIconW(null_mut(), IDI_APPLICATION) } else { i } // never a blank button (#91)
    };
    if exe.is_empty() || is_host(&exe) {
        // a Store app lives in ApplicationFrameHost: the shell draws the icon of the app id of the frame's CoreWindow
        if exe.ends_with("applicationframehost.exe") {
            let ic = store_icon(w);
            if !ic.is_null() {
                return ic;
            }
        }
        return own(w);
    }
    let ic = EXE_ICONS.with_borrow_mut(|m| *m.entry(exe.clone()).or_insert_with(|| item_icon(&exe, icon_px())));
    if ic.is_null() { own(w) } else { ic }
}

fn is_host(exe: &str) -> bool {
    const HOSTS: [&str; 8] = ["applicationframehost.exe", "javaw.exe", "java.exe", "pythonw.exe", "python.exe", "mmc.exe", "rundll32.exe", "dllhost.exe"];
    HOSTS.iter().any(|h| exe.rsplit('\\').next() == Some(*h))
}

/// Icon of the Store app behind an ApplicationFrameHost window (cached by app id), null if it cannot be found.
/// Windows 7 has no Store apps and no GetApplicationUserModelId (Windows 8+).
#[cfg(target_vendor = "win7")]
unsafe fn store_icon(_frame: HWND) -> HICON {
    null_mut()
}

#[cfg(not(target_vendor = "win7"))]
unsafe fn store_icon(frame: HWND) -> HICON {
    use windows_sys::Win32::Storage::Packaging::Appx::GetApplicationUserModelId;
    let core = FindWindowExW(frame, null_mut(), wide("Windows.UI.Core.CoreWindow").as_ptr(), null());
    if core.is_null() {
        return null_mut();
    }
    let mut pid = 0u32;
    GetWindowThreadProcessId(core, &mut pid);
    let p = OpenProcess(windows_sys::Win32::System::Threading::PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
    if p.is_null() {
        return null_mut();
    }
    let mut buf = [0u16; 256];
    let mut len = buf.len() as u32;
    let ok = GetApplicationUserModelId(p, &mut len, buf.as_mut_ptr()) == 0;
    CloseHandle(p);
    if !ok {
        return null_mut();
    }
    let id = format!(r"shell:AppsFolder\{}", wstr_of(&buf));
    EXE_ICONS.with_borrow_mut(|m| *m.entry(id.clone()).or_insert_with(|| item_icon(&id, icon_px())))
}

/// "c:\program files\windowsapps\claude_5.1.0.0_x64__pzs8\app\claude.exe" -> ("claude_pzs8", "app\claude.exe"):
/// the package family (name + publisher id, the same across versions) and the path inside the package folder.
fn msix_family(target: &str) -> Option<(String, String)> {
    let l = target.to_lowercase();
    let (_, tail) = l.split_once(r"\windowsapps\")?;
    let (folder, rest) = tail.split_once('\\')?;
    let parts: Vec<&str> = folder.split('_').collect(); // name_version_arch_resourceid_publisherid
    (parts.len() == 5).then(|| (format!("{}_{}", parts[0], parts[4]), rest.to_string()))
}

/// A pin of a Store (MSIX) app points into its versioned package folder, which is gone after every app update
/// ("Windows cannot find ...\Claude_5.11492.5.0_x64__...\claude.exe"). Re-points the .lnk to the installed version.
/// Returns the new target (lower-case), None if the target exists or is not in a package.
/// Windows 7 has no MSIX packages (GetPackagesByPackageFamily is Windows 8+), so there is nothing to re-point.
#[cfg(target_vendor = "win7")]
unsafe fn fix_msix_pin(_lnk: &[u16], _target: &str) -> Option<String> {
    None
}

#[cfg(not(target_vendor = "win7"))]
unsafe fn fix_msix_pin(lnk: &[u16], target: &str) -> Option<String> {
    use windows_sys::Win32::Storage::Packaging::Appx::{GetPackagePathByFullName, GetPackagesByPackageFamily};
    if target.is_empty() || std::path::Path::new(target).exists() {
        return None;
    }
    let (family, rest) = msix_family(target)?;
    let fam = wide(&family);
    let (mut count, mut len) = (0u32, 0u32);
    GetPackagesByPackageFamily(fam.as_ptr(), &mut count, null_mut(), &mut len, null_mut()); // sizes only
    if count == 0 {
        return None; // the app was uninstalled
    }
    let (mut names, mut buf) = (vec![null_mut::<u16>(); count as usize], vec![0u16; len as usize]);
    if GetPackagesByPackageFamily(fam.as_ptr(), &mut count, names.as_mut_ptr(), &mut len, buf.as_mut_ptr()) != 0 {
        return None;
    }
    let mut path = [0u16; 520];
    let mut plen = path.len() as u32;
    if GetPackagePathByFullName(names[0], &mut plen, path.as_mut_ptr()) != 0 {
        return None;
    }
    let new = std::path::Path::new(&wstr_of(&path)).join(&rest);
    if !new.exists() {
        return None;
    }
    let new = new.to_string_lossy().to_lowercase();
    let sl: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
    let pf = sl.cast::<IPersistFile>().ok()?;
    pf.Load(PCWSTR(lnk.as_ptr()), STGM(0)).ok()?;
    sl.SetPath(PCWSTR(wide(&new).as_ptr())).ok()?;
    pf.Save(PCWSTR(lnk.as_ptr()), true).ok()?;
    Some(new)
}

fn pin_order_file() -> PathBuf {
    appdata_file("topbar-pin-order.txt")
}

/// The pins' current order, as the .lnk file names, one per line.
unsafe fn save_pin_order() {
    let text: String = PINS.with_borrow(|p| p.iter().map(|x| format!("{}
", std::path::Path::new(&wstr_of(&x.lnk)).file_name().unwrap_or_default().to_string_lossy())).collect());
    let _ = std::fs::write(pin_order_file(), text);
}

/// What makes two pins the same app: the target exe and its arguments, or the app id of a Store app (no file target).
/// ("", "") when neither is known.
unsafe fn pin_key(lnk: &[u16]) -> (String, String) {
    let target = lnk_target(lnk);
    if !target.is_empty() {
        return (target, lnk_args(lnk).to_lowercase());
    }
    let id = lnk_aumid(lnk).to_lowercase();
    (if id.is_empty() { id } else { format!("aumid:{id}") }, String::new())
}

/// The AppUserModelID a shortcut carries (Store and web app pins), "" if none.
unsafe fn lnk_aumid(lnk: &[u16]) -> String {
    use windows::{core::GUID, Win32::{Foundation::PROPERTYKEY, System::Com::StructuredStorage::PropVariantToStringAlloc, UI::Shell::PropertiesSystem::IPropertyStore}};
    // ole32's CoTaskMemFree: the `windows` crate binds it to combase.dll, absent on Windows 7
    use winrust_common::com::co_task_mem_free as CoTaskMemFree;
    (|| -> Option<String> {
        let sl: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        sl.cast::<IPersistFile>().ok()?.Load(PCWSTR(lnk.as_ptr()), STGM(0)).ok()?;
        let ps: IPropertyStore = sl.cast().ok()?;
        let key = PROPERTYKEY { fmtid: GUID::from_u128(0x9F4C2855_9F79_4B39_A8D0_E1D42DE1D5F3), pid: 5 }; // PKEY_AppUserModel_ID
        let v = ps.GetValue(&key).ok()?;
        let p = PropVariantToStringAlloc(&v).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const _));
        s
    })()
    .unwrap_or_default()
}

/// The AppUserModelID a window carries (Store apps, installed web apps), "" if none.
unsafe fn win_aumid(h: HWND) -> String {
    use windows::{core::GUID, Win32::{Foundation::{HWND as WHWND, PROPERTYKEY}, System::Com::StructuredStorage::PropVariantToStringAlloc, UI::Shell::PropertiesSystem::{IPropertyStore, SHGetPropertyStoreForWindow}}};
    // ole32's CoTaskMemFree: the `windows` crate binds it to combase.dll, absent on Windows 7
    use winrust_common::com::co_task_mem_free as CoTaskMemFree;
    (|| -> Option<String> {
        let ps: IPropertyStore = SHGetPropertyStoreForWindow(WHWND(h)).ok()?;
        let key = PROPERTYKEY { fmtid: GUID::from_u128(0x9F4C2855_9F79_4B39_A8D0_E1D42DE1D5F3), pid: 5 }; // PKEY_AppUserModel_ID
        let p = PropVariantToStringAlloc(&ps.GetValue(&key).ok()?).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const _));
        s
    })()
    .unwrap_or_default()
    .to_lowercase()
}

/// Taskbar pins the user removed from our bar: Windows still lists them in `FavoritesResolve`, they must not come back.
fn unpinned_file() -> PathBuf {
    appdata_file(r"topbar-taskband\unpinned.txt")
}

fn key_line(k: &(String, String)) -> String {
    format!("{}|{}", k.0, k.1)
}

/// Windows keeps every taskbar pin, in order, as serialized shortcuts in `Taskband\FavoritesResolve` (also those with no
/// .lnk in the TaskBar folder: Steam, Chrome app shortcuts, #93). Each one is written out as a .lnk of our own, named by
/// target and arguments so the name stays the same between runs. Returns (key = target + args, file) in the taskbar's order.
unsafe fn taskband_links() -> Vec<((String, String), PathBuf)> {
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_BINARY, RegGetValueW};
    let mut n = 0u32;
    let (key, val) = (wide(r"Software\Microsoft\Windows\CurrentVersion\Explorer\Taskband"), wide("FavoritesResolve"));
    if RegGetValueW(HKEY_CURRENT_USER, key.as_ptr(), val.as_ptr(), RRF_RT_REG_BINARY, null_mut(), null_mut(), &mut n) != 0 || n == 0 {
        return vec![];
    }
    let mut blob = vec![0u8; n as usize];
    if RegGetValueW(HKEY_CURRENT_USER, key.as_ptr(), val.as_ptr(), RRF_RT_REG_BINARY, null_mut(), blob.as_mut_ptr().cast(), &mut n) != 0 {
        return vec![];
    }
    // every entry starts with the ShellLink header (size 0x4C + the shell link CLSID)
    const HEAD: [u8; 20] = [0x4C, 0, 0, 0, 0x01, 0x14, 0x02, 0, 0, 0, 0, 0, 0xC0, 0, 0, 0, 0, 0, 0, 0x46];
    let starts: Vec<usize> = (0..blob.len().saturating_sub(HEAD.len())).filter(|&i| blob[i..i + HEAD.len()] == HEAD).collect();
    let dir = appdata_file("topbar-taskband");
    let _ = std::fs::create_dir_all(&dir);
    // copies from an earlier run: a pin removed in Windows since must not linger
    std::fs::read_dir(&dir).into_iter().flatten().flatten().filter(|e| e.path().extension().is_some_and(|x| x.eq_ignore_ascii_case("lnk"))).for_each(|e| {
        let _ = std::fs::remove_file(e.path());
    });
    let tmp = dir.join("tmp.lnk");
    let gone: Vec<String> = std::fs::read_to_string(unpinned_file()).unwrap_or_default().lines().map(str::to_string).collect();
    let mut out = vec![];
    for (k, &a) in starts.iter().enumerate() {
        let b = starts.get(k + 1).copied().unwrap_or(blob.len());
        if std::fs::write(&tmp, &blob[a..b]).is_err() {
            continue;
        }
        let key = pin_key(&wide(&tmp.to_string_lossy()));
        if key.0.is_empty() || gone.contains(&key_line(&key)) {
            continue;
        }
        // most entries point at a .lnk (the pin's own in the TaskBar folder, or one in ImplicitAppShortcuts for a browser
        // profile): that file is the pin; one whose file is gone (File Explorer replaced by rust-explorer) is no pin at all.
        // The unpinned list holds the resolved key (unpin() reads it from that same file), so it is checked after resolving.
        if key.0.ends_with(".lnk") {
            let real = PathBuf::from(&key.0);
            let rk = pin_key(&wide(&real.to_string_lossy()));
            if real.is_file() && !rk.0.is_empty() && !gone.contains(&key_line(&rk)) {
                out.push((rk, real));
            }
            continue;
        }
        // a readable, stable file name: the exe's name (or the app id's) plus a hash of the whole key
        let base = key.0.strip_prefix("aumid:").unwrap_or_else(|| std::path::Path::new(&key.0).file_stem().and_then(|s| s.to_str()).unwrap_or(""));
        let stem: String = base.chars().map(|c| if c.is_alphanumeric() || "._-".contains(c) { c } else { '_' }).take(40).collect();
        let h = key_line(&key).bytes().fold(5381u32, |h, c| h.wrapping_mul(33) ^ c as u32);
        let file = dir.join(format!("{stem}-{h:08x}.lnk"));
        if std::fs::copy(&tmp, &file).is_ok() {
            out.push((key, file));
        }
    }
    let _ = std::fs::remove_file(tmp);
    out
}

/// Pinned apps (the .lnk files Windows keeps for the taskbar) with their icons and target exe.
unsafe fn load_pins() {
    let Some(appdata) = std::env::var_os("APPDATA") else { return };
    let dir = PathBuf::from(appdata).join(r"Microsoft\Internet Explorer\Quick Launch\User Pinned\TaskBar");
    let mut files: Vec<_> = std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("lnk"))).collect();
    files.sort();
    files.sort_by_key(|f| std::cmp::Reverse(lnk_uses(f))); // most used first (stable: ties stay alphabetical)
    // the Windows taskbar's own order (#90) and the pins that have no file in the folder (#93)
    let fav = taskband_links();
    let key_of = |f: &PathBuf| pin_key(&wide(&f.to_string_lossy()));
    let mut keys: Vec<_> = files.iter().map(key_of).collect();
    for (k, f) in &fav {
        if !keys.contains(k) {
            keys.push(k.clone());
            files.push(f.clone());
        }
    }
    let at: HashMap<PathBuf, usize> = files.iter().cloned().zip(&keys).map(|(f, k)| (f, fav.iter().position(|(fk, _)| fk == k).unwrap_or(usize::MAX))).collect();
    files.sort_by_key(|f| at[f]); // stable: pins the taskbar does not list keep the most-used order, after the listed ones
    // an order the user set (Move left / right) wins; pins not in it keep the order above, after the listed ones
    let order: Vec<String> = std::fs::read_to_string(pin_order_file()).unwrap_or_default().lines().map(|l| l.to_lowercase()).collect();
    files.sort_by_key(|f| order.iter().position(|n| *n == f.file_name().unwrap_or_default().to_string_lossy().to_lowercase()).unwrap_or(usize::MAX));
    for f in files {
        let lnk = wide(&f.to_string_lossy());
        let target = lnk_target(&lnk);
        let target = fix_msix_pin(&lnk, &target).unwrap_or(target);
        let icon = lnk_icon(&lnk, &target);
        let args = lnk_args(&lnk);
        let aumid = lnk_aumid(&lnk).to_lowercase();
        PINS.with_borrow_mut(|p| p.push(Pin { lnk, target, args, aumid, icon }));
    }
    // once: a File Explorer button for the installed file manager (the marker keeps an unpinned one gone)
    let marker = appdata_file("topbar-explorer-pin.txt");
    let rx = std::env::var_os("ProgramFiles").map(|pf| PathBuf::from(pf).join(r"rust-explorer\rust-explorer.exe"));
    if let Some(rx) = rx.filter(|rx| rx.is_file() && !marker.exists()) {
        pin_exe(&rx.to_string_lossy(), "");
        let _ = std::fs::write(marker, "1");
    }
}

/// The exe the File Explorer pin stands for (lower-case): its icon location, "%windir%\explorer.exe".
fn file_explorer_exe() -> String {
    expand_env(r"%windir%\explorer.exe").to_lowercase()
}

/// The windows of WinRust's file manager belong to the File Explorer pin when there is one: that pin is what the user clicks
/// to open "Explorer" here, and only windows of explorer.exe matched it, so its button never showed them (a minimized
/// window looked gone and the click started a second one). Without such a pin they keep their own exe's button.
fn as_pinned_exe(exe: &str, explorer: &str, explorer_pinned: bool) -> String {
    if explorer_pinned && exe.ends_with(r"\rust-explorer\rust-explorer.exe") { explorer.to_string() } else { exe.to_string() }
}

/// `...\app-1.0.9001\discord.exe` without the version folder: Squirrel apps (Discord, Slack...) move on every update.
fn unversioned(exe: &str) -> String {
    exe.split('\\').filter(|p| !p.strip_prefix("app-").is_some_and(|v| v.starts_with(|c: char| c.is_ascii_digit()))).collect::<Vec<_>>().join(r"\")
}

/// A window of `exe` (with AppUserModelID `id`) belongs to a pin of another exe (#198): the same AppUserModelID, a pin of
/// Squirrel's launcher (`Update.exe --processStart App.exe`) or of an older version folder. All lower-case but `args`.
fn pin_of_other_exe(target: &str, args: &str, aumid: &str, exe: &str, id: &str) -> bool {
    if !aumid.is_empty() && aumid == id {
        return true;
    }
    let args = args.to_lowercase();
    if let (Some(dir), Some(at)) = (target.strip_suffix(r"\update.exe"), args.find("--processstart")) {
        let name = args[at + "--processstart".len()..].trim_start_matches(['=', ' ', '"']).split(['"', ' ']).next().unwrap_or("");
        return !name.is_empty() && exe.strip_prefix(dir).is_some_and(|r| r.starts_with('\\') && r.rsplit('\\').next() == Some(name));
    }
    !exe.is_empty() && unversioned(target) == unversioned(exe)
}

thread_local! {
    static PRIMARY_N: Cell<usize> = const { Cell::new(usize::MAX) };
}

fn refresh_buttons() {
    let mut wins: Vec<HWND> = Vec::new();
    unsafe { EnumWindows(Some(collect), &mut wins as *mut _ as LPARAM) };
    let mut btns = vec![Btn { pin: None, wins: vec![], icon: null_mut(), mon: 0 }];
    PINS.with_borrow(|pins| btns.extend((0..pins.len()).map(|i| Btn { pin: Some(i), wins: vec![], icon: null_mut(), mon: 0 })));
    let mut loose: Vec<HWND> = Vec::new();
    let explorer = file_explorer_exe();
    let explorer_pinned = PINS.with_borrow(|p| p.iter().any(|p| p.target == explorer));
    for w in wins {
        let exe = unsafe { exe_of(w) };
        let exe = as_pinned_exe(&exe, &explorer, explorer_pinned);
        // pins of one exe (two browser profiles, #132) tell their windows apart by AppUserModelID; a pin or window without one
        // takes any window of its exe
        let pin = PINS.with_borrow(|p| {
            let mine: Vec<usize> = (0..p.len()).filter(|&i| !p[i].target.is_empty() && p[i].target == exe).collect();
            let id = unsafe { win_meta(w).0 };
            if mine.is_empty() {
                return (0..p.len()).find(|&i| pin_of_other_exe(&p[i].target, &p[i].args, &p[i].aumid, &exe, &id));
            }
            mine.iter().copied().find(|&i| !id.is_empty() && p[i].aumid == id).or_else(|| mine.iter().copied().find(|&i| id.is_empty() || p[i].aumid.is_empty()))
        });
        match pin {
            Some(i) => btns[1 + i].wins.push(w),
            None => loose.push(w),
        }
    }
    // EnumWindows lists by z-order, so clicking a window would jump its button to the front: keep the order they first appeared in
    let mut keys: Vec<String> = vec![String::new(); btns.len()]; // keys[i] belongs to btns[i]; "" matches nothing
    ORDER.with_borrow_mut(|o| {
        o.retain(|w| loose.contains(w));
        o.extend(loose.iter().filter(|w| !o.contains(w)).copied().collect::<Vec<_>>());
        for &w in o.iter() {
            // windows of one app share a button (a click then offers the list); generic hosts (Store apps, java...) stay apart (#90)
            // the window's own AppUserModelID is part of the key: a web app installed from Brave runs as brave.exe too (#118, #117)
            let exe = unsafe { exe_of(w) };
            let key = format!("{exe}|{}", unsafe { win_meta(w).0 });
            let same = (!exe.is_empty() && !is_host(&exe)).then(|| keys.iter().position(|k| *k == key)).flatten();
            match same {
                Some(i) => btns[i].wins.push(w),
                None => {
                    btns.push(Btn { pin: None, wins: vec![w], icon: unsafe { win_meta(w).1 }, mon: 0 });
                    keys.push(key);
                }
            }
        }
    });
    let keys: Vec<DragButton> = btns.iter().skip(1).filter_map(key_for_button).collect();
    BUTTON_ORDER.with_borrow_mut(|order| {
        order.retain(|key| keys.contains(key));
        for key in &keys { if !order.contains(key) { order.push(key.clone()); } }
        btns[1..].sort_by_key(|b| key_for_button(b).and_then(|key| order.iter().position(|x| *x == key)).unwrap_or(usize::MAX));
    });
    let mut primary = btns.len();
    if opt(Opt::OwnMonitor) != 0 && second::enabled() {
        let of = |w: HWND| unsafe { MonitorFromWindow(w, MONITOR_DEFAULTTONEAREST) } as isize;
        let main = unsafe { MonitorFromWindow(BAR.load(Relaxed) as HWND, MONITOR_DEFAULTTOPRIMARY) } as isize;
        (btns, primary) = by_monitor(btns, main, of);
    }
    PRIMARY_N.set(primary);
    BTNS.set(btns);
}

/// One entry per button and monitor, so every index-based click, menu and preview sees only that bar's windows (#350).
/// The primary bar's entries come first (their number is returned); Start and pins stay on it even without windows.
fn by_monitor(btns: Vec<Btn>, main: isize, of: impl Fn(HWND) -> isize) -> (Vec<Btn>, usize) {
    let mut others: Vec<isize> = btns.iter().flat_map(|b| &b.wins).map(|&w| of(w)).filter(|&m| m != main).collect();
    others.sort();
    others.dedup();
    let (mut out, mut primary) = (Vec::new(), 0);
    for m in std::iter::once(main).chain(others) {
        for (i, b) in btns.iter().enumerate() {
            let wins: Vec<HWND> = b.wins.iter().copied().filter(|&w| of(w) == m).collect();
            // secondary bars draw Start and idle pins from the primary entries
            if !wins.is_empty() || (m == main && (i == 0 || b.pin.is_some())) {
                out.push(Btn { pin: b.pin, wins, icon: b.icon, mon: if m == main { 0 } else { m } });
            }
        }
        if m == main {
            primary = out.len();
        }
    }
    (out, primary)
}

/// How many of BTNS the primary bar shows.
fn primary_n() -> usize {
    PRIMARY_N.get().min(BTNS.with_borrow(|b| b.len()))
}

thread_local! {
    // hwnd -> (pid, when read, AppUserModelID, icon): the AUMID is a COM call and a host app's icon up to two 40 ms
    // WM_GETICON round trips, too much for every refresh; re-read after META_TTL (apps set both shortly after start)
    static META: RefCell<HashMap<usize, (u32, u64, String, HICON)>> = RefCell::new(HashMap::new());
}
const META_TTL: u64 = 4000;

unsafe fn win_meta(w: HWND) -> (String, HICON) {
    let mut pid = 0u32;
    GetWindowThreadProcessId(w, &mut pid);
    let now = now_ms();
    if let Some(v) = META.with_borrow(|m| m.get(&(w as usize)).filter(|e| e.0 == pid && now.saturating_sub(e.1) < META_TTL).map(|e| (e.2.clone(), e.3))) {
        return v;
    }
    let v = (win_aumid(w), win_icon(w));
    META.with_borrow_mut(|m| {
        if m.len() > 512 {
            m.clear(); // closed windows never leave on their own
        }
        m.insert(w as usize, (pid, now, v.0.clone(), v.1));
    });
    v
}

/// A minimized window that Windows left as a caption stub on the desktop (it sits at the bottom left with its restore /
/// maximize / close buttons) goes off screen, as explorer's taskbar would have done. Restoring it is unaffected.
unsafe fn hide_stub(w: HWND) {
    let mut r: RECT = zeroed();
    if IsIconic(w) != 0 && GetWindowRect(w, &mut r) != 0 && r.left > -30000 {
        SetWindowPos(w, null_mut(), -32000, -32000, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
    }
}

fn refresh() {
    refresh_windows();
    refresh_status();
}

/// The buttons: on window events (win_event) and every few seconds as a safety net.
fn refresh_windows() {
    refresh_buttons();
    BTNS.with_borrow(|b| b.iter().flat_map(|b| &b.wins).for_each(|&w| unsafe { hide_stub(w); fit_normal(w); fit_restored(w) }));
}

/// Everything polled once a second: battery, volume, wifi, explorer, dead tray icons.
fn refresh_status() {
    let n = TICK.get();
    TICK.set(n + 1);
    unsafe {
        let mut p: SYSTEM_POWER_STATUS = zeroed();
        let ok = GetSystemPowerStatus(&mut p) != 0 && p.BatteryFlag & 128 == 0 && p.BatteryLifePercent <= 100;
        BAT.set(if ok { (p.BatteryLifePercent as i32, p.ACLineStatus == 1) } else { (-1, false) });
        read_volume();
        let up = !find_other("Shell_TrayWnd").is_null();
        if EXPLORER_UP.swap(up, Relaxed) && !up {
            place(BAR.load(Relaxed) as HWND); // Explorer (started for Settings) is gone and took the reserved strip with it
            // icons that apps put into Explorer's (hidden) tray went with it: ask every app to register again, now with us.
            // The empty-tray check below misses this when some icons already reached the bar.
            announce();
        }
        if !up && n % 4 == 1 && opt(Opt::NoToasts) == 0 {
            notif::poll(); // Explorer shows the pop-ups itself when it is there (#223)
        }
        if TAPPS.with_borrow(|t| t.is_empty()) && n % 4 == 2 {
            announce(); // no icons yet (apps started before us, or explorer restarted): ask them to register again
        }
        if n % 3 == 0 {
            read_wifi();
        }
        // WeChat keeps its unread count to itself (unread.rs): its tray icon carries no signal at all, so the icon's
        // light follows the probe instead. Every other app is free to blink its icon; that one only glows.
        let wc = unread::alert();
        let changed = TAPPS.with_borrow_mut(|t| {
            let mut changed = false;
            for x in t.iter_mut().filter(|x| x.key == "wechat.exe") {
                if x.alert != wc {
                    x.alert = wc;
                    changed = true;
                }
            }
            changed
        });
        if changed {
            let bar = BAR.load(Relaxed) as HWND;
            if !bar.is_null() {
                InvalidateRect(bar, null(), 0);
            }
        }
    }
    unsafe {
        // icons of apps that died without NIM_DELETE
        TAPPS.with_borrow_mut(|t| {
            t.retain(|x| {
                let alive = IsWindow(x.hwnd) != 0;
                if !alive {
                    DestroyIcon(x.icon);
                }
                alive
            })
        });
        // explorer re-raises its own Shell_TrayWnd now and then; ours must stay in front so apps keep finding it first
        SetWindowPos(HOST.get(), HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
    }
}

// ---------- layout / hit-testing ----------

// ---------- the touch keyboard (#195): one small pill between the system group and the clock ----------

/// The buttons of the pill; none when the touch keyboard is switched off, and the pill takes no room then.
fn pill_keys() -> &'static [i32] {
    if opt(Opt::Keyboard) != 0 { &[KEYB] } else { &[] }
}

/// Windows' own startup options (#270): Safe Mode (three kinds) and "disable driver signature enforcement" for one boot,
/// so nothing in the boot configuration has to be changed and put back. Right click on the Power tile in Start.
pub(crate) unsafe fn restart_menu(x: i32) {
    let items = vec![
        fly::MItem::new(t!("Особые варианты загрузки", "Advanced startup", ja: "起動オプション", pt: "Inicialização avançada", zh: "高级启动")),
        fly::MItem::new(t!("Настройки UEFI (BIOS)", "UEFI (BIOS) settings", ja: "UEFI (BIOS) 設定", pt: "Configurações UEFI (BIOS)", zh: "UEFI (BIOS) 设置")),
    ];
    let sub = t!("Безопасный режим, отключение проверки драйверов", "Safe Mode, driver signature off", ja: "セーフ モード、ドライバー署名の無効化", pt: "Modo de segurança, assinatura de drivers", zh: "安全模式、禁用驱动签名");
    fly::menu(x, Some((null_mut(), "\u{E777}", t!("Перезагрузить в…", "Restart to…", ja: "再起動先…", pt: "Reiniciar em…", zh: "重启到…").to_string(), sub.to_string())), items, |i| {
        let args: &[&str] = if i == 0 { &["/r", "/o", "/t", "0"] } else { &["/r", "/fw", "/t", "0"] };
        let ok = Command::new("shutdown.exe").args(args).creation_flags(NO_WINDOW).status().is_ok_and(|s| s.success());
        if !ok {
            let t = t!("Windows отказала в такой перезагрузке (нужны UEFI и права администратора)", "Windows refused this restart (it needs UEFI and administrator rights)", ja: "この再起動は拒否されました (UEFI と管理者権限が必要です)", pt: "O Windows recusou (precisa de UEFI e direitos de administrador)", zh: "Windows 拒绝了此重启（需要 UEFI 和管理员权限）");
            MessageBoxW(BAR.load(Relaxed) as HWND, wide(t).as_ptr(), wide("WinRust").as_ptr(), MB_ICONWARNING | MB_TOPMOST | MB_SETFOREGROUND);
        }
    });
}

/// "Close the bar" (#302): under rs-shell the bar came straight back, and without Explorer there was no taskbar to go back to.
pub(crate) fn close_bar() {
    thread::spawn(|| unsafe {
        use winrust_common::{launch, proc, settings};
        let with = |exe: &str, arg: &str| proc::pids(exe).into_iter().filter(|&p| proc::cmdline(p).is_some_and(|c| c.contains(arg))).collect::<Vec<_>>();
        with("rs-shell.exe", "--overlay").into_iter().for_each(proc::kill); // it restarts a missing bar
        if find_other("Shell_TrayWnd").is_null() {
            with("rust-explorer.exe", "--desktop").into_iter().for_each(proc::kill); // Explorer does not become the shell next to it
            settings::mark_autostart_done();
            if !(proc::elevated() && launch::program(r"C:\Windows\explorer.exe")) {
                let _ = proc::start_shell_explorer();
            }
            for _ in 0..100 {
                if !find_other("Shell_TrayWnd").is_null() {
                    break;
                }
                thread::sleep(std::time::Duration::from_millis(100));
            }
        }
        PostMessageW(BAR.load(Relaxed) as HWND, WM_CLOSE, 0, 0);
    });
}

/// Draws the pill's buttons; `cell(start, len)` is the button's rectangle along the bar.
unsafe fn paint_pill(dc: HDC, l: &Layout, hot: i32, f_glyph: HFONT, cell: impl Fn(i32, i32) -> RECT) {
    let keys = pill_keys();
    if keys.is_empty() {
        return; // no touch keyboard: the pill takes no room at all
    }
    let pill = cell(l.pill.0, l.pill.1 - l.pill.0);
    // the keys are elements of the row like the icons: they swell with the same lens, and the chip behind them follows
    let lens = lens_now();
    let win = GetSystemMetrics(SM_CXSCREEN); // the lens only exists on the dock, whose window starts at the screen's left
    let (px, pw) = lens_span(lens.as_ref(), pill.left, pill.right - pill.left, win);
    // a group of its own on the glass: a lift of the frost, which stays translucent (an opaque fill reads as a white block)
    fill(dc, RECT { left: px, top: pill.top, right: px + pw, bottom: pill.bottom }, if dock() { glass_boost(0.45) } else { mix(pal().bg, pal().hover, 0.6) }, sc(8));
    for (i, &k) in keys.iter().enumerate() {
        let rest = cell(l.pill.0 + i as i32 * sc(32), sc(32));
        let (x, w) = lens_span(lens.as_ref(), rest.left, rest.right - rest.left, win);
        glow(dc, k, hot == k, RECT { left: x, top: rest.top, right: x + w, bottom: rest.bottom }, mix(pal().bg, pal().hover, 0.6), mix(pal().hover, pal().accent, 0.35), sc(8));
        lens_label(dc, "\u{E765}", rest, pal().text, lens.as_ref(), f_glyph);
    }
}

/// What sits in slot `i` of the row: Start is its first slot, unless Start is pinned to the screen corner and the row
/// starts at the first app button.
fn slot_key(i: i32, corner: bool) -> i32 {
    if corner { i + 1 } else { i }
}

struct Layout {
    start_x: i32, // Start (Windows) button: far left corner when start_left is on, or in the main group
    x0: i32,      // first slot of the main group: Start (unless start_left) and the app buttons
    bw: i32,
    gap: i32,
    pill: (i32, i32), // the touch keyboard's pill, between the system group and the clock
    apps: (i32, i32),
    sys: (i32, i32),
    wid: (i32, i32), // the mods' widgets, between the tray icons and the system group
    clock: (i32, i32),
}

impl Layout {
    /// The button drawn at `x` along the row (0 = Start), for a click on a lifted icon.
    fn btn_slot(&self, x: i32) -> i32 {
        let (d, i) = (x - self.x0, (x - self.x0) / (self.bw + self.gap));
        if d >= 0 && d % (self.bw + self.gap) < self.bw { slot_key(i, i18n::style::start_left()) } else { NONE }
    }

    fn btn_pos(&self, i: i32) -> i32 {
        if i == 0 {
            self.start_x
        } else {
            self.x0 + (i - i32::from(i18n::style::start_left())) * (self.bw + self.gap)
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
enum DragButton { Pin(Vec<u16>), Window(isize) }
struct ButtonDrag { button: DragButton, start_x: i32, start_y: i32, moved: bool }
thread_local! { static BUTTON_DRAG: RefCell<Option<ButtonDrag>> = const { RefCell::new(None) }; }

fn move_item<T>(items: &mut Vec<T>, from: usize, to: usize) -> bool {
    if from >= items.len() || to >= items.len() || from == to { return false; }
    let item = items.remove(from);
    items.insert(to, item);
    true
}

fn button_key(index: i32) -> Option<DragButton> {
    if index < 1 { return None; }
    BTNS.with_borrow(|b| b.get(index as usize).and_then(key_for_button))
}

fn key_for_button(button: &Btn) -> Option<DragButton> {
    match button.pin {
        Some(i) => PINS.with_borrow(|pins| pins.get(i).map(|p| DragButton::Pin(p.lnk.clone()))),
        None => button.wins.first().map(|w| DragButton::Window(*w as isize)),
    }
}

fn save_button_order() {
    BUTTON_ORDER.with_borrow(|order| {
        let pins = order.iter().filter_map(|key| match key { DragButton::Pin(path) => Some(std::path::Path::new(&wstr_of(path)).file_name().unwrap_or_default().to_string_lossy().into_owned()), _ => None }).collect::<Vec<_>>().join("\n");
        let _ = std::fs::write(appdata_file("topbar-pin-order.txt"), pins);
    });
}

fn reorder_buttons(from: DragButton, to: DragButton) {
    let changed = BUTTON_ORDER.with_borrow_mut(|order| {
        if let (Some(from), Some(to)) = (order.iter().position(|x| *x == from), order.iter().position(|x| *x == to)) {
            move_item(order, from, to)
        } else {
            false
        }
    });
    if changed {
        let pins: Vec<Vec<u16>> = BUTTON_ORDER.with_borrow(|order| order.iter().filter_map(|key| match key { DragButton::Pin(path) => Some(path.clone()), _ => None }).collect());
        PINS.with_borrow_mut(|items| items.sort_by_key(|item| pins.iter().position(|p| *p == item.lnk).unwrap_or(usize::MAX)));
        refresh_buttons();
    }
}

unsafe fn drag_target(hwnd: HWND, x: i32, y: i32) -> Option<DragButton> {
    let mut rect: RECT = zeroed();
    GetClientRect(hwnd, &mut rect);
    let (axis, length) = if vert() { (y, rect.bottom) } else { (x, rect.right) };
    let layout = layout(length);
    let count = primary_n() as i32;
    // the same slots as Layout::btn_pos: slot 0 is Start unless it is pinned to the corner
    let shift = i32::from(i18n::style::start_left());
    drag_slot(axis, layout.x0, layout.bw, layout.gap, count, layout.apps.0, shift).and_then(button_key)
}

/// The button under `axis`: button i sits in slot i - `shift` from x0 (Layout::btn_pos); Start (0) is never a target.
fn drag_slot(axis: i32, x0: i32, bw: i32, gap: i32, count: i32, apps_left: i32, shift: i32) -> Option<i32> {
    if count <= 1 || bw <= 0 || gap < 0 || axis < x0 || axis >= apps_left { return None; }
    Some(((axis - x0 + gap / 2) / (bw + gap) + shift).clamp(1, count - 1))
}

fn layout(w: i32) -> Layout {
    let gap = sc(4);
    let sl = i18n::style::start_left();
    let total_n = primary_n() as i32;
    let group_n = total_n - i32::from(sl);
    // the tray, clock, the pill and widgets all live at the right end of the bar (or right after the buttons in the dock)
    let right_w = sc(6) + clock_w() + sc(4) + sc(32) * pill_keys().len() as i32 + sc(4) + sys_w() + widgets::width() + tray_pitch() * tray_count() as i32;
    let d = [-6, 0, 8][i18n::style::bar_size() as usize % 3];
    let bw_cap = if dock() { sc(58) } else { sc(44 + d) };
    let bw = if dock() {
        // fit the buttons and the whole tray into the pill, shrinking the slots only when it runs out of room
        (((w - sc(28) - right_w - sc(12)) / total_n.max(1)) - gap).clamp(sc(34), bw_cap)
    } else {
        let margin = right_w + sc(8);
        (((w - 2 * margin + gap) / total_n.max(1)) - gap).clamp(sc(16), bw_cap)
    };
    let group_w = group_n * (bw + gap) - gap;
    let margin = if dock() {
        ((w - group_w - sc(12) - right_w) / 2).max(sc(10))
    } else {
        right_w + sc(8)
    };
    // ...but never so far right that the windows' buttons run into the tray: then the whole row shifts left
    let right_limit = w - margin - group_w;
    let centered = (w - group_w) / 2;
    let x0 = if dock() { margin } else { if i18n::style::align_left() { 0 } else { centered }.min(right_limit).max(0) };
    let start_x = if sl { 0 } else { x0 };
    // in the dock the tray follows the last button; on the full bar it hugs the screen edge
    let ww = if dock() { x0 + group_w + sc(12) + right_w } else { w };
    let clock = (ww - sc(6) - clock_w(), ww - sc(6));
    let pill = (clock.0 - sc(4) - sc(32) * pill_keys().len() as i32, clock.0 - sc(4));
    let sys = (pill.0 - sc(4) - sys_w(), pill.0 - sc(4));
    let wid = (sys.0 - widgets::width(), sys.0);
    let apps = (wid.0 - tray_pitch() * tray_count() as i32, wid.0);
    Layout { start_x, x0, bw, gap, pill, apps, sys, wid, clock }
}

unsafe fn hit(hwnd: HWND, x: i32, y: i32) -> i32 {
    let mut r: RECT = zeroed();
    GetClientRect(hwnd, &mut r);
    // a side bar runs the same layout along its height
    let (mut x, l) = if vert() { (y, layout(r.bottom)) } else { (x, layout(r.right)) };
    if dock() {
        // under the pointer the row is magnified: ask where that column comes from
        if let Some(lens) = lens_now() {
            x = lens.src_of(x as f32) as i32;
        }
    }
    let sl = i18n::style::start_left();
    if sl && x < l.start_x + l.bw {
        return 0; // Start reaches all the way to the screen corner
    }
    if x >= l.clock.1 {
        return SHOWDESK;
    }
    if x >= l.clock.0 {
        return CLOCK;
    }
    if x >= l.pill.0 {
        return pill_keys().get(((x - l.pill.0) / sc(32)) as usize).copied().unwrap_or(NONE);
    }
    if x >= l.sys.0 {
        let d = x - l.sys.0;
        let (lw, ww) = (rs(SYS_LANG), wifi_w());
        return if d < lw { LANG } else if d < lw + ww { WIFI_I } else if d < lw + ww + rs(SYS_VOL) { VOL_I } else if BAT.get().0 >= 0 { BAT_I } else { NONE };
    }
    if x >= l.wid.0 {
        return NONE; // a widget is text only
    }
    if x >= l.apps.0 {
        return TAPP + (x - l.apps.0) / tray_pitch();
    }
    let n = primary_n() as i32 - i32::from(sl);
    let (d, i) = (x - l.x0, (x - l.x0) / (l.bw + l.gap));
    if d < 0 || d % (l.bw + l.gap) >= l.bw || i >= n { NONE } else { slot_key(i, sl) }
}

// ---------- animation ----------

fn mix(a: u32, b: u32, t: f32) -> u32 {
    let ch = |s: u32| {
        let (x, y) = (((a >> s) & 255) as f32, ((b >> s) & 255) as f32);
        (x + (y - x) * t) as u32
    };
    ch(0) | ch(8) << 8 | ch(16) << 16
}

fn ease(t: f32) -> f32 {
    t * t * (3.0 - 2.0 * t)
}

unsafe fn now_ms() -> u64 {
    GetTickCount64()
}

/// Eased 0..1 hover value of one element: glides toward `on` (1) / off (0) instead of jumping. Sets BUSY while it moves,
/// the painter then schedules another frame.
unsafe fn hv(key: i32, on: bool) -> f32 {
    let now = now_ms();
    let target = if on { 1.0 } else { 0.0 };
    let v = HV.with_borrow_mut(|m| {
        let e = m.entry(key).or_insert((0.0, now));
        let dt = now.saturating_sub(e.1).min(50) as f32; // a long pause must not make the first frame jump
        e.1 = now;
        e.0 = if e.0 < target { (e.0 + dt / 130.0).min(target) } else { (e.0 - dt / 180.0).max(target) };
        e.0
    });
    if v != target {
        BUSY.set(true);
    }
    ease(v)
}

/// Rounded highlight that fades in and out; `from` is the colour it sits on. A click also flashes it in the accent colour.
unsafe fn glow(dc: HDC, key: i32, on: bool, r: RECT, from: u32, to: u32, rad: i32) {
    let t = hv(key, on);
    let p = press_t(key);
    if t > 0.01 || p > 0.0 {
        let c = if dock() { glass_boost(t) } else { mix(from, to, t) };
        fill(dc, r, mix(c, pal().accent, 0.5 * p), rad);
    }
}

thread_local! {
    static PRESS: Cell<(i32, u64)> = const { Cell::new((i32::MIN, 0)) }; // last clicked element and when
    static SEEN: RefCell<HashMap<isize, u64>> = RefCell::new(HashMap::new()); // when each taskbar button first showed
}

/// Marks `key` as just clicked / dropped on: its highlight flashes and its icon squeezes for a moment.
unsafe fn press(key: i32) {
    PRESS.set((key, now_ms()));
}

/// 1.0 right after the click, easing to 0 over 320 ms (keeps the painter running meanwhile).
unsafe fn press_t(key: i32) -> f32 {
    let (k, t0) = PRESS.get();
    let t = now_ms().saturating_sub(t0) as f32 / 320.0;
    if k != key || t >= 1.0 {
        return 0.0;
    }
    BUSY.set(true);
    (1.0 - t) * (1.0 - t)
}

/// 0..1 over 260 ms after a taskbar button first appears: new windows pop in instead of snapping into place.
/// The summoned pill is opening or folding right now. Its icons are cut at the sheet's edge meanwhile, so their pop-in
/// waits for the end: otherwise the appear animation asks for two more repaints of the whole bar every single frame.
fn unfolding() -> bool {
    middle() && sheet() < 1.0
}

unsafe fn appear(key: isize) -> f32 {
    let now = now_ms();
    let t0 = SEEN.with_borrow_mut(|m| {
        if m.len() > 512 {
            m.clear(); // shortcut: closed windows are never pruned one by one; a clear only replays the pop-in
        }
        *m.entry(key).or_insert(now)
    });
    let t = now.saturating_sub(t0) as f32 / 260.0;
    if t >= 1.0 {
        return 1.0;
    }
    BUSY.set(true);
    ease(t)
}

/// How far the bar sits below its place: it rises in at start and drops out of the way (and back) when a fullscreen
/// window takes the screen. The summoned middle bar does not travel at all: it opens out of the middle of the screen as a
/// sheet (see `sheet()`).
unsafe fn bar_off() -> i32 {
    if middle() {
        return 0;
    }
    ((1.0 - ease(BAR_P.get())) * (win_h() + dock_gap()) as f32) as i32
}

/// How far the summoned middle pill has opened out of the middle of the screen: 0 = a hairline at the centre, 1 = its
/// full width. It unfolds sideways (and fades a little) like a thin sheet pulled out of a slot, and folds back into it.
/// Every other position is there all at once.
fn sheet() -> f32 {
    if !middle() {
        return 1.0;
    }
    // TOPBAR_SHEET=0.35: hold the sheet at a fixed opening, for trying the unfold out without a screencast
    static HELD: std::sync::OnceLock<Option<f32>> = std::sync::OnceLock::new();
    if let Some(k) = *HELD.get_or_init(|| std::env::var("TOPBAR_SHEET").ok().and_then(|v| v.parse::<f32>().ok()).map(|v| v.clamp(0.0, 1.0))) {
        return k;
    }
    ease(BAR_P.get()).clamp(0.0, 1.0)
}

unsafe fn bar_anim(hwnd: HWND) {
    BAR_T.set(now_ms());
    SetTimer(hwnd, 5, 15, None);
}

unsafe fn bar_step(hwnd: HWND) {
    // hides for a fullscreen game or video, and with "auto-hide" on while the pointer is away (never otherwise: not over the desktop, not in any style)
    // the summoned middle bar is there only while summoned; auto-hide is the edge bars' business
    let away = if middle() { !summoned() } else { i18n::style::autohide() && DESK_HIDE.load(Relaxed) };
    let target = if FULLSCREEN.load(Relaxed) || away { 0.0 } else { 1.0 };
    let now = now_ms();
    let dt = now.saturating_sub(BAR_T.replace(now)).min(50) as f32;
    let p = BAR_P.get();
    // the summoned pill unfolds and folds slowly enough to read as a sheet of paper; a bar on an edge snaps out of the way
    let out = if middle() { 340.0 } else { 240.0 };
    let p_old = p;
    let p = if p < target { (p + dt / 420.0).min(target) } else { (p - dt / out).max(target) };
    BAR_P.set(p);
    if p != p_old && middle() {
        // the sheet opens and folds in its own pixels: the window itself never moves, so nothing else would ask for a
        // redraw and the animation would sit frozen until some other animation happened to repaint the bar
        InvalidateRect(hwnd, null(), 0);
    }
    let shown = p > 0.0 && IsWindowVisible(hwnd) == 0;
    if shown {
        ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    }
    // on top of the other topmost windows only when it comes back; sliding away must not raise it over a fullscreen game.
    // The summoned pill never moves, and SetWindowPos would invalidate it: it only needs the raise when it shows.
    if shown || !middle() {
        let (px, py) = bar_pos();
        SetWindowPos(hwnd, HWND_TOPMOST, px, py, 0, 0, SWP_NOSIZE | SWP_NOACTIVATE | if shown { 0 } else { SWP_NOZORDER });
    }
    if p == target {
        KillTimer(hwnd, 5);
        if p == 0.0 {
            ShowWindow(hwnd, SW_HIDE); // not just moved away: a hidden bar cannot cover a game
        }
    }
    shadow_follow(hwnd); // the halo moves, hides and re-sizes with the pill (after the bar's own show/hide)
}

// ---------- the summoned middle bar ----------

thread_local! {
    static FG_AT_SUMMON: Cell<isize> = const { Cell::new(0) }; // the window in front when it was summoned: another one puts it away
    static PRESS_DOWN: Cell<bool> = const { Cell::new(false) }; // the left button, as the 40 ms watch last saw it
}

/// The middle bar is not resident: a double Ctrl brings it up, and a second double Ctrl (or Esc, a click elsewhere,
/// another window in front) puts it away. Nothing is drawn over the screen while it is away.
unsafe fn summon_toggle(hwnd: HWND) {
    if !middle() || FULLSCREEN.load(Relaxed) {
        return;
    }
    if summoned() {
        put_away(hwnd);
        return;
    }
    SUMMONED.store(true, Relaxed);
    FG_AT_SUMMON.set(GetForegroundWindow() as isize);
    PRESS_DOWN.set(GetAsyncKeyState(VK_LBUTTON as i32) < 0);
    ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    bar_anim(hwnd);
    SetTimer(hwnd, 8, 40, None); // while it is up, a click elsewhere or another window in front is noticed
}

/// Puts the summoned middle bar away: the sheet folds back into the middle of the screen and is gone.
unsafe fn put_away(hwnd: HWND) {
    if !SUMMONED.swap(false, Relaxed) {
        return;
    }
    KillTimer(hwnd, 8);
    fly::close_now();
    hide_tip(hwnd);
    thumbs::hide_preview();
    bar_anim(hwnd);
}

/// Is the pointer over the pill? The window spans the whole screen width; only the glass in the middle is the bar.
unsafe fn over_pill() -> bool {
    let mut pt = POINT { x: 0, y: 0 };
    GetCursorPos(&mut pt);
    let (x, w) = bar_x_w();
    let (pl, pr) = pill_span(w);
    let top = bar_top();
    pt.x >= x + pl && pt.x < x + pr && pt.y >= top - dock_lift() && pt.y < top + bar_h() + sc(4)
}

/// The pointer is over one of the bar's own popups: the live window previews, the folder HUD, a tip. A press there is
/// the bar's own business - the middle pill must not fold away from under the pointer that is using it.
unsafe fn over_own_popup() -> bool {
    let mut pt = POINT { x: 0, y: 0 };
    GetCursorPos(&mut pt);
    [thumbs::PVWND.get(), fan::window(), TIPWND.get()].iter().any(|&h| {
        if h.is_null() || IsWindowVisible(h) == 0 {
            return false;
        }
        let mut r: RECT = zeroed();
        GetWindowRect(h, &mut r) != 0 && pt.x >= r.left && pt.x < r.right && pt.y >= r.top && pt.y < r.bottom
    })
}

/// The window in front is neither ours nor a panel that belongs to the bar (the settings window, the search card).
unsafe fn foreign_foreground(fg: HWND) -> bool {
    if fg.is_null() {
        return false;
    }
    let mut pid = 0u32;
    GetWindowThreadProcessId(fg, &mut pid);
    if pid == std::process::id() {
        return false;
    }
    let mut cls = [0u16; 64];
    let n = GetClassNameW(fg, cls.as_mut_ptr(), 64).max(0) as usize;
    !matches!(String::from_utf16_lossy(&cls[..n]).as_str(), "WinRustBarSettings" | "rs_launcher")
}

/// The 40 ms watch of a summoned pill: another window coming to the front, or a press that lands outside the glass,
/// puts it away. Its own panels are not "elsewhere".
unsafe fn summon_watch(hwnd: HWND) {
    if !summoned() {
        KillTimer(hwnd, 8);
        return;
    }
    if fly::any_open() || tray_in_use() {
        return;
    }
    let fg = GetForegroundWindow();
    if foreign_foreground(fg) && fg as isize != FG_AT_SUMMON.get() {
        put_away(hwnd); // another window came to the front: the bar is done here
        return;
    }
    let down = GetAsyncKeyState(VK_LBUTTON as i32) < 0;
    if !down {
        PRESS_DOWN.set(false);
    } else if !PRESS_DOWN.replace(true) && !over_pill() && !over_own_popup() {
        put_away(hwnd); // a press outside the glass and the bar's own popups belongs to whatever is behind it
    }
}

// ---------- the dock's shadow ----------

const SHADOW_M: i32 = 14; // logical margin around the pill that holds the halo
const SHADOW_A: f32 = 0.17; // its alpha right at the pill's outline; it fades out from there

thread_local! {
    static SHADOW: Cell<HWND> = const { Cell::new(null_mut()) };
    static SHADOW_DRAWN: Cell<(i32, i32, i32)> = const { Cell::new((0, 0, 0)) }; // size and margin the halo was drawn for
}

unsafe extern "system" fn shadow_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_PAINT {
        // the content comes from UpdateLayeredWindow, never from GDI: just close the paint cycle
        let mut ps: PAINTSTRUCT = zeroed();
        BeginPaint(hwnd, &mut ps);
        EndPaint(hwnd, &ps);
        return 0;
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}

/// A soft halo under the floating pill, in a window of its own: the bar's own pixels cannot leave its rounded region, and a
/// drop shadow is what tells the eye the glass floats above the desktop instead of being painted on it.
/// Takes the halo off the screen. Every way out of `shadow_follow` that is not a drawn pill comes through here: the
/// window is a layered one of its own, so whatever it last drew stays on the desktop until it is hidden.
unsafe fn shadow_off(sh: HWND) {
    if !sh.is_null() && IsWindowVisible(sh) != 0 {
        ShowWindow(sh, SW_HIDE);
    }
}

unsafe fn shadow_follow(bar: HWND) {
    shadow_follow_span(bar, None);
}

unsafe fn shadow_follow_span(bar: HWND, span: Option<(i32, i32)>) {
    if !dock() {
        shadow_off(SHADOW.get()); // a side bar or a bar at the top has no halo: hide the one the dock left behind
        return;
    }
    let mut sh = SHADOW.get();
    if sh.is_null() {
        let class = wide("topbar_shadow");
        let hi = GetModuleHandleW(null());
        RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(shadow_proc), hInstance: hi, lpszClassName: class.as_ptr(), ..zeroed() });
        // click-through and never activated: the halo is scenery, the bar itself takes every click
        sh = CreateWindowExW(WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_LAYERED | WS_EX_TRANSPARENT, class.as_ptr(), null(), WS_POPUP, 0, 0, 1, 1, null_mut(), null_mut(), hi, null());
        if sh.is_null() {
            return;
        }
        SHADOW.set(sh);
    }
    let mut wr: RECT = zeroed();
    if GetWindowRect(bar, &mut wr) == 0 || IsWindowVisible(bar) == 0 {
        // the bar is away: the halo must go with it, or it hangs on the desktop as the dot it was drawn for in the last
        // frame of the fold (see the width test below)
        shadow_off(sh);
        return;
    }
    let (m, w, winh) = (sc(SHADOW_M), wr.right - wr.left, wr.bottom - wr.top);
    let (h, lift) = (winh - dock_lift(), dock_lift()); // the pill, not the window: the window reaches higher
    if w <= 0 || h <= 0 {
        shadow_off(sh);
        return;
    }
    // During paint, follow the capsule actually submitted to UpdateLayeredWindow.
    let (pl, pr) = span.unwrap_or_else(|| pill_span(w));
    let (pw, dw, dh) = (pr - pl, pr - pl + 2 * m, h + 2 * m);
    // A capsule narrower than it is tall is not a pill yet (or no longer one): the summoned middle sheet folded away to a
    // hairline, and a halo hugged around that hairline is a bright dot in the middle of the screen — the sheet's own
    // shadow, with its inside left transparent, showing whatever is behind it.
    if pw < h {
        shadow_off(sh);
        return;
    }
    let dst = POINT { x: wr.left + pl - m, y: wr.top + lift - m + sc(4) }; // lower: the light comes from above
    let size = SIZE { cx: dw, cy: dh };
    if SHADOW_DRAWN.get() != (dw, dh, m) {
        let scr = GetDC(null_mut());
        let bi = BITMAPINFO { bmiHeader: BITMAPINFOHEADER { biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: dw, biHeight: -dh, biPlanes: 1, biBitCount: 32, biCompression: BI_RGB, ..zeroed() }, ..zeroed() };
        let mut bits: *mut core::ffi::c_void = null_mut();
        let dib = CreateDIBSection(scr, &bi, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
        let dc = CreateCompatibleDC(scr);
        let old = SelectObject(dc, dib);
        // alpha only (premultiplied black): squared falloff from the distance to the capsule's outline, nothing under it
        let px = std::slice::from_raw_parts_mut(bits as *mut u32, (dw * dh) as usize);
        let (cx, cy, r) = ((m + pw / 2) as f32, (m + h / 2) as f32, h as f32 / 2.0);
        let r = r.min(pw as f32 / 2.0);
        let spread = m as f32 * 1.25; // reaches further than the margin, so the halo has no visible edge
        for (i, p) in px.iter_mut().enumerate() {
            let (x, y) = ((i as i32 % dw) as f32, (i as i32 / dw) as f32);
            let dx = ((x - cx).abs() - (pw as f32 / 2.0 - r)).max(0.0); // distance to the capsule's spine
            let d = (dx * dx + (y - cy) * (y - cy)).sqrt() - r; // negative inside the pill
            let t = 1.0 - d / spread;
            // squared falloff, and only under the pill counted from its foot: a soft drop shadow, not a halo
            let a = if d <= 0.0 || t <= 0.0 { 0 } else { (t * t * t * SHADOW_A * 255.0) as u32 };
            *p = a.min(255) << 24;
        }
        let (src, blend) = (POINT { x: 0, y: 0 }, BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: 255, AlphaFormat: AC_SRC_ALPHA as u8 });
        UpdateLayeredWindow(sh, scr, &dst, &size, dc, &src, 0, &blend, ULW_ALPHA);
        SelectObject(dc, old);
        DeleteObject(dib);
        DeleteDC(dc);
        ReleaseDC(null_mut(), scr);
        SHADOW_DRAWN.set((dw, dh, m));
    } else {
        SetWindowPos(sh, null_mut(), dst.x, dst.y, size.cx, size.cy, SWP_NOZORDER | SWP_NOACTIVATE);
    }
    SetWindowPos(sh, bar, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE); // right below the bar in z-order
    let (bar_on, sh_on) = (IsWindowVisible(bar) != 0, IsWindowVisible(sh) != 0);
    if bar_on && !sh_on {
        ShowWindow(sh, SW_SHOWNOACTIVATE);
    } else if !bar_on && sh_on {
        ShowWindow(sh, SW_HIDE);
    }
}

/// True when the foreground window covers the whole primary monitor (game, F11 video, presentation).
/// A maximized window does not: the bar's reserved strip keeps it below the bar.
unsafe fn fullscreen_now(bar: HWND) -> bool {
    fg_covers(bar).is_some_and(|m| (m.left, m.top) == (0, 0))
}

/// The monitor the foreground window covers whole, if it covers one.
unsafe fn fg_covers(bar: HWND) -> Option<RECT> {
    let fg = GetForegroundWindow();
    if fg.is_null() || fg == bar || IsWindowVisible(fg) == 0 {
        return None;
    }
    // our own panels are not games: the launchpad covers the screen exactly like a fullscreen app
    let mut pid = 0u32;
    GetWindowThreadProcessId(fg, &mut pid);
    if pid == windows_sys::Win32::System::Threading::GetCurrentProcessId() {
        return None;
    }
    let mut mi: MONITORINFO = zeroed();
    mi.cbSize = size_of::<MONITORINFO>() as u32;
    GetMonitorInfoW(MonitorFromWindow(fg, MONITOR_DEFAULTTONEAREST), &mut mi);
    let m = mi.rcMonitor;
    // A fullscreen game brought back with Alt+Tab gets the foreground while still minimized and only then switches the screen
    // over: if the bar stayed on top then, the game lost fullscreen again. The window that was fullscreen counts as such
    // while it comes back, and so does any Direct3D game Windows itself reports as fullscreen.
    let mut quns = 0;
    if windows_sys::Win32::UI::Shell::SHQueryUserNotificationState(&mut quns) >= 0 && quns == 3 {
        return Some(m); // QUNS_RUNNING_D3D_FULL_SCREEN
    }
    if IsIconic(fg) != 0 {
        return (fg as isize == FS_WND.get()).then_some(m);
    }
    let mut cls = [0u16; 64];
    let n = GetClassNameW(fg, cls.as_mut_ptr(), 64).max(0) as usize;
    if matches!(String::from_utf16_lossy(&cls[..n]).as_str(), "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd" | "RustExplorer" | "WinRustClip" | "WinRustBarSettings") {
        return None; // the desktop itself is full size (rs-shell's desktop is a rust-explorer window; a file manager is never "fullscreen")
    }
    let mut r: RECT = zeroed();
    GetWindowRect(fg, &mut r);
    let caption = GetWindowLongW(fg, GWL_STYLE) as u32 & WS_CAPTION == WS_CAPTION;
    let fs = covers_monitor(r, m, caption, IsZoomed(fg) != 0);
    // the snipping overlay covers the screen for a moment: the bar sliding away under it flickered (#224)
    let exe = if fs { exe_of(fg).to_lowercase() } else { String::new() };
    if exe.ends_with("\\snippingtool.exe") || exe.ends_with("\\screenclippinghost.exe") {
        return None;
    }
    if fs {
        FS_WND.set(fg as isize);
    }
    fs.then_some(m)
}

/// A game switching into fullscreen leaves the screen without any foreground window for a moment, again and again until it
/// settles: the bar must not come back in that moment (it would land on top and knock the game out of fullscreen, which then
/// tries again, in a loop). So the bar returns only once fullscreen has been gone for 1.5 s without a break.
unsafe fn fs_settled(now_fs: bool) -> bool {
    if now_fs {
        FS_OFF.set(0);
        return true;
    }
    if !FULLSCREEN.load(Relaxed) {
        return false;
    }
    if now_ms().saturating_sub(FS_LEFT.get()) < 1500 {
        FS_OFF.set(0);
        return false;
    }
    // the same window back with a frame (video left fullscreen) or gone: no game switching, no wait (#269)
    let w = FS_WND.get() as HWND;
    if !w.is_null() && (IsWindow(w) == 0 || (GetForegroundWindow() == w && IsIconic(w) == 0 && GetWindowLongW(w, GWL_STYLE) as u32 & WS_CAPTION == WS_CAPTION)) {
        FS_OFF.set(0);
        return false;
    }
    let now = now_ms();
    if FS_OFF.get() == 0 {
        FS_OFF.set(now);
    }
    if now.saturating_sub(FS_OFF.get()) < 1500 {
        return true;
    }
    FS_OFF.set(0);
    false
}

/// A framed maximized window overhangs the monitor by its border and is not fullscreen (#88); but a game in "borderless
/// window" mode that keeps its caption style while sized to the monitor (SDL, GLFW, Dota 2 and others) is. Such a window
/// can sit a pixel past the monitor edge (Minecraft: 1921 wide on a 1920 monitor), so it has to "cover", not "equal".
fn covers_monitor(r: RECT, m: RECT, caption: bool, zoomed: bool) -> bool {
    if caption && zoomed {
        return false; // a framed maximized window: not a game (#88)
    }
    if caption && (r.left < m.left - 1 || r.top < m.top - 1) {
        return false; // its border overhangs: a framed window sized like a maximized one (Firefox after restore, #237)
    }
    r.left <= m.left && r.top <= m.top && r.right >= m.right && r.bottom >= m.bottom
}

/// The hidden icons are open, or a menu (a tray app's) is: auto-hide waits (#345).
unsafe fn tray_in_use() -> bool {
    IsWindowVisible(TRAYFLY.get()) != 0 || IsWindowVisible(FindWindowW(wide("#32768").as_ptr(), null())) != 0
}

unsafe fn fs_update(hwnd: HWND) {
    second::update(hwnd);
    let fs = fs_settled(fullscreen_now(hwnd));
    // a fullscreen game keeps the screen: the pointer at the bottom edge does not bring the bar (games park it at the
    // edges all the time); Win opens Start, which brings the bar with it
    let mut pt = POINT { x: 0, y: 0 };
    GetCursorPos(&mut pt);
    // auto-hide: the bar leaves 2 s after the pointer does and comes back at the bottom edge (an open flyout keeps it)
    let now = now_ms();
    let sh = GetSystemMetrics(SM_CYSCREEN);
    let sw = GetSystemMetrics(SM_CXSCREEN);
    let over = if vert() {
        if i18n::style::side() == i18n::style::Side::Left { pt.x <= 0 || (pt.x < bar_h() && BAR_P.get() > 0.0) } else { pt.x >= sw - 1 || (pt.x >= sw - bar_h() && BAR_P.get() > 0.0) }
    } else if at_top() {
        pt.y <= 0 || (pt.y < bar_h() && BAR_P.get() > 0.0)
    } else if middle() {
        // the summoned pill hides only when it is put away: no pointer or desktop rule applies to it
        true
    } else {
        pt.y >= sh - 1 || (pt.y >= sh - bar_h() - dock_gap() && BAR_P.get() > 0.0)
    };
    if fs || !(i18n::style::autohide() || dock_covered()) || fly::any_open() || over || tray_in_use() {
        DESK_T.set(now);
    }
    let desk = !fs && now.saturating_sub(DESK_T.get()) >= match opt(Opt::HideDelay) { 0 => 2000, ms => ms as u64 }; // #321
    if DESK_HIDE.swap(desk, Relaxed) != desk {
        bar_anim(hwnd);
    }
    if FULLSCREEN.swap(fs, Relaxed) != fs {
        if fs {
            fly::close_now();
            hide_tip(hwnd);
            thumbs::hide_preview();
            put_away(hwnd); // a game or video never gets the summoned pill over it
        }
        bar_anim(hwnd);
    }
    // the 250 ms watch is only needed while the pointer decides (auto-hide, dock, bar away); otherwise
    // the foreground event, ABN_FULLSCREENAPP and the 1 s tick call this
    let poll = i18n::style::autohide() || dock() || DESK_HIDE.load(Relaxed) || FS_OFF.get() != 0;
    if FS_POLL.replace(poll) != poll {
        if poll {
            SetTimer(hwnd, 3, 250, None);
        } else {
            KillTimer(hwnd, 3);
        }
    }
}

thread_local! {
    static FS_LEFT: Cell<u64> = const { Cell::new(0) }; // when Alt+Tab last picked another window than the fullscreen one
    static FS_POLL: Cell<bool> = const { Cell::new(true) }; // timer 3 runs (set in main)
}

/// The dock is in the way of the window in front (one dragged down under it): it hides like over the
/// desktop and comes back when the pointer touches the bottom edge.
unsafe fn dock_covered() -> bool {
    if !dock() {
        return false;
    }
    let fg = GetForegroundWindow();
    // a maximized window never hides the dock (it could stay gone until the window was restored)
    if fg.is_null() || IsIconic(fg) != 0 || IsZoomed(fg) != 0 || fg == BAR.load(Relaxed) as HWND || fly::any_open() {
        return false;
    }
    let mut r: RECT = zeroed();
    GetWindowRect(fg, &mut r);
    let (x, w) = bar_x_w();
    let top = bar_top();
    r.bottom > top && r.right > x && r.left < x + w
}

/// A bar that should be on screen but is hidden or off its edge (a late display change at boot) is put back (#287).
/// A switcher that is no longer on screen must not keep owning the keyboard: the hook swallows the arrows, Enter and
/// Delete while it thinks the switcher is up, so a flag left set (a message lost, a window rebuilt) would make Enter
/// dead in every program. Nothing else can notice that in time - the tick does.
fn self_heal_switcher() {
    if !SWITCHING.load(Relaxed) {
        return;
    }
    // TOPBAR_KEYLOG=1: a flag that is set this long after the keyseeing is worth seeing in the log too
    if std::env::var_os("TOPBAR_KEYLOG").is_some() {
        use std::io::Write;
        if let Some(dir) = std::env::var_os("TEMP").map(std::path::PathBuf::from) {
            let line = format!("tick switcher=1 shown={} visible={}\n", u8::from(SW_SHOWN.load(Relaxed)), unsafe { u8::from(IsWindowVisible(SWWND.get()) != 0) });
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("topbar-keys.log")) {
                let _ = f.write_all(line.as_bytes());
            }
        }
    }
    if !SW_SHOWN.load(Relaxed) || unsafe { IsWindowVisible(SWWND.get()) } == 0 {
        SWITCHING.store(false, Relaxed);
        SW_SHOWN.store(false, Relaxed);
    }
}

unsafe fn keep_in_place(hwnd: HWND) {
    if middle() && !summoned() {
        return; // nothing to keep in place: the middle pill is summoned, not resident
    }
    if FULLSCREEN.load(Relaxed) || i18n::style::autohide() {
        return;
    }
    if BAR_P.get() < 1.0 {
        bar_anim(hwnd);
        return;
    }
    let mut r: RECT = zeroed();
    GetWindowRect(hwnd, &mut r);
    let wrong_height = vert() && r.bottom - r.top != GetSystemMetrics(SM_CYSCREEN);
    if IsWindowVisible(hwnd) == 0 || (r.left, r.top) != bar_pos() || wrong_height {
        ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        place(hwnd);
    }
}

thread_local! { static DRAG_OVER: Cell<i32> = const { Cell::new(NONE) }; }

/// Something dragged from another window and held over an app button brings that app forward (#265).
// shortcut: polled by the 1 s tick, so 1-2 s; an OLE drop target if that feels slow
unsafe fn drag_hover(hwnd: HWND) {
    let mut p = POINT { x: 0, y: 0 };
    GetCursorPos(&mut p);
    // our own presses are in BUTTON_DRAG: not a drag from outside
    let held = GetAsyncKeyState(VK_LBUTTON as i32) < 0 && BUTTON_DRAG.with_borrow(|d| d.is_none()) && WindowFromPoint(p) == hwnd;
    let mut h = NONE;
    if held {
        ScreenToClient(hwnd, &mut p);
        h = hit(hwnd, p.x, p.y);
    }
    if DRAG_OVER.replace(h) != h || button_key(h).is_none() { return; }
    let w = BTNS.with_borrow(|b| b.get(h as usize).and_then(|b| b.wins.first().copied()));
    if let Some(w) = w.filter(|&w| GetForegroundWindow() != w) { bring(w); }
}

/// SetForegroundWindow that also works when the request comes from a keyboard hook (we have not "received input" then).
unsafe fn force_fg(hw: HWND) {
    winrust_common::fg::force(hw);
}

thread_local! {
    // windows topbar itself minimized while maximized: they must come back maximized even if the placement flags lost it (#268)
    static WAS_MAX: RefCell<Vec<HWND>> = const { RefCell::new(Vec::new()) };
}

/// Records that `w` is being minimized from a maximized state, so `bring` returns it maximized.
unsafe fn note_minimize(w: HWND) {
    WAS_MAX.with_borrow_mut(|v| {
        v.retain(|&x| x != w && IsWindow(x) != 0);
        if IsZoomed(w) != 0 {
            v.push(w);
        }
    });
}

/// Switches to a window (Alt+Tab, its button, a preview, a menu). A maximized one comes back maximized in a single step; any
/// other minimized one goes through SwitchToThisWindow, the call Windows' own Alt+Tab makes: it activates and restores in one
/// step. Restoring first and activating after made a fullscreen game get the foreground, lose it to the previous window and
/// get it again; it then gave up on fullscreen (stayed black).
pub(crate) unsafe fn bring(w: HWND) {
    // WPF_RESTORETOMAXIMIZED: the window was maximized before it was minimized, so it must come back maximized.
    const RESTORE_TO_MAX: u32 = 0x0002;
    let mut wp: WINDOWPLACEMENT = zeroed();
    wp.length = size_of::<WINDOWPLACEMENT>() as u32;
    let placed = GetWindowPlacement(w, &mut wp) != 0;
    let was_iconic = IsIconic(w) != 0;
    let remembered = WAS_MAX.with_borrow_mut(|v| v.iter().position(|&x| x == w).map(|i| { v.swap_remove(i); }));
    let was_max = was_iconic && (remembered.is_some() || (placed && wp.flags & RESTORE_TO_MAX != 0));
    if was_max && placed {
        // show it maximized straight away: SwitchToThisWindow first restores it, and maximizing after visibly flickers
        let mut mi: MONITORINFO = zeroed();
        mi.cbSize = size_of::<MONITORINFO>() as u32;
        if GetMonitorInfoW(MonitorFromRect(&wp.rcNormalPosition, MONITOR_DEFAULTTONEAREST), &mut mi) != 0 {
            clamp_rect(&mut wp.rcNormalPosition, workspace(mi.rcWork, mi.rcMonitor));
        }
        wp.showCmd = 3; // SW_SHOWMAXIMIZED
        if SetWindowPlacement(w, &wp) == 0 {
            SwitchToThisWindow(w, 1);
        }
    } else if was_iconic {
        SwitchToThisWindow(w, 1);
        if IsIconic(w) != 0 {
            ShowWindow(w, SW_RESTORE);
        }
    }
    if GetForegroundWindow() != w {
        force_fg(w); // the click that called us owns the foreground, so showing it may not have taken it
    }
}

// What the frost reads as over an ordinary desktop: a highlight fades in from this, never from the black key —
// a fill that starts at black passes through the key while it fades and flashes a dark box on the way in and out.
const GLASS_INK: u32 = 0xEE; // alpha of everything drawn over the frost (icons, text, highlights)
// The frost itself: white, a little cooler and lighter at the top, and translucent enough to feel like glass.
// Over a dark window this is what keeps the bar white: 62 % of white over near-black only makes a grey slab.
const FROST_TOP: u32 = 202; // 79 % at the top of the pill
const FROST_BOT: u32 = 176; // 69 % at its foot
const FROST_BLUE: u32 = 12; // a whisper of cold in the white

/// A highlight that lifts the glass instead of painting on it. The RGB is the frost key (black) with the amount in the
/// blue channel, so paint() can tell "more frost here" from "content": an opaque fill would sit on the translucent pill
/// as a solid white block over a dark desktop, which is exactly what these replaced.
pub(crate) fn glass_boost(amount: f32) -> u32 {
    ((amount.clamp(0.0, 1.0) * 255.0) as u32) << 16 // COLORREF: r = 0, g = 0, b = amount
}
const TERMINAL_EXE: &str = r"C:\Git-win7\wt.exe";

/// Ctrl+Alt+T: always open a fresh terminal in the user's home folder. The file is Git for Windows' launcher (copied
/// there as wt.exe): it spawns a mintty and exits, so there is no window to keep: every press gets its own terminal.
unsafe fn summon_terminal() {
    if !PathBuf::from(TERMINAL_EXE).is_file() {
        return;
    }
    if IsUserAnAdmin() != 0 {
        // launch::as_session_user already starts in USERPROFILE; keep the normal-token path when we run as admin
        let _ = winrust_common::launch::program(TERMINAL_EXE);
    } else {
        let home = std::env::var_os("USERPROFILE").map(PathBuf::from).unwrap_or_default();
        let _ = std::process::Command::new(TERMINAL_EXE).current_dir(home).spawn();
    }
}

/// Fills `r` (right / bottom exclusive) in colour `c`; `rad` > 0 rounds the corners (rad = corner diameter), anti-aliased
/// through GDI+. Plain GDI for square boxes and when GDI+ is not available.
unsafe fn fill(dc: HDC, r: RECT, c: u32, rad: i32) {
    let rad = if style().square() { 0 } else { rad };
    let (w, h) = ((r.right - r.left) as f32, (r.bottom - r.top) as f32);
    if w <= 0.0 || h <= 0.0 {
        return;
    }
    let mut g: *mut GpGraphics = null_mut();
    if rad <= 0 || GdipCreateFromHDC(dc, &mut g) != 0 || g.is_null() {
        let b = CreateSolidBrush(c);
        if rad <= 0 {
            FillRect(dc, &r, b);
        } else {
            let (ob, op) = (SelectObject(dc, b), SelectObject(dc, GetStockObject(NULL_PEN)));
            RoundRect(dc, r.left, r.top, r.right + 1, r.bottom + 1, rad, rad);
            SelectObject(dc, ob);
            SelectObject(dc, op);
        }
        DeleteObject(b);
        return;
    }
    GdipSetSmoothingMode(g, SmoothingModeAntiAlias);
    GdipSetPixelOffsetMode(g, PixelOffsetModeHalf); // pixel i spans [i, i+1): straight edges stay crisp
    let (x, y, d) = (r.left as f32, r.top as f32, (rad as f32).min(w).min(h));
    let mut path: *mut GpPath = null_mut();
    GdipCreatePath(FillModeAlternate, &mut path);
    GdipAddPathArc(path, x, y, d, d, 180.0, 90.0);
    GdipAddPathArc(path, x + w - d, y, d, d, 270.0, 90.0);
    GdipAddPathArc(path, x + w - d, y + h - d, d, d, 0.0, 90.0);
    GdipAddPathArc(path, x, y + h - d, d, d, 90.0, 90.0);
    GdipClosePathFigure(path);
    let mut br: *mut GpSolidFill = null_mut();
    GdipCreateSolidFill(0xFF00_0000 | (c & 255) << 16 | (c & 0xFF00) | (c >> 16 & 255), &mut br); // COLORREF -> ARGB
    GdipFillPath(g, br as *mut GpBrush, path);
    GdipDeleteBrush(br as *mut GpBrush);
    GdipDeletePath(path);
    GdipDeleteGraphics(g);
}

/// How much of the dock's capsule (from `left` to `right`, `h` tall) covers a point of the bar window: 1 inside, 0
/// outside, a 1 px anti-aliased band between. This is the outline paint() writes into the alpha channel, the shape
/// WM_NCHITTEST lets clicks through and the halo the shadow window draws around.
fn capsule_cover(x: f32, y: f32, left: f32, right: f32, h: f32) -> f32 {
    let (w, r) = ((right - left).max(0.0), h / 2.0);
    let r = r.min(w / 2.0);
    let dx = ((x - (left + right) / 2.0).abs() - (w / 2.0 - r)).max(0.0); // distance to the capsule's spine, along x
    let d = (dx * dx + (y - h / 2.0) * (y - h / 2.0)).sqrt() - r; // > 0 outside the capsule
    (0.5 - d).clamp(0.0, 1.0)
}

/// The dock's capsule in window coordinates: from the pill's left padding to its right one. The window itself stays a
/// fixed width (place() and the work area depend on it), and the part the content does not reach stays see-through.
/// Subpixel centre and scale shared by label rendering and the glass behind the clock.
fn label_geometry(lens: &Lens, left: i32, right: i32, screen: i32) -> (f32, f32) {
    let scale = lens.m(((left + right) / 2) as f32);
    let mid = (lens.dst_of(left as f32) + lens.dst_of(right as f32)) * 0.5;
    let half = (right - left) as f32 * scale * 0.5;
    (mid.min(screen as f32 - half).max(half), scale)
}

fn clock_edge(lens: &Lens, left: i32, right: i32, screen: i32) -> i32 {
    let (mid, scale) = label_geometry(lens, left, right, screen);
    (mid + (right - left) as f32 * scale * 0.5).ceil() as i32
}

/// The pill as drawn without the lens: used by the lens's own "is the pointer on the pill?" test.
fn pill_span_rest(w: i32) -> (i32, i32) {
    let l = layout(w);
    ((l.start_x.min(l.x0) - sc(12)).max(0), (l.clock.1 + sc(10)).min(w))
}

unsafe fn pill_span(w: i32) -> (i32, i32) {
    pill_span_for(w, lens_now().as_ref())
}

unsafe fn pill_span_for(w: i32, lens: Option<&Lens>) -> (i32, i32) {
    let l = layout(w);
    // left of the group, or the corner Start when that is pinned away from it. The padding is also the only empty spot
    // left to right-click for the bar's own menu, now that the gear button is gone.
    let (mut left, mut right) = ((l.start_x.min(l.x0) - sc(12)).max(0), (l.clock.1 + sc(10)).min(w));
    if dock() {
        if let Some(lens) = lens {
            // only the left end needs room: the Start orb swells by up to a/2 on each side, and the glass must be there
            let pad_l = (icon_px() as f32 * lens.a * 0.5) as i32 + sc(10);
            left = left.min(l.start_x.min(l.x0) - pad_l);
            // Keep the glass aligned with the rendered clock even as the pointer crosses its centre.
            let edge = clock_edge(lens, l.clock.0, l.clock.1, w);
            right = right.max((edge + sc(10)).min(w));
        }
    }
    let (left, right) = (left.max(0), right.min(w));
    if middle() {
        // the summoned pill opens out of the middle of the screen: the glass, the halo, the content and the clickable
        // ends all follow the same span, so nothing wider than the sheet ever takes a click
        let c = (left + right) as f32 / 2.0;
        let half = (right - left) as f32 / 2.0 * sheet();
        return ((c - half) as i32, (c + half) as i32);
    }
    (left, right)
}

unsafe fn text(dc: HDC, s: &str, mut r: RECT, c: u32, flags: u32) {
    SetTextColor(dc, c);
    let w = wide(s);
    DrawTextW(dc, w.as_ptr(), -1, &mut r, flags | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS);
}

unsafe fn icon_of(h: HWND) -> HICON {
    for which in [1usize, 2] {
        // ICON_BIG, ICON_SMALL2
        let mut r = 0usize;
        SendMessageTimeoutW(h, WM_GETICON, which, 0, SMTO_ABORTIFHUNG, 40, &mut r);
        if r != 0 {
            return r as HICON;
        }
    }
    let c = GetClassLongPtrW(h, GCLP_HICON);
    (if c != 0 { c } else { GetClassLongPtrW(h, GCLP_HICONSM) }) as HICON
}

/// The app window the user is typing in: the foreground window, or, while our own bar / panel / menu holds the
/// foreground (after a right click, a closed Start...), the last app window that had it.
unsafe fn app_window() -> HWND {
    let fg = GetForegroundWindow();
    let mut pid = 0u32;
    GetWindowThreadProcessId(fg, &mut pid);
    if !fg.is_null() && pid != std::process::id() {
        APP_FG.set(fg);
        return fg;
    }
    let last = APP_FG.get();
    if IsWindow(last) != 0 { last } else { fg }
}

thread_local! {
    static WIN_DIRTY: Cell<bool> = const { Cell::new(false) }; // a window refresh is already scheduled (timer 8)
}

/// Repaints (GDI+, the costly part) only when something shown changed; `tick`: every 10th tick anyway as a safety net.
unsafe fn repaint_if_changed(hwnd: HWND, tick: bool) {
    let (last, quiet) = SIG.get();
    let s = view_sig();
    if s != last || (tick && quiet >= 10) {
        SIG.set((s, 0));
        InvalidateRect(hwnd, null(), 0);
        second::invalidate();
    } else if tick {
        SIG.set((s, quiet + 1));
    }
}

/// Window events (WINEVENT_OUTOFCONTEXT: delivered on the bar's thread inside GetMessageW). Instead of enumerating every
/// window twice a second, the bar looks again ~30 ms after something that can change a button happened.
unsafe extern "system" fn win_event(_: windows_sys::Win32::UI::Accessibility::HWINEVENTHOOK, ev: u32, w: HWND, id: i32, child: i32, _: u32, _: u32) {
    if id != 0 || child != 0 || w.is_null() {
        return; // only whole windows (not carets, cursors, parts of controls)
    }
    let bar = BAR.load(Relaxed) as HWND;
    if bar.is_null() {
        return;
    }
    let known = || BTNS.with_borrow(|b| b.iter().any(|b| b.wins.contains(&w)));
    let top = || GetAncestor(w, GA_PARENT) == GetDesktopWindow();
    let relevant = match ev {
        0x0003 => {
            fs_update(bar); // EVENT_SYSTEM_FOREGROUND: the active button and fullscreen may change
            true
        }
        0x8001 => known(),           // destroyed: it can no longer be asked anything, but it may be one of ours
        0x800C => !known() && top(), // title set: a window with no title had no button yet
        _ => top() || known(),       // created, shown, hidden, cloaked, uncloaked, minimized, restored
    };
    if relevant && !WIN_DIRTY.replace(true) {
        SetTimer(bar, 8, 30, None);
    }
}

/// Hash of everything the bar paints from polled state.
unsafe fn view_sig() -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    BTNS.with_borrow(|b| b.iter().for_each(|b| (b.pin, b.icon as usize, b.wins.iter().map(|&w| (w as usize, IsIconic(w))).collect::<Vec<_>>()).hash(&mut h)));
    (GetForegroundWindow() as usize, BAT.get(), VOL.get(), WIFI.get(), INET.get(), EXPLORER_UP.load(Relaxed), clock_texts(), lang_name()).hash(&mut h);
    TAPPS.with_borrow(|t| t.iter().for_each(|x| (x.hwnd as usize, x.uid, x.icon as usize, x.hidden, &x.tip).hash(&mut h)));
    h.finish()
}

unsafe fn clock_texts() -> (String, String) {
    clock_texts_of(0x0400) // LOCALE_USER_DEFAULT
}
/// The time and the date as `locale` (an LCID) formats them: short time without seconds, short date.
unsafe fn clock_texts_of(locale: u32) -> (String, String) {
    let mut t: SYSTEMTIME = zeroed();
    GetLocalTime(&mut t);
    let (mut a, mut b) = ([0u16; 40], [0u16; 40]);
    let n = GetTimeFormatW(locale, 2, &t, null(), a.as_mut_ptr(), 40).max(1) as usize - 1; // TIME_NOSECONDS
    let m = GetDateFormatW(locale, 1, &t, null(), b.as_mut_ptr(), 40).max(1) as usize - 1; // DATE_SHORTDATE
    (String::from_utf16_lossy(&a[..n]), String::from_utf16_lossy(&b[..m]))
}

/// The side bar: the same layout as the bottom one, run along the height (top to bottom: gear, search, Start, pins and windows,
/// tray, system, clock), icons only.
unsafe fn paint_vert(dc: HDC, cr: RECT, fonts: [HFONT; 4]) {
    let [f_txt, f_small, f_glyph, f_bold] = fonts;
    let l = layout(cr.bottom);
    let fg = GetForegroundWindow();
    let (lft, rgt) = (sc(6), cr.right - sc(6));
    let cx = (lft + rgt) / 2;
    let left = i18n::style::side() == i18n::style::Side::Left;
    let hot = HOT.get();
    let lens = lens_now(); // the pointer's magnifier over the pill (dock only)
    let active_bg = mix(pal().active, pal().accent, 0.12);
    let cell = |y: i32, len: i32| RECT { left: lft, top: y, right: rgt, bottom: y + len };

    BTNS.with_borrow(|btns| {
        for (i, b) in btns.iter().take(PRIMARY_N.get()).enumerate() {
            let y = l.btn_pos(i as i32);
            let r = cell(y, l.bw);
            let mid = y + l.bw / 2;
            let act = b.wins.contains(&fg);
            let att = !act && FLASH.with_borrow(|f| b.wins.iter().any(|w| f.contains(w))); // flashing: lit until it is activated
            let (th, ta, tp) = (hv(i as i32, hot == i as i32), hv(2000 + i as i32, act), press_t(i as i32));
            if dock() {
                // the Dock's feedback is the magnification itself plus the dot under the icon (as on a Mac); a box on the
                // slot would sit under a grown icon at the old size. Only a flashing app lights its slot.
                if att {
                    fill(dc, lens_cell(lens.as_ref(), r), glass_boost(0.5), sc(8));
                }
            } else {
                if th > 0.01 || ta > 0.01 || tp > 0.0 {
                    fill(dc, r, mix(mix(mix(pal().bg, pal().hover, th), active_bg, ta), pal().accent, 0.5 * tp), sc(8));
                }
                if att {
                    fill(dc, r, mix(pal().bg, pal().accent, 0.4), sc(8));
                }
            }
            if i == 0 {
                let t = ((icon_sc(8) as f32) * (1.0 + 0.12 * th) * (1.0 - 0.2 * tp)) as i32;
                let g = sc(1).max(1);
                let tint = [mix(pal().accent, pal().text, 0.35), mix(pal().accent, pal().text, 0.15), mix(pal().accent, pal().text, 0.15), pal().accent];
                for (k, (dx, dy)) in [(-1, -1), (0, -1), (-1, 0), (0, 0)].into_iter().enumerate() {
                    let (px, py) = (cx + if dx < 0 { -t - g } else { g }, mid + if dy < 0 { -t - g } else { g });
                    fill(dc, RECT { left: px, top: py, right: px + t, bottom: py + t }, tint[k], sc(3));
                }
                continue;
            }
            let ic = match b.pin {
                Some(p) => PINS.with_borrow(|pins| pins.get(p).map_or(null_mut(), |p| p.icon)),
                None => b.icon,
            };
            let ic = if ic.is_null() { b.wins.first().map_or(ic, |&w| icon_of(w)) } else { ic }; // a pin whose icon failed to load (#91)
            let key = b.pin.map(|p| -(p as isize) - 1).or_else(|| b.wins.first().map(|&w| w as isize)).unwrap_or(0);
            let isz = (icon_px().min(l.bw - sc(6)) as f32 * (1.0 - 0.18 * tp) * (0.55 + 0.45 * if unfolding() { 1.0 } else { appear(key) })) as i32;
            if !ic.is_null() {
                DrawIconEx(dc, cx - isz / 2, mid - isz / 2, ic, isz, isz, 0, null_mut(), DI_NORMAL);
            }
            if !b.wins.is_empty() {
                // the running-app pill stands on the edge facing the screen's border
                let min = b.wins.iter().all(|&w| IsIconic(w) != 0);
                let pl = sc(6) + (sc(12) as f32 * ta) as i32;
                let col = if act || att { pal().accent } else if min { mix(pal().dim, pal().bg, 0.45) } else { pal().dim };
                let px = if left { sc(1) } else { cr.right - sc(4) };
                fill(dc, RECT { left: px, top: mid - pl / 2, right: px + sc(3), bottom: mid + pl / 2 }, col, sc(3));
            }
        }
    });

    fill(dc, RECT { left: cx - sc(9), top: l.apps.0 - sc(5), right: cx + sc(9), bottom: l.apps.0 - sc(5) + 1 }, pal().line, 0);

    glow(dc, TAPP, hot == TAPP, cell(l.apps.0, tray_pitch()), pal().bg, pal().hover, sc(8));
    let turn = ease(hv(TF_KEY, IsWindowVisible(TRAYFLY.get()) != 0));
    chevron(dc, cx, l.apps.0 + tray_pitch() / 2, rs(5), if left { 90.0 } else { 270.0 } + 180.0 * turn, mix(pal().text, pal().accent, turn));
    SelectObject(dc, f_txt);
    let bar = bar_idx();
    TAPPS.with_borrow(|t| {
        for (k, &ix) in bar.iter().enumerate() {
            let (i, ti) = (k + 1, &t[ix]);
            let y = l.apps.0 + i as i32 * tray_pitch();
            glow(dc, TAPP + i as i32, hot == TAPP + i as i32, cell(y, tray_pitch()), pal().bg, pal().hover, sc(8));
            let t = hv(AURA + i as i32, ti.alert); // the light rises when the app has something unread, and goes the same way
            if t > 0.02 {
                AURAS.with_borrow_mut(|v| v.push((cx, y + tray_pitch() / 2, tray_icon() as f32 / 2.0 + sc(1) as f32, t)));
            }
            if !ti.icon.is_null() {
                let size = tray_icon();
                DrawIconEx(dc, cx - size / 2, y + (tray_pitch() - size) / 2, ti.icon, size, size, 0, null_mut(), DI_NORMAL);
            }
        }
    });

    paint_pill(dc, &l, hot, f_glyph, cell);
    glow(dc, LANG, hot == LANG, cell(l.sys.0, rs(SYS_LANG)), pal().bg, pal().hover, sc(8));
    let tg = hv(SYS_GRP, matches!(hot, WIFI_I | VOL_I | BAT_I) || fly::is_open(fly::Kind::Quick) || fly::is_open(fly::Kind::Vol));
    text(dc, &lang_name(), cell(l.sys.0, rs(SYS_LANG)), pal().text, DT_CENTER);
    let y0 = l.sys.0 + rs(SYS_LANG);
    net_icon(dc, cx, y0 + wifi_w() / 2, if dock() { sc(22) } else { icon_sc(17) }, f_glyph);
    SelectObject(dc, f_glyph);
    let (vol, muted) = VOL.get();
    let vg = if muted || vol == 0 { "\u{E74F}" } else if vol < 34 { "\u{E993}" } else if vol < 67 { "\u{E994}" } else { "\u{E995}" };
    let y1 = y0 + wifi_w();
    text(dc, vg, cell(y1, rs(SYS_VOL)), if muted { BAD } else { pal().text }, DT_CENTER);
    let (pct, ac) = BAT.get();
    if pct >= 0 {
        let col = if ac { GOOD } else if pct <= 15 { BAD } else { pal().text };
        let (bw, bh) = (rs(SYS_BAT_W), rs(11));
        let (bx, by) = (cx - bw / 2 - sc(1), y1 + rs(SYS_VOL));
        fill(dc, RECT { left: bx, top: by, right: bx + bw, bottom: by + bh }, col, sc(4));
        let c = mix(pal().bg, pal().hover, tg);
        fill(dc, RECT { left: bx + sc(1), top: by + sc(1), right: bx + bw - sc(1), bottom: by + bh - sc(1) }, c, sc(3));
        let fw = ((bw - sc(4)) * pct / 100).max(sc(1));
        fill(dc, RECT { left: bx + sc(2), top: by + sc(2), right: bx + sc(2) + fw, bottom: by + bh - sc(2) }, col, sc(2));
        fill(dc, RECT { left: bx + bw + sc(1), top: by + sc(3), right: bx + bw + sc(3), bottom: by + bh - sc(3) }, col, sc(1));
        SelectObject(dc, f_small);
        text(dc, &format!("{pct}%"), cell(y1 + rs(SYS_VOL + SYS_BAT_W + 8), sc(18)), pal().text, DT_CENTER);
    }

    let cb = cell(l.clock.0, l.clock.1 - l.clock.0);
    let (tm, dt) = clock_texts();
    let mid = (cb.top + cb.bottom) / 2;
    let on = lens_begin(dc, lens.as_ref(), cb);
    SelectObject(dc, f_bold);
    text(dc, &tm, RECT { left: cb.left, top: cb.top, right: cb.right, bottom: mid + sc(1) }, pal().text, DT_CENTER);
    SelectObject(dc, f_small);
    text(dc, &dt, RECT { left: cb.left, top: mid - sc(1), right: cb.right, bottom: cb.bottom }, mix(pal().dim, pal().text, 0.35), DT_CENTER);
    if on {
        lens_end(dc);
    }
}

thread_local! {
    static BG: Cell<(HDC, HBITMAP, u64)> = const { Cell::new((null_mut(), null_mut(), 0)) }; // cached background layer and its key
    static FONTS: Cell<([HFONT; 4], u64)> = const { Cell::new(([null_mut(); 4], 0)) };
}

fn key_of(v: impl std::hash::Hash) -> u64 {
    use std::hash::Hasher;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    v.hash(&mut h);
    h.finish() | 1 // never 0, the "empty" key
}

/// The bar's background for this size, side and style, redrawn only when one of them changes.
unsafe fn bg_layer(wdc: HDC, cr: RECT) -> HDC {
    let h = cr.bottom;
    let p = pal();
    let key = key_of((cr.right, h, vert(), at_top(), i18n::style::side() == i18n::style::Side::Left, style().light(), format!("{:?}", style()), [p.bg, p.text, p.line, p.accent], SCALE.get().to_bits()));
    let (mut dc, mut bmp, k) = BG.get();
    if k == key && !dc.is_null() {
        return dc;
    }
    if dc.is_null() {
        dc = CreateCompatibleDC(wdc);
    }
    if !bmp.is_null() {
        DeleteObject(bmp);
    }
    bmp = CreateCompatibleBitmap(wdc, cr.right, h);
    SelectObject(dc, bmp); // the DC's first bitmap is the stock 1x1 one: nothing to give back
    BG.set((dc, bmp, key));
    // frosted-glass look: a hairline on top, a faint light catch under it, then the panel colour fading in
    let lit = mix(pal().bg, pal().text, 0.045);
    if vert() {
        fill(dc, cr, pal().bg, 0);
    } else {
        for y in 0..h {
            fill(dc, RECT { left: 0, top: y, right: cr.right, bottom: y + 1 }, mix(lit, pal().bg, (y as f32 / sc(18) as f32).min(1.0)), 0);
        }
    }
    winrust_common::style::backdrop(dc, cr, sc(100) as f32 / 100.0);
    if vert() {
        // the hairline faces the windows
        let x = if i18n::style::side() == i18n::style::Side::Left { cr.right - 1 } else { 0 };
        fill(dc, RECT { left: x, top: 0, right: x + 1, bottom: h }, pal().line, 0);
    }
    let edge = if at_top() { h - 1 } else { 0 }; // the hairline faces the windows
    if !vert() {
        fill(dc, RECT { left: 0, top: edge, right: cr.right, bottom: edge + 1 }, pal().line, 0);
    }
    if !at_top() && !vert() {
        fill(dc, RECT { left: 0, top: 1, right: cr.right, bottom: 2 }, mix(pal().bg, pal().text, 0.08), 0);
    }
    dc
}

fn bar_fonts_key(scale: f32, ui: &str, icon: &str, icon_size: u8) -> u64 {
    key_of((scale.to_bits(), ui, icon, icon_size))
}

/// The bar's four fonts, made again only when the scale, icon size or style's faces change.
unsafe fn bar_fonts() -> [HFONT; 4] {
    let icon_size = i18n::style::icon_size();
    let pct = match opt(Opt::FontPct) { 0 => 100, p => p as i32 }; // text only (#240)
    let heavy = if dock() { 0x1000u64 } else { 0 }; // the glass gets a different font quality
    let key = bar_fonts_key(SCALE.get(), ui_face(), winrust_common::style::icon_face(), icon_size) ^ pct as u64 ^ heavy;
    let (fonts, k) = FONTS.get();
    if k == key {
        return fonts;
    }
    fonts.iter().filter(|f| !f.is_null()).for_each(|&f| {
        DeleteObject(f);
    });
    let (face, gface) = (wide(ui_face()), wide(winrust_common::style::icon_face()));
    let quality = if dock() { 4 } else { 5 }; // ANTIALIASED_QUALITY on the glass, CLEARTYPE_QUALITY elsewhere
    let font = |f: &[u16], px: i32, wt: i32| CreateFontW(-sc(px), 0, 0, 0, wt, 0, 0, 0, 1, 0, 0, quality, 0, f.as_ptr());
    // the dock's own sizes: its app icons are 48 px, so 13 px text and 10 px glyphs next to them look lost
    let (txt, small, glyph, bold) = if dock() { (15, 13, 22, 15) } else { (13 * pct / 100, 12 * pct / 100, winrust_common::iconfont::icon_px((16.0 * icon_size as f32 / 100.0).round() as i32), 13 * pct / 100) };
    let fonts = [font(&face, txt, 400), font(&face, small, 400), font(&gface, glyph, 400), font(&face, bold, 600)];
    FONTS.set((fonts, key));
    fonts
}

/// How far past the pill's ends a frame still has to be looked at: wide enough for an icon the lens swells out of it.
const BAND_M: i32 = 48;

unsafe fn paint(hwnd: HWND) {
    // TOPBAR_PAINTLOG=1: one line per frame (p, sheet, and where the time went), for looking at the animation's pacing
    let log = std::env::var_os("TOPBAR_PAINTLOG").is_some();
    let t0 = std::time::Instant::now();
    let mut ps: PAINTSTRUCT = zeroed();
    let wdc = BeginPaint(hwnd, &mut ps);
    let mut cr: RECT = zeroed();
    GetClientRect(hwnd, &mut cr);
    let winh = cr.bottom; // the whole window; the dock's window is taller than the glass it draws
    // the dock draws straight into a 32bpp DIB: GDI leaves its alpha byte alone, so everything is painted opaque and
    // the last step (see below) turns the black backdrop into the frost and the rest into near-opaque content, which
    // UpdateLayeredWindow then composites over the desktop
    let glass = dock();
    let cap_top = if glass { dock_lift() } else { 0 }; // the pill sits at the window's foot, room for a lifted icon above
    let h = winh - cap_top; // what the drawing code calls the bar's height: the pill's
    BUSY.set(false);
    AURAS.with_borrow_mut(|v| v.clear()); // refilled by the tray icons below, lit after the glass pass
    let (dc, bmp, old, bits) = if glass {
        let bi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER { biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: cr.right, biHeight: -winh, biPlanes: 1, biBitCount: 32, biCompression: BI_RGB, ..zeroed() },
            ..zeroed()
        };
        let mut bits: *mut core::ffi::c_void = null_mut();
        let dib = CreateDIBSection(wdc, &bi, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
        let dc = CreateCompatibleDC(wdc);
        let old = SelectObject(dc, dib);
        (dc, dib, old, bits)
    } else {
        let (dc, bmp) = (CreateCompatibleDC(wdc), CreateCompatibleBitmap(wdc, cr.right, winh));
        let old = SelectObject(dc, bmp);
        (dc, bmp, old, null_mut())
    };
    let t_setup = t0.elapsed();
    // Freeze the lens for this frame. If the clock retreats between passes, a narrower
    // frost pass would leave an opaque black strip at the end of the original band.
    let lens = lens_now();
    let (pl, pr) = if glass { pill_span_for(cr.right, lens.as_ref()) } else { (0, cr.right) };
    let (bl, br2) = ((pl - BAND_M).max(0) as usize, (pr + BAND_M).min(cr.right) as usize);
    // the background (gradient, facets, hairlines) is the same every frame: drawn once per size / style, then copied
    if glass {
        // The window is the whole screen wide, but only the pill holds anything. The backdrop and the later frost pass
        // work on the pill's band alone (plus a margin for icons the lens swells past the capsule's ends): the DIB starts
        // out transparent, so the rest of the window costs nothing to draw and nothing to composite.

        // GDI blends alpha-bearing icons against the destination alpha: leave it opaque while drawing,
        // then turn the black backdrop into a hole at the end of paint()
        let pitch = cr.right as usize;
        for y in 0..winh as usize {
            for x in bl..br2 {
                *bits.cast::<u32>().add(y * pitch + x) = 0xFF00_0000;
            }
        }
        // everything below draws in the pill's own coordinates; the window reaches dock_lift() higher for the icons
        SetViewportOrgEx(dc, 0, cap_top, null_mut());
        // a bright lit edge along the straight top of the pill and a soft shade at its foot, which is what makes the
        // slab read as glass; the round ends get their own anti-aliased outline from the alpha below and need neither
        for (y, c) in [(0, rgb(255, 255, 255)), (h - 1, rgb(206, 214, 229))] {
            let edge = RECT { left: pl + h / 2, top: y, right: pr - h / 2, bottom: y + 1 };
            let br = CreateSolidBrush(c);
            FillRect(dc, &edge, br);
            DeleteObject(br);
        }
    } else {
        BitBlt(dc, 0, 0, cr.right, h, bg_layer(wdc, cr), 0, 0, SRCCOPY);
    }
    SetBkMode(dc, TRANSPARENT as i32);
    let [f_txt, f_small, f_glyph, f_bold] = bar_fonts();
    let of = SelectObject(dc, f_txt);
    let mut orb_on = false; // the Start orb was drawn: its water keeps the bar animating
    let (mut m_app, mut m_pill, mut m_tray) = (0u64, 0u64, 0u64); // TOPBAR_PAINTLOG: where the drawing time went

    'horiz: {

    // A summoned pill that is opening or folding draws the glass alone: its content is cut at the sheet's edge anyway,
    // and the icons, the clock and the tray are most of the frame's cost. The frame that ends the unfold draws them.
    if unfolding() {
        break 'horiz;
    }
    if vert() {
        paint_vert(dc, cr, [f_txt, f_small, f_glyph, f_bold]);
        break 'horiz;
    }
    let l = layout(cr.right);
    let fg = GetForegroundWindow();
    let (top, bot) = (sc(4), h - sc(4));
    let mid = (top + bot) / 2;
    let cell = |x: i32, w: i32| RECT { left: x, top, right: x + w, bottom: bot };
    let hot = HOT.get();
    if std::env::var_os("TOPBAR_LENS_DEBUG").is_some() {
        let mut p: POINT = zeroed();
        GetCursorPos(&mut p);
        let mut wr: RECT = zeroed();
        GetWindowRect(BAR.load(Relaxed) as HWND, &mut wr);
        let _ = std::fs::write(std::env::temp_dir().join("lens-debug.txt"), format!("cursor={},{} win={},{}..{},{} dock={} lens={:?}\n", p.x, p.y, wr.left, wr.top, wr.right, wr.bottom, dock(), lens.as_ref().map(|l| (l.c, l.r, l.k))));
    }
    let active_bg = mix(pal().active, pal().accent, 0.12); // the focused app's button: a hint of the accent, not plain grey

    // Icons are drawn after the rest, biggest last: a magnified one must sit on top of its neighbours, not under them.
    let mut icons: Vec<(i32, i32, i32, HICON, i32)> = Vec::new(); // size, centre, top, icon, button

    // Start, pinned apps, open windows (center)
    BTNS.with_borrow(|btns| {
        for (i, b) in btns.iter().take(PRIMARY_N.get()).enumerate() {
            let x = l.btn_pos(i as i32);
            let r = RECT { left: x, top, right: x + l.bw, bottom: bot };
            let rest = (r.left + r.right) / 2; // where the icon lives without the lens
            let grow = lens_scale(lens.as_ref(), rest);
            let centre = lens_at(lens.as_ref(), rest);
            let act = b.wins.contains(&fg);
            let att = !act && FLASH.with_borrow(|f| b.wins.iter().any(|w| f.contains(w))); // flashing: lit until it is activated
            let (th, ta, tp) = (hv(i as i32, hot == i as i32), hv(2000 + i as i32, act), press_t(i as i32));
            if dock() {
                // the Dock's feedback is the magnification itself plus the dot under the icon (as on a Mac); a box on the
                // slot would sit under a grown icon at the old size. Only a flashing app lights its slot.
                if att {
                    fill(dc, lens_cell(lens.as_ref(), r), glass_boost(0.5), sc(8));
                }
            } else {
                if th > 0.01 || ta > 0.01 || tp > 0.0 {
                    fill(dc, r, mix(mix(mix(pal().bg, pal().hover, th), active_bg, ta), pal().accent, 0.5 * tp), sc(8));
                }
                if att {
                    fill(dc, r, mix(pal().bg, pal().accent, 0.4), sc(8));
                }
            }
            if i == 0 {
                // the Windows 7 orb: a glass ball that swells with the row and glows under the pointer. On a plain bar
                // (no glass under it) the old four tiles stay: there is no frost for the orb's glow to sit on.
                let size = (icon_px() as f32 * (1.0 + 0.12 * th) * (1.0 - 0.14 * tp) * grow) as i32;
                let r0 = size as f32 / 2.0;
                if glass {
                    // in the content layer, like the icons: the pill's lens has to see it too
                    let phase = (now_ms() % 4_000_000) as f32 * 0.001;
                    start_orb(bits as *mut u32, cr.right, winh, centre, bot - sc(6) - size / 2 + cap_top, r0, th, tp, phase);
                    orb_on = true;
                } else {
                    let t = (size as f32 * 0.42) as i32;
                    let g = sc(1).max(1);
                    let tint = [mix(pal().accent, pal().text, 0.35), mix(pal().accent, pal().text, 0.15), mix(pal().accent, pal().text, 0.15), pal().accent];
                    for (k, (dx, dy)) in [(-1, -1), (0, -1), (-1, 0), (0, 0)].into_iter().enumerate() {
                        let (px, py) = (centre + if dx < 0 { -t - g } else { g }, mid + if dy < 0 { -t - g } else { g });
                        fill(dc, RECT { left: px, top: py, right: px + t, bottom: py + t }, tint[k], sc(3));
                    }
                }
                continue;
            }
            let ic = match b.pin {
                Some(p) => PINS.with_borrow(|pins| pins.get(p).map_or(null_mut(), |p| p.icon)),
                None => b.icon,
            };
            let ic = if ic.is_null() { b.wins.first().map_or(ic, |&w| icon_of(w)) } else { ic }; // a pin whose icon failed to load (#91)
            let key = b.pin.map(|p| -(p as isize) - 1).or_else(|| b.wins.first().map(|&w| w as isize)).unwrap_or(0);
            // squeezes on click, grows in when new, and swells with the lens (see dock_lens)
            let isz = (icon_px() as f32 * (1.0 - 0.18 * tp) * (0.55 + 0.45 * if unfolding() { 1.0 } else { appear(key) }) * if dock() { grow } else { 1.0 }) as i32;
            if !ic.is_null() {
                if dock() {
                    // lifted out of the Dock: upward from a fixed foot, and its place along the row is settled below,
                    // once the biggest icon of the wave is known (the neighbours have to step aside for it)
                    icons.push((isz, centre, bot - sc(6) - isz, ic, i as i32));
                } else {
                    icons.push((isz, x + (l.bw - isz) / 2, mid - isz / 2 - sc(2) - (sc(1) as f32 * th) as i32, ic, i as i32));
                }
            }
            if !b.wins.is_empty() {
                let min = b.wins.iter().all(|&w| IsIconic(w) != 0);
                let pw = sc(6) + (sc(12) as f32 * ta) as i32; // the running-app pill stretches when its window is active
                let py = bot - sc(4);
                let col = if act || att { pal().accent } else if min { mix(pal().dim, pal().bg, 0.45) } else { pal().dim };
                let dcx = if dock() { centre } else { x + l.bw / 2 };
                fill(dc, RECT { left: dcx - pw / 2, top: py, right: dcx + pw / 2, bottom: py + sc(3) }, col, sc(3));
                if b.wins.len() > 1 {
                    // a second, shorter pill: more than one window behind this button
                    fill(dc, RECT { left: dcx + pw / 2 + sc(2), top: py, right: dcx + pw / 2 + sc(5), bottom: py + sc(3) }, col, sc(3));
                }
            }
        }
    });

    // Largest last: a swelling icon sits on top of the neighbours it overlaps, as it does on a Mac.
    icons.sort_by_key(|&(isz, ..)| isz); // a stable sort keeps the row's order at rest
    let mut drawn: Vec<(RECT, i32)> = Vec::new();
    for (isz, centre, iy, ic, slot) in &icons {
        let ix = *centre - isz / 2;
        DrawIconEx(dc, ix, *iy, *ic, *isz, *isz, 0, null_mut(), DI_NORMAL);
        if dock() {
            // a magnified icon reaches above the pill; that part belongs to it for the mouse too (see WM_NCHITTEST)
            let r = RECT { left: ix, top: iy + cap_top, right: ix + isz, bottom: iy + cap_top + isz };
            drawn.push((r, *slot));
        }
    }
    ICON_RECTS.replace(drawn);

    // Follow the lens between the apps and tray, but keep the hairline one pixel wide.
    let divider = l.apps.0 - sc(5);
    let dx = lens_at(lens.as_ref(), divider);
    let half = (sc(9) as f32 * lens_scale(lens.as_ref(), divider)).round() as i32;
    fill(dc, RECT { left: dx, top: mid - half, right: dx + 1, bottom: mid + half }, pal().line, 0);

    m_app = t0.elapsed().as_micros() as u64;
    // tray apps
    SelectObject(dc, f_glyph);
    let open_tf = IsWindowVisible(TRAYFLY.get()) != 0;
    let turn = ease(hv(TF_KEY, open_tf)); // the chevron turns over as the flyout opens, and back
    let (chx, chw) = lens_span(lens.as_ref(), l.apps.0, tray_pitch(), cr.right);
    chevron(dc, chx + chw / 2, mid, (rs(5) as f32 * chw as f32 / tray_pitch().max(1) as f32) as i32, if at_top() { 180.0 } else { 0.0 } + 180.0 * turn, mix(pal().text, pal().accent, turn));
    SelectObject(dc, f_txt);
    let bar = bar_idx();
    TAPPS.with_borrow(|t| {
        for (k, &ix) in bar.iter().enumerate() {
            let (i, ti) = (k + 1, &t[ix]);
            let x = l.apps.0 + i as i32 * tray_pitch();
            // Centre tray icons beside the chevron at rest, then grow upward from their resting baseline.
            let (tx, tw) = lens_span(lens.as_ref(), x, tray_pitch(), cr.right);
            let k2 = tw as f32 / tray_pitch().max(1) as f32;
            let cxt = tx + tw / 2;
            let size = (tray_icon() as f32 * k2) as i32;
            let ty = mid + tray_icon() / 2 - size;
            let t = hv(AURA + i as i32, ti.alert); // the light rises when the app has something unread, and goes the same way
            if t > 0.02 {
                AURAS.with_borrow_mut(|v| v.push((cxt, ty + size / 2, size as f32 / 2.0 + sc(1) as f32, t)));
            }
            if !ti.icon.is_null() {
                DrawIconEx(dc, cxt - size / 2, ty, ti.icon, size, size, 0, null_mut(), DI_NORMAL);
            }
        }
    });

    widgets::paint(dc, l.wid.0, top, bot, cr.right, lens.as_ref());
    // system group: language on its own, then one pill for wifi + volume + battery (like Windows 11: they open one panel)
    paint_pill(dc, &l, hot, f_glyph, |s, len| RECT { left: s, top, right: s + len, bottom: bot });
    m_pill = t0.elapsed().as_micros() as u64;
    let tb = RECT { left: l.sys.0, top, right: l.sys.1, bottom: bot };
    let tg = hv(SYS_GRP, matches!(hot, WIFI_I | VOL_I | BAT_I) || fly::is_open(fly::Kind::Quick) || fly::is_open(fly::Kind::Vol));
    // this group is a row of elements like the app icons, and it goes through the same lens: language, network, speaker,
    // battery - each one grows around its own centre and pushes its neighbours aside
    let (lw, ww, vw) = (rs(SYS_LANG), wifi_w(), rs(SYS_VOL));
    let x = tb.left + lw;
    lens_label(dc, &lang_name(), cell(tb.left, lw), pal().text, lens.as_ref(), f_txt);
    let (nx, nw) = lens_span(lens.as_ref(), x, ww, cr.right);
    net_icon(dc, nx + nw / 2, mid, ((if dock() { sc(22) } else { icon_sc(17) }) as f32 * nw as f32 / ww.max(1) as f32) as i32, f_glyph); // nothing at all on a cable: wifi_w() is 0 then
    let (vol, muted) = VOL.get();
    let vg = if muted || vol == 0 { "\u{E74F}" } else if vol < 34 { "\u{E993}" } else if vol < 67 { "\u{E994}" } else { "\u{E995}" };
    let xv = x + ww;
    SelectObject(dc, f_glyph);
    lens_label(dc, vg, cell(xv, vw), if muted { BAD } else { pal().text }, lens.as_ref(), f_glyph);
    let (pct, ac) = BAT.get();
    if pct >= 0 {
        let (bx, bwide) = lens_span(lens.as_ref(), xv + vw, rs(SYS_BAT), cr.right);
        let k = bwide as f32 / rs(SYS_BAT).max(1) as f32;
        let col = if ac { GOOD } else if pct <= 15 { BAD } else { pal().text };
        let (bw, bh) = ((rs(SYS_BAT_W) as f32 * k) as i32, (rs(11) as f32 * k) as i32);
        let by = mid - bh / 2;
        let x = bx;
        fill(dc, RECT { left: x, top: by, right: x + bw, bottom: by + bh }, col, sc(4)); // outline
        let c = mix(pal().bg, pal().hover, tg);
        fill(dc, RECT { left: x + sc(1), top: by + sc(1), right: x + bw - sc(1), bottom: by + bh - sc(1) }, c, sc(3));
        let fw = ((bw - sc(4)) * pct / 100).max(sc(1));
        fill(dc, RECT { left: x + sc(2), top: by + sc(2), right: x + sc(2) + fw, bottom: by + bh - sc(2) }, col, sc(2));
        fill(dc, RECT { left: x + bw + sc(1), top: by + sc(3), right: x + bw + sc(3), bottom: by + bh - sc(3) }, col, sc(1)); // terminal nub
        lens_label(dc, &format!("{pct}%"), cell(x + bw + sc(8), rs(SYS_BAT_PCT)), pal().text, lens.as_ref(), f_txt);
    }

    // time (semibold) over the date (dimmed); the cell is as wide as the wider line, so both get the same air
    let cb = cell(l.clock.0, l.clock.1 - l.clock.0);
    m_tray = t0.elapsed().as_micros() as u64;
    let (tm, dt) = clock_texts();
    lens_label(dc, &tm, RECT { left: cb.left, top: cb.top, right: cb.right, bottom: mid + sc(1) }, pal().text, lens.as_ref(), f_bold);
    lens_label(dc, &dt, RECT { left: cb.left, top: mid - sc(1), right: cb.right, bottom: cb.bottom }, mix(pal().dim, pal().text, 0.35), lens.as_ref(), f_small);
    }

    let t_draw = t0.elapsed();
    let mut t_frost = t_draw;
    if glass {
        // everything drawn above went through GDI, which may still hold it queued: the pixels are read and written
        // directly below, so flush first
        GdiFlush();
        // the black backdrop becomes the frost: white, a little lighter at the top than at the foot, cool enough to
        // read as glass over a warm desktop. Everything drawn over it keeps a near-opaque alpha, so icons and text
        // stay crisp instead of melting into the desktop.
        let w = cr.right.max(1) as u32;
        let rows = (h.max(1) as u32).saturating_sub(1).max(1);
        // the settings' transparency slider drives the frost itself: the dock has no window alpha of its own
        let op = (i18n::style::bar_opacity() as u32).clamp(30, 100);
        let (top, bot) = (FROST_TOP * op / 100, FROST_BOT * op / 100);
        let (fl, fr, fh) = (pl as f32, pr as f32, h as f32);
        let lift = cap_top.max(0) as u32;
        // while a summoned pill is opening out of the middle, everything is cut at the sheet's edge and fades with it
        let open = sheet();
        for row in 0..winh as u32 {
            for col in bl..br2 {
                let p = &mut *bits.cast::<u32>().add(row as usize * w as usize + col);
                let (x, y) = (col as f32 + 0.5, row);
            // the pill's own outline: anti-aliased here, not by a 1-bit window region (#349). Above the pill there is
            // nothing but the lifted icons, so the outline test only applies to the pill itself.
            let cover = if y < lift { 0.0 } else { capsule_cover(x, (y - lift) as f32 + 0.5, fl, fr, fh) };
            let fade = |v: u32| (v as f32 * cover * open) as u32;
            let (b, g, r) = (*p & 255, (*p >> 8) & 255, (*p >> 16) & 255);
            if r < 12 && g < 12 {
                // the glass: black is its backdrop and the blue channel lifts it (glass_boost), so a highlight stays
                // translucent instead of painting an opaque block over a dark desktop
                if y < lift {
                    *p = 0; // above the pill: see-through, and clicks go to the window behind
                } else {
                    let yy = (y - lift).min(rows);
                    let a = top - (top - bot) * yy / rows;
                    let a = a + ((255 - a) as f32 * (b as f32 / 255.0)) as u32;
                    *p = fade(a) << 24 | fade(a) << 16 | fade(a) << 8 | fade((a + FROST_BLUE).min(255)); // premultiplied frost
                }
            } else {
                // content: opaque, and *not* masked by the pill's outline. A magnified icon rises above the glass and may
                // reach past its rounded ends, and the capsule's edge used to fade it there — a swollen icon looked cut
                // off along the pill's curve. The glass itself keeps its own outline from `cover` above. While the sheet
                // is opening it *is* cut: the icons must not hang in the air beside it.
                let a = (GLASS_INK as f32 * if open < 1.0 { cover } else { 1.0 } * open) as u32;
                let m = |s: u32| (((*p >> s) & 255) * a) / 255;
                *p = a << 24 | m(16) << 16 | m(8) << 8 | m(0);
            }
            }
        }
        GdiFlush();
        t_frost = t0.elapsed();
        // an app with something unread: a faint warm light behind its tray icon, no badge, no motion after the fade
        AURAS.with_borrow(|v| {
            for &(cx, cy, r, t) in v.iter() {
                aura(bits as *mut u32, cr.right, winh, cap_top, cx, cy, r, t, (pl as f32, pr as f32, h as f32));
            }
        });
        let mut wr: RECT = zeroed();
        GetWindowRect(hwnd, &mut wr);
        let (dst, size, src) = (POINT { x: wr.left, y: wr.top }, SIZE { cx: cr.right, cy: winh }, POINT { x: 0, y: 0 });
        let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: 255, AlphaFormat: AC_SRC_ALPHA as u8 };
        let scr = GetDC(null_mut());
        UpdateLayeredWindow(hwnd, scr, &dst, &size, dc, &src, 0, &blend, ULW_ALPHA);
        ReleaseDC(null_mut(), scr);
    } else {
        BitBlt(wdc, 0, 0, cr.right, h, dc, 0, 0, SRCCOPY);
    }
    if log {
        use std::io::Write;
        let t_end = t0.elapsed();
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(std::env::temp_dir().join("topbar-paint.log")) {
            let us = |d: std::time::Duration| d.as_micros() as u64;
            let _ = writeln!(f, "p={:.3} sheet={:.3} setup={} draw={} frost={} out={} total={} app={} pill={} tray={}", BAR_P.get(), sheet(), us(t_setup), us(t_draw), us(t_frost), us(t_end) - us(t_frost), us(t_end), m_app, m_pill, m_tray);
        }
    }
    SelectObject(dc, of);
    SelectObject(dc, old);
    DeleteObject(bmp);
    DeleteDC(dc);
    if glass {
        shadow_follow_span(hwnd, Some((pl, pr)));
    }
    if BUSY.get() {
        SetTimer(hwnd, 4, 16, None); // next animation frame
    } else {
        KillTimer(hwnd, 4);
    }
    // the orb's water: a slow frame every 70 ms while it is on screen (not behind a fullscreen app, bar not hidden).
    // The summoned middle pill skips it: it is up only while the user is using it, and re-drawing the whole bar every
    // 70 ms just to shimmer costs more than the shimmer is worth.
    if orb_on && !FULLSCREEN.load(Relaxed) && BAR_P.get() > 0.99 && !middle() {
        SetTimer(hwnd, 11, 70, None);
    } else {
        KillTimer(hwnd, 11);
    }
    EndPaint(hwnd, &ps);
}

// ---------- input ----------

/// Presses the keys in order, releases them in reverse (e.g. Win+A).
unsafe fn keys(vks: &[u16]) {
    let send = |vk: u16, up: bool| {
        let mut i: INPUT = zeroed();
        i.r#type = INPUT_KEYBOARD;
        i.Anonymous.ki.wVk = vk;
        i.Anonymous.ki.dwFlags = if up { KEYEVENTF_KEYUP } else { 0 };
        SendInput(1, &i, size_of::<INPUT>() as i32);
    };
    vks.iter().for_each(|&v| send(v, false));
    vks.iter().rev().for_each(|&v| send(v, true));
}

/// Releases a Win key with an unassigned key tap before it (so no Start opens): one SendInput call, so no real key lands in
/// between. false = Windows took nothing or only a part.
unsafe fn win_release(vk: u16) -> bool {
    let key = |vk: u16, flags: u32| {
        let mut i: INPUT = zeroed();
        i.r#type = INPUT_KEYBOARD;
        i.Anonymous.ki.wVk = vk;
        i.Anonymous.ki.dwFlags = flags;
        i
    };
    let v = [key(0xE8, 0), key(0xE8, KEYEVENTF_KEYUP), key(vk, KEYEVENTF_KEYUP | KEYEVENTF_EXTENDEDKEY)];
    SendInput(v.len() as u32, v.as_ptr(), size_of::<INPUT>() as i32) == v.len() as u32
}

/// WM_CLOSE. A window of an elevated app ignores it from our normal-rights process (UIPI), so then
/// ask for admin once (UAC) and let an elevated taskkill send the close request.
unsafe fn close_window(w: HWND) {
    if PostMessageW(w, WM_CLOSE, 0, 0) == 0 {
        let mut pid = 0u32;
        GetWindowThreadProcessId(w, &mut pid);
        ShellExecuteW(null_mut(), wide("runas").as_ptr(), wide("taskkill.exe").as_ptr(), wide(&format!("/PID {pid}")).as_ptr(), null(), SW_HIDE);
    }
}

/// App id of the Store app a .lnk of a pin points into (its package folder), None for anything else.
unsafe fn msix_app_id(lnk: &str) -> Option<String> {
    let (family, _) = msix_family(&lnk_target(&wide(lnk)))?;
    let prefix = format!("{family}!").to_lowercase();
    fly::apps_folder().into_iter().map(|a| a.1).find(|id| id.to_lowercase().starts_with(&prefix))
}

/// Starts a Store app by its app id. false = it did not start (the caller falls back to explorer).
unsafe fn activate_app(aumid: &str) -> bool {
    use windows::Win32::UI::Shell::{ACTIVATEOPTIONS, ApplicationActivationManager, IApplicationActivationManager};
    CoCreateInstance::<_, IApplicationActivationManager>(&ApplicationActivationManager, None, CLSCTX_ALL)
        .and_then(|m| m.ActivateApplication(PCWSTR(wide(aumid).as_ptr()), PCWSTR::null(), ACTIVATEOPTIONS(0)))
        .is_ok()
}

/// Opens a file, shortcut, URI or program with the desktop user's normal token: the bar itself may run elevated (see the
/// launcher), and everything started from it must not inherit that.
unsafe fn open(path: &[u16]) {
    let n = path.iter().position(|&c| c == 0).unwrap_or(path.len());
    let p = String::from_utf16_lossy(&path[..n]);
    // the bar never takes the foreground (WS_EX_NOACTIVATE), so what it starts (via explorer / runas) may not come to the
    // front either; it did get the click, which lets it hand that right on (#207)
    AllowSetForegroundWindow(u32::MAX); // ASFW_ANY
    if p.to_lowercase().ends_with(".lnk") {
        bump(&p);
    }
    if p.to_lowercase().starts_with("ms-settings:") {
        return winrust_common::settings::open(&p); // needs Explorer as shell: it is started for the time Settings is open
    }
    // Store (MSIX) apps: by app id through the activation manager. A path into the protected package folder ("no app
    // associated") and shell:AppsFolder via explorer ("class not registered" when Explorer is not the shell) both fail.
    let aumid = if p.to_lowercase().starts_with(r"shell:appsfolder\") { Some(p[r"shell:appsfolder\".len()..].to_string()) } else { msix_app_id(&p) };
    if aumid.is_some_and(|id| activate_app(&id)) {
        return;
    }
    // A program is a path to Explorer, and Explorer is not the shell on a WinRust machine: `explorer.exe wt.exe` only
    // opens a folder window, so the Win+X "Terminal" item showed the file manager and a task manager never started.
    if winrust_common::launch::is_program(&p) {
        winrust_common::launch::program(&p);
        return;
    }
    // Everything else through explorer.exe: it hands paths, shortcuts, shell addresses and URIs to the shell with the
    // desktop user's normal token. ShellExecuteW from here would inherit this bar's admin rights, and an elevated app
    // cannot receive files dragged in from normal windows (UIPI), and PrtSc / Win+Shift+S (ms-screenclip:) do not work
    // when started elevated. With an argument and no explorer shell running, explorer.exe hands the target to its COM
    // host and does not become a shell or raise a taskbar.
    if Command::new("explorer.exe").arg(&p).spawn().is_err() {
        ShellExecuteW(null_mut(), wide("open").as_ptr(), wide(&p).as_ptr(), null(), null(), SW_SHOWNORMAL);
    }
}

/// Starts the disk cleaner (rs-du, installed next to the task manager) elevated: it reads the raw volume.
/// Right-click menu of an app button, like the Windows taskbar's jump list: pin / unpin, close, end process.
fn wstr_of(w: &[u16]) -> String {
    String::from_utf16_lossy(&w[..w.iter().position(|&c| c == 0).unwrap_or(w.len())])
}

/// "1 окно", "3 окна", "5 окон"; "1 window", "2 windows"; "3 个窗口" (no plural in Chinese).
fn windows_ru(n: usize) -> String {
    use i18n::Lang;
    let w = match lang!() {
        Lang::En | Lang::Cs => if n == 1 { "window" } else { "windows" },
        Lang::Pt => if n == 1 { "janela" } else { "janelas" },
        Lang::Ja => "ウィンドウ",
        Lang::Zh => "个窗口",
        Lang::Ru => match (n % 10, n % 100) {
            (1, x) if x != 11 => "окно",
            (2..=4, x) if !(12..=14).contains(&x) => "окна",
            _ => "окон",
        },
    };
    format!("{n} {w}")
}

/// Right-click menu of an app button, like the Windows 11 jump list: the app on top, its windows (when there are several),
/// open / pin / Start, then close and end process in red.
unsafe fn app_menu(hwnd: HWND, h: i32) {
    #[derive(Clone, Copy)]
    enum A {
        Win(HWND),
        Open,
        Pin,
        Left,
        Right,
        Start,
        Monitor,
        Close,
        Kill,
    }
    let (wins, pin, bicon) = BTNS.with_borrow(|b| b.get(h as usize).map(|b| (b.wins.clone(), b.pin, b.icon)).unwrap_or((vec![], None, null_mut())));
    let exe = wins.first().map(|&w| exe_of(w)).unwrap_or_default();
    let (lnk, picon) = pin.and_then(|p| PINS.with_borrow(|p2| p2.get(p).map(|x| (wstr_of(&x.lnk), x.icon)))).unwrap_or_default();
    let launch = if lnk.is_empty() { exe.clone() } else { lnk.clone() };
    let stem = std::path::Path::new(&launch).file_stem().unwrap_or_default().to_string_lossy().to_string();
    let name: String = stem.chars().take(1).flat_map(char::to_uppercase).chain(stem.chars().skip(1)).collect();
    let sub = match (wins.len(), pin.is_some()) {
        (0, _) => t!("Закреплено · не запущено", "Pinned · not running", ja: "固定済み · 未起動", pt: "Fixado · não está em execução", zh: "已固定 · 未运行").to_string(),
        (n, true) => tf!("Закреплено · {}", "Pinned · {}", ja: "固定済み · {}", pt: "Fixado · {}", zh: "已固定 · {}", windows_ru(n)),
        (n, false) => tf!("Запущено · {}", "Running · {}", ja: "実行中 · {}", pt: "Em execução · {}", zh: "运行中 · {}", windows_ru(n)),
    };
    let icon = if picon.is_null() { bicon } else { picon };
    let mut items: Vec<(fly::MItem, A)> = Vec::new();
    if wins.len() > 1 {
        for &w in wins.iter().take(6) {
            let mut b = [0u16; 256];
            let n = GetWindowTextW(w, b.as_mut_ptr(), 256).max(0) as usize;
            items.push((fly::MItem { icon: icon_of(w), ..fly::MItem::new(String::from_utf16_lossy(&b[..n])) }, A::Win(w)));
        }
    }
    if !launch.is_empty() {
        let it = fly::MItem::new(if wins.is_empty() { t!("Открыть", "Open", ja: "開く", pt: "Abrir", zh: "打开") } else { t!("Новое окно", "New window", ja: "新しいウィンドウ", pt: "Nova janela", zh: "新建窗口") });
        items.push((if items.is_empty() { it } else { it.sep() }, A::Open));
    }
    if pin.is_some() {
        items.push((fly::MItem::new(t!("Открепить от панели", "Unpin from the bar", ja: "バーから固定を外す", pt: "Desafixar da barra", zh: "从任务栏取消固定")), A::Pin));
    } else if !exe.is_empty() {
        items.push((fly::MItem::new(t!("Закрепить на панели", "Pin to the bar", ja: "バーに固定する", pt: "Fixar na barra", zh: "固定到任务栏")), A::Pin));
    }
    if let Some(p) = pin.filter(|_| !lnk.is_empty()) {
        let n = PINS.with_borrow(|p| p.len());
        if p > 0 {
            items.push((fly::MItem::new(if vert() { t!("Выше", "Move up", ja: "上へ移動", pt: "Mover para cima", zh: "上移") } else { t!("Сдвинуть влево", "Move left", ja: "左へ移動", pt: "Mover para a esquerda", zh: "左移") }), A::Left));
        }
        if p + 1 < n {
            items.push((fly::MItem::new(if vert() { t!("Ниже", "Move down", ja: "下へ移動", pt: "Mover para baixo", zh: "下移") } else { t!("Сдвинуть вправо", "Move right", ja: "右へ移動", pt: "Mover para a direita", zh: "右移") }), A::Right));
        }
    }
    if !launch.is_empty() {
        let s = fly::start_pinned(&launch);
        items.push((fly::MItem::new(if s { t!("Убрать из Пуска", "Remove from Start", ja: "スタートから削除", pt: "Remover do Iniciar", zh: "从开始菜单移除") } else { t!("Добавить в Пуск", "Add to Start", ja: "スタートに追加", pt: "Adicionar ao Iniciar", zh: "添加到开始菜单") }), A::Start));
    }
    if !wins.is_empty() {
        if GetSystemMetrics(SM_CMONITORS) > 1 {
            items.push((fly::MItem::new(t!("На следующий монитор", "Move to the next monitor", ja: "次のモニターへ移動", pt: "Mover para o próximo monitor", zh: "移到下一个显示器")), A::Monitor));
        }
        items.push((fly::MItem::new(if wins.len() > 1 { t!("Закрыть все окна", "Close all windows", ja: "すべてのウィンドウを閉じる", pt: "Fechar todas as janelas", zh: "关闭所有窗口") } else { t!("Закрыть окно", "Close window", ja: "ウィンドウを閉じる", pt: "Fechar janela", zh: "关闭窗口") }).hint("Alt+F4").sep(), A::Close));
        items.push((fly::MItem::new(t!("Завершить процесс", "End process", ja: "プロセスを終了", pt: "Finalizar processo", zh: "结束进程")).danger(), A::Kill));
    }
    let acts: Vec<A> = items.iter().map(|x| x.1).collect();
    let items = items.into_iter().map(|x| x.0).collect();
    let first_pid = wins.first().map_or(0, |&w| { let mut pid = 0; GetWindowThreadProcessId(w, &mut pid); pid });
    fly::menu(tip_cx(&bar_layout(hwnd), h), Some((icon, "", name, sub)), items, move |i| {
        match acts.get(i).copied() {
            Some(A::Win(w)) => {
                bring(w);
            }
            Some(A::Open) => open(&wide(&launch)),
            Some(A::Pin) => {
                // by path, not by the index seen when the menu opened: PINS may have changed meanwhile
                match PINS.with_borrow(|p| p.iter().position(|x| !lnk.is_empty() && wstr_of(&x.lnk) == lnk)) {
                    Some(p) => unpin(p),
                    None if lnk.is_empty() => pin_exe(&exe, &proc_args(first_pid)),
                    None => {}
                }
                refresh_buttons(); // the buttons hold indices into PINS: a stale one would index past the end on the next paint
            }
            Some(a @ (A::Left | A::Right)) => {
                // by path again; the new order is saved and load_pins takes it
                if let Some(p) = PINS.with_borrow(|p| p.iter().position(|x| wstr_of(&x.lnk) == lnk)) {
                    let to = if matches!(a, A::Left) { p.wrapping_sub(1) } else { p + 1 };
                    if PINS.with_borrow_mut(|v| (to < v.len()).then(|| v.swap(p, to))).is_some() {
                        let pins: Vec<DragButton> = PINS.with_borrow(|v| v.iter().map(|p| DragButton::Pin(p.lnk.clone())).collect());
                        BUTTON_ORDER.with_borrow_mut(|order| {
                            let mut pins = pins.into_iter();
                            for entry in order.iter_mut() { if matches!(entry, DragButton::Pin(_)) { if let Some(pin) = pins.next() { *entry = pin; } } }
                        });
                        save_pin_order();
                        refresh_buttons();
                    }
                }
            }
            Some(A::Start) => fly::start_toggle(&launch),
            Some(A::Monitor) => wins.iter().for_each(|&w| next_monitor(w)),
            Some(A::Close) => wins.iter().for_each(|&w| close_window(w)),
            Some(A::Kill) => {
                let mut pids: Vec<u32> = wins
                    .iter()
                    .map(|&w| {
                        let mut pid = 0u32;
                        GetWindowThreadProcessId(w, &mut pid);
                        pid
                    })
                    .collect();
                pids.sort_unstable();
                pids.dedup(); // several windows of one app: one kill (and at most one UAC prompt), not one per window
                for pid in pids {
                    let p = OpenProcess(1, 0, pid); // PROCESS_TERMINATE; works on elevated apps when the bar itself runs elevated
                    if p.is_null() || TerminateProcess(p, 1) == 0 {
                        ShellExecuteW(null_mut(), wide("runas").as_ptr(), wide("taskkill.exe").as_ptr(), wide(&format!("/F /T /PID {pid}")).as_ptr(), null(), SW_HIDE);
                    }
                    if !p.is_null() {
                        CloseHandle(p);
                    }
                }
            }
            None => {}
        }
        InvalidateRect(BAR.load(Relaxed) as HWND, null(), 0);
    });
}

/// Where a window goes on monitor `to`: the same place as on `from`, pulled in if it would hang over the edge.
fn same_spot(r: RECT, from: [i32; 4], to: [i32; 4]) -> (i32, i32) {
    let (w, h) = (r.right - r.left, r.bottom - r.top);
    let at = |off: i32, len: i32, lo: i32, hi: i32| (lo + off).min(hi - len).max(lo);
    (at(r.left - from[0], w, to[0], to[2]), at(r.top - from[1], h, to[1], to[3]))
}

/// Every monitor (l, t, r, b), left to right.
unsafe fn monitors() -> Vec<[i32; 4]> {
    let mut v = second::others();
    v.push([0, 0, GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)]);
    v.sort_unstable();
    v
}

/// The same spot, as a share of the monitor, on the monitor after the one holding (x, y). None with a single monitor.
fn next_spot((x, y): (i32, i32), mons: &[[i32; 4]]) -> Option<(i32, i32)> {
    let i = mons.iter().position(|m| x >= m[0] && x < m[2] && y >= m[1] && y < m[3])?;
    let (a, b) = (mons[i], *mons.get((i + 1) % mons.len()).filter(|_| mons.len() > 1)?);
    let part = |v: i32, a0: i32, a1: i32, b0: i32, b1: i32| b0 + ((v - a0) as i64 * (b1 - b0) as i64 / (a1 - a0).max(1) as i64) as i32;
    Some((part(x, a[0], a[2], b[0], b[2]), part(y, a[1], a[3], b[1], b[3])))
}

thread_local! { static DRAG_HOOK: Cell<HHOOK> = const { Cell::new(null_mut()) }; }

/// Only while a window is being dragged (#314): a middle click carries the pointer, and the window with it, to the next monitor.
unsafe extern "system" fn drag_hook(n: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    if n >= 0 && (w == WM_MBUTTONDOWN as usize || w == WM_MBUTTONUP as usize) {
        let p = (*(l as *const MSLLHOOKSTRUCT)).pt;
        if let Some((x, y)) = next_spot((p.x, p.y), &monitors()) {
            if w == WM_MBUTTONDOWN as usize {
                SetCursorPos(x, y);
            }
            return 1; // the window under the pointer never sees the click
        }
    }
    CallNextHookEx(null_mut(), n, w, l)
}

unsafe fn drag_watch(on: bool) {
    let old = DRAG_HOOK.replace(null_mut());
    if !old.is_null() {
        UnhookWindowsHookEx(old);
    }
    if on && GetSystemMetrics(SM_CMONITORS) > 1 {
        DRAG_HOOK.set(SetWindowsHookExW(WH_MOUSE_LL, Some(drag_hook), GetModuleHandleW(null()), 0));
    }
}

/// Moves a window to the next monitor, left to right and round again (#314); a maximized one stays maximized.
unsafe fn next_monitor(w: HWND) {
    let mons = monitors();
    let mut mi: MONITORINFO = zeroed();
    mi.cbSize = size_of::<MONITORINFO>() as u32;
    GetMonitorInfoW(MonitorFromWindow(w, MONITOR_DEFAULTTONEAREST), &mut mi);
    let i = mons.iter().position(|m| (m[0], m[1]) == (mi.rcMonitor.left, mi.rcMonitor.top)).unwrap_or(0);
    let (from, to) = (mons[i], mons[(i + 1) % mons.len()]);
    let (zoomed, iconic) = (IsZoomed(w) != 0, IsIconic(w) != 0);
    if zoomed || iconic {
        ShowWindow(w, SW_RESTORE);
    }
    let zoomed = zoomed || IsZoomed(w) != 0; // minimized while maximized
    if iconic && zoomed {
        ShowWindow(w, SW_RESTORE);
    }
    let mut r: RECT = zeroed();
    GetWindowRect(w, &mut r);
    let (x, y) = same_spot(r, from, to);
    SetWindowPos(w, null_mut(), x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
    if zoomed {
        ShowWindow(w, SW_MAXIMIZE);
    }
    bring(w);
}

fn pin_dir() -> PathBuf {
    appdata_file(r"Microsoft\Internet Explorer\Quick Launch\User Pinned\TaskBar")
}

unsafe fn unpin(i: usize) {
    let Some(p) = PINS.with_borrow_mut(|p| (i < p.len()).then(|| p.remove(i))) else { return };
    let n = p.lnk.iter().position(|&c| c == 0).unwrap_or(p.lnk.len());
    // remembered, or the next start would bring it back from the Windows taskbar's list
    let key = pin_key(&p.lnk);
    if !key.0.is_empty() {
        let mut t = std::fs::read_to_string(unpinned_file()).unwrap_or_default();
        t.push_str(&key_line(&key));
        t.push('\n');
        let _ = std::fs::create_dir_all(appdata_file("topbar-taskband"));
        let _ = std::fs::write(unpinned_file(), t);
    }
    let _ = std::fs::remove_file(String::from_utf16_lossy(&p.lnk[..n]));
    DestroyIcon(p.icon);
}

/// Arguments of a shortcut ("" if none).
unsafe fn lnk_args(lnk: &[u16]) -> String {
    (|| -> Option<String> {
        let sl: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        sl.cast::<IPersistFile>().ok()?.Load(PCWSTR(lnk.as_ptr()), STGM(0)).ok()?;
        let mut b = [0u16; 2048];
        sl.GetArguments(&mut b).ok()?;
        Some(wstr_of(&b))
    })()
    .unwrap_or_default()
}

/// What a running process was started with, minus the exe (e.g. `--profile-directory="Profile 2"`).
fn proc_args(pid: u32) -> String {
    if pid == 0 {
        return String::new();
    }
    // the PEB first (microseconds); WMI only for a process that cannot be opened for reading
    let cl = winrust_common::proc::cmdline(pid).or_else(|| wmi::string(r"root\cimv2", &format!("SELECT CommandLine FROM Win32_Process WHERE ProcessId={pid}"), "CommandLine"));
    let cl = cl.map(|c| c.trim().to_string()).unwrap_or_default();
    let rest = match cl.strip_prefix('"') {
        Some(r) => r.split_once('"').map_or("", |x| x.1),
        None => cl.split_once(' ').map_or("", |x| x.1),
    };
    rest.trim().to_string()
}

/// The folder a bar button's pin stands for, when its shortcut points at one (lower-case). None for anything else.
fn pin_folder(h: i32) -> Option<String> {
    let pin = BTNS.with_borrow(|b| b.get(h as usize).and_then(|b| b.pin))?;
    PINS.with_borrow(|p| p.get(pin).and_then(|x| (!x.target.is_empty() && std::path::Path::new(&x.target).is_dir()).then(|| x.target.clone())))
}

/// Pins an app: a shortcut to its exe (with `args`) in the folder where Windows keeps taskbar pins.
/// A dropped .lnk is copied as it is, so its arguments (browser profile) and icon stay. Already pinned (same target and
/// arguments) = nothing.
unsafe fn pin_exe(path: &str, args: &str) {
    let is_lnk = path.to_lowercase().ends_with(".lnk");
    // targets are compared with exe_of(), which is lower-case
    let exe = if is_lnk { lnk_target(&wide(path)) } else { path.to_lowercase() };
    let args = if is_lnk { lnk_args(&wide(path)) } else { args.to_string() };
    let exe = exe.as_str();
    if exe.is_empty() || PINS.with_borrow(|p| p.iter().any(|p| p.target == exe && p.args == args)) {
        return;
    }
    let stem = std::path::Path::new(if is_lnk { path } else { exe }).file_stem().unwrap_or_default().to_string_lossy().to_string();
    let name: String = stem.chars().enumerate().map(|(i, c)| if i == 0 { c.to_ascii_uppercase() } else { c }).collect();
    let _ = std::fs::create_dir_all(pin_dir());
    // a free name: two pins of one exe with different arguments (two browser profiles) must not overwrite each other
    let Some(file) = (1..).map(|n| pin_dir().join(if n == 1 { format!("{name}.lnk") } else { format!("{name} ({n}).lnk") })).find(|p| !p.exists()) else { return };
    let lnk = wide(&file.to_string_lossy());
    let ok = if is_lnk && std::fs::copy(path, &file).is_ok() {
        Some(())
    } else {
        (|| -> Option<()> {
            let sl: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
            sl.SetPath(PCWSTR(wide(exe).as_ptr())).ok()?;
            if !args.is_empty() {
                sl.SetArguments(PCWSTR(wide(&args).as_ptr())).ok()?;
            }
            sl.cast::<IPersistFile>().ok()?.Save(PCWSTR(lnk.as_ptr()), true).ok()
        })()
    };
    if ok.is_some() {
        // pinned again: no longer on the unpinned list
        let line = key_line(&(exe.to_string(), args.to_lowercase()));
        if let Ok(t) = std::fs::read_to_string(unpinned_file()) {
            let _ = std::fs::write(unpinned_file(), t.lines().filter(|l| *l != line).map(|l| format!("{l}\n")).collect::<String>());
        }
        let icon = lnk_icon(&lnk, exe);
        PINS.with_borrow_mut(|p| p.push(Pin { lnk, target: exe.to_string(), args, aumid: String::new(), icon }));
    }
}

/// Files dropped on the bar: on the Start button they are added to Start (the panel opens and the new row pulses),
/// anywhere else they are pinned to the bar.
unsafe fn on_drop(hwnd: HWND, hd: HDROP) {
    let mut pt: POINT = zeroed();
    DragQueryPoint(hd, &mut pt);
    let n = DragQueryFileW(hd, u32::MAX, null_mut(), 0);
    let files: Vec<String> = (0..n)
        .map(|i| {
            let len = DragQueryFileW(hd, i, null_mut(), 0) as usize;
            let mut b = vec![0u16; len + 1];
            DragQueryFileW(hd, i, b.as_mut_ptr(), b.len() as u32);
            String::from_utf16_lossy(&b[..len])
        })
        .collect();
    DragFinish(hd);
    let h = hit(hwnd, pt.x, pt.y);
    press(if h == NONE { 0 } else { h });
    if h == 0 {
        let added: Vec<&String> = files.iter().filter(|f| fly::start_pin(f)).collect();
        let name = |p: &str| std::path::Path::new(p).file_stem().unwrap_or_default().to_string_lossy().to_string();
        if !fly::is_open(fly::Kind::Start) {
            fly::toggle(fly::Kind::Start);
        }
        fly::note(&match added.len() {
            0 => "Already in Start".to_string(),
            1 => format!("Added to Start: {}", name(added[0])),
            n => format!("Added {n} items to Start"),
        });
    } else {
        files.iter().for_each(|f| pin_exe(f, ""));
        refresh_buttons();
    }
    InvalidateRect(hwnd, null(), 0);
}

/// The junk remover (purge, installed on request): lists what it would delete and asks for YES in its own elevated console.
pub(crate) fn purge_installed() -> bool {
    std::env::var_os("ProgramFiles").is_some_and(|pf| PathBuf::from(pf).join(r"purge\purge.exe").is_file())
}

unsafe fn open_purge() {
    if let Some(pf) = std::env::var_os("ProgramFiles") {
        let exe = PathBuf::from(pf).join(r"purge\purge.exe");
        ShellExecuteW(null_mut(), wide("runas").as_ptr(), wide(&exe.to_string_lossy()).as_ptr(), wide("--ask").as_ptr(), null(), SW_SHOWNORMAL);
    }
}

unsafe fn open_cleaner() {
    let Some(pf) = std::env::var_os("ProgramFiles") else { return };
    let exe = PathBuf::from(pf).join(r"rtaskmgr\rs-du.exe");
    if exe.is_file() {
        ShellExecuteW(null_mut(), wide("runas").as_ptr(), wide(&exe.to_string_lossy()).as_ptr(), wide("C: --clean --ask").as_ptr(), null(), SW_SHOWNORMAL);
    }
}

/// The window of the running rs-launcher, if any (Run mode and the Alt+Space hotkey are its own).
unsafe extern "system" fn find_launcher(h: HWND, lp: LPARAM) -> i32 {
    let mut cls = [0u16; 32];
    let n = GetClassNameW(h, cls.as_mut_ptr(), 32).max(0) as usize;
    if String::from_utf16_lossy(&cls[..n]) == "rs_launcher" {
        *(lp as *mut HWND) = h;
        return 0;
    }
    1
}

/// Right click on Start: the Win+X menu (Explorer's own is gone with the bar).
unsafe fn start_menu() {
    let bar = BAR.load(Relaxed) as HWND;
    // (label in ru/en/ja/pt/zh, target); "!" targets are actions of ours, the rest goes through `open`
    let tools: [(&str, &str, &str, &str, &str, &str); 18] = [
        ("Центр мобильности", "Mobility Center", "モビリティ センター", "Central de Mobilidade", "移动中心", "mblctr.exe"),
        ("Приложения и возможности", "Apps and Features", "アプリと機能", "Aplicativos e Recursos", "应用和功能", "ms-settings:appsfeatures"),
        ("Электропитание", "Power Options", "電源オプション", "Opções de Energia", "电源选项", "powercfg.cpl"),
        ("Просмотр событий", "Event Viewer", "イベント ビューアー", "Visualizador de Eventos", "事件查看器", "eventvwr.msc"),
        ("Система", "System", "システム", "Sistema", "系统", "ms-settings:about"),
        ("Диспетчер устройств", "Device Manager", "デバイス マネージャー", "Gerenciador de Dispositivos", "设备管理器", "devmgmt.msc"),
        ("Сетевые подключения", "Network Connections", "ネットワーク接続", "Conexões de Rede", "网络连接", "ms-settings:network"),
        ("Управление дисками", "Disk Management", "ディスクの管理", "Gerenciamento de Disco", "磁盘管理", "diskmgmt.msc"),
        ("Управление компьютером", "Computer Management", "コンピューターの管理", "Gerenciamento do Computador", "计算机管理", "compmgmt.msc"),
        ("Терминал", "Terminal", "ターミナル", "Terminal", "终端", "!term"),
        ("Диспетчер задач", "Task Manager", "タスク マネージャー", "Gerenciador de Tarefas", "任务管理器", "taskmgr.exe"),
        ("Параметры", "Settings", "設定", "Configurações", "设置", "ms-settings:"),
        ("Проводник", "File Explorer", "エクスプローラー", "Explorador de Arquivos", "文件资源管理器", "shell:MyComputerFolder"),
        ("Выполнить", "Run", "ファイル名を指定して実行", "Executar", "运行", "!run"),
        ("Рабочий стол", "Desktop", "デスクトップ", "Área de Trabalho", "桌面", "!desktop"),
        ("Представление задач", "Task View", "タスク ビュー", "Visão de Tarefas", "任务视图", "!taskview"),
        // the two entries the launchpad dropped with the old Start panel's footer
        ("Магазин модов", "Mod store", "MOD ストア", "Loja de mods", "模组商店", "!store"),
        ("Перезагрузить в…", "Restart to…", "再起動先…", "Reiniciar em…", "重启到…", "!restartmenu"),
    ];
    let power = [("Блокировка", "Lock", "ロック", "Bloquear", "锁定", "!lock"), ("Сон", "Sleep", "スリープ", "Suspender", "睡眠", "!sleep"), ("Гибернация", "Hibernate", "休止状態", "Hibernar", "休眠", "!hibernate"), ("Перезагрузка", "Restart", "再起動", "Reiniciar", "重启", "!restart"), ("Завершение работы", "Shut down", "シャットダウン", "Desligar", "关机", "!shutdown")];
    let mut items = Vec::new();
    let mut targets = Vec::new();
    for (i, (ru, en, ja, pt, zh, to)) in tools.iter().chain(power.iter()).enumerate() {
        let it = fly::MItem::new(t!(*ru, *en, ja: *ja, pt: *pt, zh: *zh));
        items.push(if i == tools.len() { it.sep() } else { it });
        targets.push(*to);
    }
    let head = (null_mut(), "\u{E700}", t!("Пуск", "Start", ja: "開始", pt: "Iniciar", zh: "启动").to_string(), String::new());
    fly::menu(tip_cx(&bar_layout(bar), 0), Some(head), items, move |i| {
        let Some(&to) = targets.get(i) else { return };
        let quiet = |c: &mut Command| { let _ = c.creation_flags(NO_WINDOW).spawn(); };
        match to {
            "!term" => {
                let wt = std::env::var_os("LOCALAPPDATA").map(|b| PathBuf::from(b).join(r"Microsoft\WindowsApps\wt.exe")).filter(|p| p.is_file());
                open(&wide(if wt.is_some() { "wt.exe" } else { "powershell.exe" }));
            }
            "!run" => run_box(),
            "!desktop" => winrust_common::desktop::toggle(),
            "!taskview" => keys(&[VK_LWIN, VK_TAB]), // virtual desktops (#83)
            "!store" => {
                fly::open_store(); // the mod store lives in rust-search: it may not be installed
            }
            "!restartmenu" => crate::restart_menu(tip_cx(&bar_layout(bar), 0)), // Safe Mode / UEFI: needs a spot on screen
            "!lock" => quiet(Command::new("rundll32.exe").args(["user32.dll,LockWorkStation"])),
            "!sleep" => fly::sleep_now(),
            "!hibernate" => quiet(Command::new("shutdown").arg("/h")),
            "!restart" => quiet(Command::new("shutdown").args(["/r", "/t", "0"])),
            "!shutdown" => quiet(Command::new("shutdown").args(["/s", "/t", "0"])),
            _ => open(&wide(to)),
        }
    });
    // Windows' own letters (#321): Win+X, U, U shuts down
    fly::menu_keys(&["f", "o", "v", "y", "m", "w", "k", "g", "i", "t", "n", "e", "r", "d", "", "", "us", "ur", "uu"]);
}

/// Puts the open, not minimized windows side by side in the work area.
/// A window dropped with the pointer on the screen edge snaps (Windows 11 style): left / right edge = that half of the monitor's
/// work area, top edge = maximized. Only resizable windows; without Explorer nothing else does this.
unsafe extern "system" fn snap_proc(_: windows_sys::Win32::UI::Accessibility::HWINEVENTHOOK, ev: u32, w: HWND, id: i32, _: i32, _: u32, _: u32) {
    if id != 0 || w.is_null() {
        return;
    }
    drag_watch(ev == 0x000A);
    if ev == 0x000A {
        // the drag starts: its size, so that the end can tell a move (magnet) from a resize (left alone)
        let r = frame(w);
        DRAG_SIZE.set((r.right - r.left, r.bottom - r.top));
        return;
    }
    if IsWindowVisible(w) == 0 || IsZoomed(w) != 0 {
        return;
    }
    if stick() && !edge_snap(w) {
        let r = frame(w);
        if DRAG_SIZE.get() == (r.right - r.left, r.bottom - r.top) {
            magnet_window(w, r);
        }
        return;
    }
    if GetWindowLongW(w, GWL_STYLE) as u32 & WS_THICKFRAME == 0 {
        return;
    }
    let mut pt: POINT = zeroed();
    GetCursorPos(&mut pt);
    let mon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
    let mut mi: MONITORINFO = zeroed();
    mi.cbSize = size_of::<MONITORINFO>() as u32;
    if GetMonitorInfoW(mon, &mut mi) == 0 {
        return;
    }
    let (m, a) = (mi.rcMonitor, mi.rcWork);
    let half = (a.right - a.left) / 2;
    if pt.y <= m.top + 1 {
        ShowWindow(w, SW_MAXIMIZE);
    } else if pt.x <= m.left + 1 {
        SetWindowPos(w, null_mut(), a.left, a.top, half, a.bottom - a.top, SWP_NOZORDER | SWP_NOACTIVATE);
    } else if pt.x >= m.right - 2 {
        SetWindowPos(w, null_mut(), a.left + half, a.top, half, a.bottom - a.top, SWP_NOZORDER | SWP_NOACTIVATE);
    }
}

// ---------- window magnet (#133): a dragged window that ends near a screen edge or another window's edge sticks to it ----------

thread_local! {
    static DRAG_SIZE: Cell<(i32, i32)> = const { Cell::new((0, 0)) };
}
static STICK: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0xFF); // 0 off, 1 on, 0xFF not read yet

fn stick_file() -> PathBuf {
    appdata_file("topbar-stick.txt")
}

pub(crate) fn stick() -> bool {
    if STICK.load(Relaxed) == 0xFF {
        STICK.store(std::fs::read_to_string(stick_file()).is_ok_and(|s| s.trim() == "1") as u8, Relaxed);
    }
    STICK.load(Relaxed) == 1
}

pub(crate) fn set_stick(on: bool) {
    STICK.store(on as u8, Relaxed);
    let _ = std::fs::write(stick_file(), if on { "1" } else { "0" });
}

/// Would the edge snap above take this drop (the pointer on a screen edge)?
unsafe fn edge_snap(w: HWND) -> bool {
    let mut pt: POINT = zeroed();
    GetCursorPos(&mut pt);
    let mut mi: MONITORINFO = zeroed();
    mi.cbSize = size_of::<MONITORINFO>() as u32;
    GetMonitorInfoW(MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST), &mut mi) != 0
        && GetWindowLongW(w, GWL_STYLE) as u32 & WS_THICKFRAME != 0
        && (pt.y <= mi.rcMonitor.top + 1 || pt.x <= mi.rcMonitor.left + 1 || pt.x >= mi.rcMonitor.right - 2)
}

/// The window's visible frame (without the invisible resize borders Windows 10/11 add around it).
unsafe fn frame(w: HWND) -> RECT {
    let mut r: RECT = zeroed();
    if DwmGetWindowAttribute(w, 9, &mut r as *mut _ as *mut _, size_of::<RECT>() as u32) != 0 {
        GetWindowRect(w, &mut r); // DWMWA_EXTENDED_FRAME_BOUNDS failed
    }
    r
}

/// How far to move `r` so that its nearest edge within `d` px lands on one of the edges (0 when none is that close).
/// `xs`/`ys`: the vertical / horizontal lines it may stick to.
fn magnet(r: RECT, xs: &[i32], ys: &[i32], d: i32) -> (i32, i32) {
    let best = |a: i32, b: i32, es: &[i32]| es.iter().flat_map(|&e| [e - a, e - b]).filter(|v| v.abs() <= d).min_by_key(|v| v.abs()).unwrap_or(0);
    (best(r.left, r.right, xs), best(r.top, r.bottom, ys))
}

unsafe fn magnet_window(w: HWND, r: RECT) {
    let mut mi: MONITORINFO = zeroed();
    mi.cbSize = size_of::<MONITORINFO>() as u32;
    if GetMonitorInfoW(MonitorFromWindow(w, MONITOR_DEFAULTTONEAREST), &mut mi) == 0 {
        return;
    }
    let a = mi.rcWork;
    let (mut xs, mut ys) = (vec![a.left, a.right], vec![a.top, a.bottom]);
    // the other windows' edges: only those beside this one (overlapping along the other axis), so a far window does not pull
    let mut v: Vec<HWND> = Vec::new();
    EnumWindows(Some(collect), &mut v as *mut _ as LPARAM);
    for o in v.into_iter().filter(|&o| o != w && IsIconic(o) == 0 && IsZoomed(o) == 0) {
        let f = frame(o);
        if f.top < r.bottom && f.bottom > r.top {
            xs.extend([f.left, f.right]);
        }
        if f.left < r.right && f.right > r.left {
            ys.extend([f.top, f.bottom]);
        }
    }
    let (dx, dy) = magnet(r, &xs, &ys, sc(14));
    if (dx, dy) != (0, 0) {
        let mut wr: RECT = zeroed();
        GetWindowRect(w, &mut wr);
        SetWindowPos(w, null_mut(), wr.left + dx, wr.top + dy, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
    }
}

/// Win+1..9: opens the n-th app button's pin, or brings its window up (a second press on the only window minimizes it,
/// with several windows each press moves on to the next one).
unsafe fn win_num(n: usize) {
    let Some((wins, pin)) = BTNS.with_borrow(|b| b.get(n + 1).map(|b| (b.wins.clone(), b.pin))) else { return };
    if wins.is_empty() {
        if let Some(l) = pin.and_then(|p| PINS.with_borrow(|p2| p2.get(p).map(|x| x.lnk.clone()))) {
            open(&l);
        }
        return;
    }
    let i = wins.iter().position(|&w| w == GetForegroundWindow());
    let w = i.map_or(wins[0], |i| wins[(i + 1) % wins.len()]);
    if wins.len() == 1 && i.is_some() {
        note_minimize(w);
        ShowWindow(w, SW_MINIMIZE);
    } else {
        bring(w);
    }
}

unsafe fn tile_windows() {
    let wins: Vec<HWND> = BTNS.with_borrow(|b| b.iter().flat_map(|b| b.wins.iter().copied()).filter(|&w| IsIconic(w) == 0).collect());
    if wins.is_empty() {
        return;
    }
    let mut wa: RECT = zeroed();
    SystemParametersInfoW(SPI_GETWORKAREA, 0, &mut wa as *mut _ as *mut _, 0);
    for &w in &wins {
        ShowWindow(w, SW_RESTORE); // a maximized window ignores tiling
    }
    TileWindows(null_mut(), MDITILE_VERTICAL, &wa, wins.len() as u32, wins.as_ptr());
}

unsafe fn click(h: i32, left: bool, mid: bool) {
    match h {
        // left: the language picker; right: straight to the next one (Win+Space is explorer's, gone under rs-shell)
        LANG if left => lang_menu(BAR.load(Relaxed) as HWND),
        LANG => next_lang(BAR.load(Relaxed) as HWND, false),
        WIFI_I => fly::toggle_click(if left { fly::Kind::Quick } else { fly::Kind::Wifi }), // right click: the network list
        VOL_I => fly::toggle_click(fly::Kind::Vol), // the sound popover: small, like the speaker it belongs to
        BAT_I => fly::toggle_click(fly::Kind::Quick),
        CLOCK if left => fly::toggle_click(fly::Kind::Cal),
        CLOCK => {
            // right click: like Windows 11, a menu with the date and time and notification settings (#126)
            let items = vec![
                fly::MItem::new(t!("Настройка даты и времени", "Adjust date and time", ja: "日付と時刻を調整する", pt: "Ajustar data e hora")),
                fly::MItem::new(t!("Параметры уведомлений", "Notification settings", ja: "通知の設定", pt: "Configurações de notificação")),
            ];
            fly::menu(tip_cx(&bar_layout(BAR.load(Relaxed) as HWND), CLOCK), None, items, |i| {
                if i == 0 {
                    // the classic applet opens at once with or without Explorer; the Settings page needs Explorer started first
                    let _ = Command::new("control.exe").arg("timedate.cpl").creation_flags(NO_WINDOW).spawn();
                } else {
                    open(&wide("ms-settings:notifications"));
                }
            });
        }
        SHOWDESK if left => winrust_common::desktop::toggle(),
        KEYB if left => fly::touch_keyboard(),
        TAPP..=-900 => {
            let slot = (h - TAPP) as usize;
            if slot == 0 {
                if left {
                    fly_toggle();
                }
            } else if mid {
                if let Some(k) = bar_idx().get(slot - 1).and_then(|&i| TAPPS.with_borrow(|t| t.get(i).map(|x| x.key.clone()))) {
                    toggle_shown(&k); // back into the flyout
                }
            } else {
                let ti = bar_idx().get(slot - 1).and_then(|&i| TAPPS.with_borrow(|t| t.get(i).map(|x| (x.hwnd, x.uid, x.cb, x.ver))));
                ti.into_iter().for_each(|ti| tray_click(ti, left));
            }
        }
        0 if left => fly::toggle_click(fly::Kind::Start),
        0 => start_menu(),
        1.. => {
            let (wins, lnk) = BTNS.with_borrow(|b| b.get(h as usize).map(|b| (b.wins.clone(), b.pin.and_then(|p| PINS.with_borrow(|p2| p2.get(p).map(|x| x.lnk.clone())))))).unwrap_or_default();
            // a pin whose shortcut points at a folder: the click unfolds it instead of opening a window
            let fold = pin_folder(h).unwrap_or_default();
            match (wins.first(), left) {
                // the macOS gesture: a folder pin unfolds over the bar, whatever windows that folder has open
                (_, true) if !fold.is_empty() => {
                    let bar = BAR.load(Relaxed) as HWND;
                    if vert() {
                        open(&wide(&fold)); // a side bar has no room for an arc over it
                    } else {
                        fan::toggle(tip_cx(&bar_layout(bar), h), &fold);
                    }
                }
                // not running: launch the pinned app (a Store app may have updated since the pins were loaded)
                (None, true) => lnk.iter().for_each(|l| {
                    PINS.with_borrow_mut(|p| p.iter_mut().filter(|x| x.lnk == *l).for_each(|x| x.target = fix_msix_pin(l, &x.target).unwrap_or(std::mem::take(&mut x.target))));
                    open(l)
                }),
                (Some(&w), false) => close_window(w), // right / middle click
                // several windows of one app: pick which one (the same list the right-click menu opens with)
                (Some(_), true) if wins.len() > 1 => {
                    let bar = BAR.load(Relaxed) as HWND;
                    if opt(Opt::ClickPreview) == 0 || !thumbs::show_preview(h, tip_cx(&bar_layout(bar), h)) {
                        app_menu(bar, h); // (#358)
                    }
                }
                (Some(&w), true) => {
                    // like the Windows taskbar: the active app's button minimizes it, a minimized one restores, any other raises
                    let fg = GetForegroundWindow();
                    if wins.contains(&fg) && IsIconic(fg) == 0 {
                        note_minimize(fg);
                        ShowWindow(fg, SW_MINIMIZE);
                    } else {
                        bring(w);
                    }
                }
                _ => {}
            }
        }
        _ => {}
    }
}

#[repr(C)]
struct ShellHookInfo {
    hwnd: HWND,
    rc: RECT,
}

/// HSHELL_GETMINRECT: a window is minimizing / restoring and asks where its taskbar button is: the shrink animation
/// flies there instead of to the bottom left corner of the screen.
unsafe fn min_rect(info: *mut ShellHookInfo, bar: HWND) {
    let (w, l) = ((*info).hwnd, bar_layout(bar));
    let exe = exe_of(w);
    let i = BTNS.with_borrow(|b| b.iter().position(|b| b.wins.contains(&w)).or_else(|| b.iter().position(|b| !exe.is_empty() && b.wins.first().is_some_and(|&x| exe_of(x) == exe))));
    let x = match i {
        Some(i) => l.btn_pos(i as i32),
        None => (l.x0 + l.apps.0) / 2, // no button (yet): the middle of the bar
    };
    if vert() {
        let left = bar_x() + sc(4);
        (*info).rc = RECT { left, top: x, right: left + bar_h() - sc(8), bottom: x + l.bw };
        return;
    }
    let (top, x) = (bar_top() + sc(4), x + bar_x_w().0);
    (*info).rc = RECT { left: x, top, right: x + l.bw, bottom: top + bar_h() - sc(8) };
}

/// Screen x of the middle of a bar element, for its tooltip and menus.
unsafe fn tip_cx(l: &Layout, h: i32) -> i32 {
    // along the bar: screen x for a bottom bar, screen y for a side bar
    (if vert() { 0 } else { bar_x_w().0 }) + match h {
        CLOCK => (l.clock.0 + l.clock.1) / 2,
        SHOWDESK => l.clock.1 + sc(3),
        KEYB => l.pill.0 + sc(16),
        LANG => l.sys.0 + rs(SYS_LANG) / 2,
        WIFI_I => l.sys.0 + rs(SYS_LANG) + wifi_w() / 2,
        VOL_I => l.sys.0 + rs(SYS_LANG) + wifi_w() + rs(SYS_VOL) / 2,
        BAT_I => l.sys.0 + rs(SYS_LANG) + wifi_w() + rs(SYS_VOL) + rs(SYS_BAT) / 2,
        t if (TAPP..TAPP + 100).contains(&t) => l.apps.0 + (t - TAPP) * tray_pitch() + tray_pitch() / 2,
        i => l.btn_pos(i) + l.bw / 2,
    }
}

unsafe fn bar_layout(hwnd: HWND) -> Layout {
    let mut r: RECT = zeroed();
    GetClientRect(hwnd, &mut r);
    layout(if vert() { r.bottom } else { r.right })
}

/// Registers the bar as an appbar with explorer (again after explorer restarts: its list starts empty).
unsafe fn appbar_new(hwnd: HWND) {
    let mut ab: APPBARDATA = zeroed();
    ab.cbSize = size_of::<APPBARDATA>() as u32;
    ab.hWnd = hwnd;
    ab.uCallbackMessage = CALLBACK;
    SHAppBarMessage(ABM_NEW, &mut ab);
    EXP_TRAY.set(tray()[0]);
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg != 0 && msg == SH_MSG.get() {
        if wp == 5 && lp != 0 {
            min_rect(lp as *mut ShellHookInfo, hwnd); // HSHELL_GETMINRECT
            return 1;
        }
        let w = lp as HWND;
        match wp {
            0x8006 => FLASH.with_borrow_mut(|f| if !f.contains(&w) { f.push(w) }), // HSHELL_FLASH
            4 | 0x8004 | 2 => FLASH.with_borrow_mut(|f| f.retain(|&x| x != w)), // activated (HSHELL_WINDOWACTIVATED / RUDEAPPACTIVATED), destroyed
            _ => return 0,
        }
        InvalidateRect(hwnd, null(), 0);
        second::invalidate();
        return 0;
    }
    if msg != 0 && msg == TB_MSG.get() {
        // also our own announce(): act only when explorer's taskbar is a new window (explorer restarted / came back)
        let t = tray()[0];
        if !t.is_null() && t != EXP_TRAY.get() {
            appbar_new(hwnd);
            hide_taskbar();
            place(hwnd);
        }
        return 0;
    }
    match msg {
        WM_PAINT => paint(hwnd),
        WM_ERASEBKGND => return 1,
        WM_TIMER if wp == 2 => {
            KillTimer(hwnd, 2);
            let h = HOT.get();
            if h != NONE && !fly::any_open() {
                let cx = tip_cx(&bar_layout(hwnd), h);
                // an app button with windows shows their live previews (#92), anything else its tip
                if !thumbs::show_preview(h, cx) {
                    thumbs::hide_preview();
                    show_tip(tip_text(h), cx);
                }
            }
        }
        WM_TIMER if wp == 9 => {
            KillTimer(hwnd, 9);
            let h = HOT.get();
            if h >= 1 && !fly::any_open() {
                if let Some(f) = pin_folder(h) {
                    let bar = BAR.load(Relaxed) as HWND;
                    if !vert() && !(fan::is_open() && fan::folder().eq_ignore_ascii_case(&f)) {
                        fan::toggle(tip_cx(&bar_layout(bar), h), &f);
                    }
                }
            }
        }
        // spring-loading: a drag held over a folder pin or a folder tile unfolds it, so the drop can go deeper
        WM_TIMER if wp == 10 => fan::spring(),
        WM_TIMER if wp == 8 => summon_watch(hwnd), // a summoned pill goes away on a click elsewhere or another window in front
        WM_TIMER if wp == 6 => hide_tip(hwnd), // the volume readout after a wheel turn
        WM_TIMER if wp == 3 => fs_update(hwnd),
        WM_TIMER if wp == 7 => {
            KillTimer(hwnd, 7);
            let (tid, before, next) = LANG_TRY.get();
            if GetKeyboardLayout(tid) as usize == before && !EXPLORER_UP.load(Relaxed) {
                // no explorer, so no system switcher to fall back on: ask the app's top-level window as well (some apps
                // only listen there, not on the focused child)
                PostMessageW(app_window(), WM_INPUTLANGCHANGEREQUEST, 0, next as isize);
            } else if GetKeyboardLayout(tid) as usize == before {
                let w = app_window();
                if GetForegroundWindow() != w {
                    force_fg(w); // Win+Space switches the window in front: put the app back there first
                }
                keys(&[VK_LWIN, VK_SPACE]); // the app ignored the request: the system switcher always works (with explorer)
            }
            InvalidateRect(hwnd, null(), 0); // the label shows the new language right away
        }
        WM_TIMER if wp == 4 => {
            InvalidateRect(hwnd, null(), 0);
        }
        WM_TIMER if wp == 5 => bar_step(hwnd),
        SUMMON => summon_toggle(hwnd),
        DISMISS => put_away(hwnd),
        WIN_START => fly::toggle(fly::Kind::Start),
        ALT_TAB => alt_tab(wp == 1),
        WIN_NUM => win_num(wp),
        WIN_X => start_menu(),
        WIN_V => {
            let (x, w) = bar_x_w();
            hist::show(hwnd, x + w / 2);
        }
        0x031D => hist::on_update(hwnd), // WM_CLIPBOARDUPDATE
        NEXT_LANG => next_lang(hwnd, wp == 1),
        TILE_WINDOWS => tile_windows(),
        OPEN_TERMINAL => summon_terminal(),
        ALT_UP if wp == 2 => alt_close(None),
        ALT_UP => alt_done(wp == 1),
        TOAST => {
            let text = notif::FRESH.lock().unwrap().drain(..).map(|n| format!("{}\n{}", n.app, n.text)).collect::<Vec<_>>().join("\n\n");
            if !text.is_empty() && !fly::any_open() {
                show_tip(text, tip_cx(&bar_layout(hwnd), CLOCK));
                SetTimer(hwnd, 6, 6000, None);
            }
        }
        SNIP if wp == 1 && opt(Opt::PrtScRegion) == 0 => screenshot_notice(hwnd),
        SNIP if wp == 2 => clip_notice(hwnd),
        SNIP => clip::start(),
        VOLKEY => {
            if wp == 2 { toggle_mute() } else { add_volume(if wp == 0 { 4 } else { -4 }) }
            KillTimer(hwnd, 2);
            show_tip(vol_tip(), tip_cx(&bar_layout(hwnd), VOL_I));
            SetTimer(hwnd, 6, 1200, None);
            InvalidateRect(hwnd, null(), 0);
        }
        WM_DROPFILES => on_drop(hwnd, wp as HDROP),
        WM_TIMER if wp == 11 => {
            // the orb's water: one more frame, the wave has moved
            InvalidateRect(hwnd, null(), 0);
        }
        WM_TIMER if wp == 8 => {
            // window events since the last look (win_event): one refresh for the whole burst
            KillTimer(hwnd, 8);
            WIN_DIRTY.set(false);
            hide_taskbar_if_shown();
            refresh_windows();
            repaint_if_changed(hwnd, false);
        }
        WM_TIMER => {
            hide_taskbar_if_shown();
            if work_area_drifted() && may_fix_drift() { place(hwnd); }
            self_heal_switcher(); // a switcher flag left set would make Enter dead in every program
            refresh_status();
            if widgets::poll() {
                // a mod's widget text changed (a file date check, once a second); this tick may run on another window
                InvalidateRect(BAR.load(Relaxed) as HWND, null(), 0);
            }
            if TICK.get() % 5 == 0 {
                refresh_windows(); // safety net for a window event the hook did not report
            }
            fs_update(hwnd); // style switches (auto-hide, dock) take effect without a window event
            drag_hover(hwnd);
            keep_in_place(hwnd);
            repaint_if_changed(hwnd, true);
        }
        WM_NCHITTEST if dock() => {
            // the pill's rounded ends are see-through: a click there belongs to whatever is behind the bar
            let (sx, sy) = ((lp & 0xffff) as i16 as i32, ((lp >> 16) & 0xffff) as i16 as i32);
            let mut wr: RECT = zeroed();
            GetWindowRect(hwnd, &mut wr);
            let (w, h, lift) = ((wr.right - wr.left) as f32, (wr.bottom - wr.top) as f32, dock_lift());
            let (pl, pr) = pill_span(w as i32);
            let (x, y) = ((sx - wr.left) as f32 + 0.5, (sy - wr.top) as f32 + 0.5);
            let cap_h = h - lift as f32;
            let inside = y >= lift as f32 && capsule_cover(x, y - lift as f32, pl as f32, pr as f32, cap_h) > 0.0;
            // above the pill there is only the room a magnified icon reaches into: that part of the icon is still its own
            let on_icon = ICON_RECTS.with_borrow(|v| {
                v.iter().any(|&(r, _)| {
                    let (rx, ry) = ((sx - wr.left) as i32, (sy - wr.top) as i32);
                    rx >= r.left && rx < r.right && ry >= r.top && ry < r.bottom
                })
            });
            return if inside || on_icon { HTCLIENT as isize } else { HTTRANSPARENT as isize };
        }
        WM_MOUSEMOVE => {
            let x = (lp & 0xffff) as i16 as i32;
            let y = (lp >> 16) as i16 as i32;
            BUTTON_DRAG.with_borrow_mut(|d| if let Some(d) = d { if (x - d.start_x).abs() >= sc(4) || (y - d.start_y).abs() >= sc(4) { d.moved = true; } });
            // a tray icon dragged across the bar: the chevron lights up as the drop target while the pointer is on it
            let tray_drag = BDRAG.with_borrow_mut(|d| d.as_mut().map(|d| {
                if (x - d.x).abs() >= sc(4) || (y - d.y).abs() >= sc(4) {
                    d.moved = true;
                }
                d.moved
            }));
            if tray_drag == Some(true) {
                let over = hit(hwnd, x, y) == TAPP || over_fly(hwnd, x, y);
                let want = if over { TAPP } else { NONE };
                if HOT.replace(want) != want {
                    InvalidateRect(hwnd, null(), 0);
                }
                second::invalidate();
                return 0;
            }
            let moving = BUTTON_DRAG.with_borrow(|d| d.as_ref().filter(|d| d.moved).map(|d| d.button.clone()));
            if let Some(from) = moving {
                if let Some(to) = drag_target(hwnd, x, y) { reorder_buttons(from, to); }
                hide_tip(hwnd);
                InvalidateRect(hwnd, null(), 0);
                return 0;
            }
            let h = hit(hwnd, (lp & 0xffff) as i16 as i32, (lp >> 16) as i16 as i32);
            let mut tme = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
            TrackMouseEvent(&mut tme);
            if HOT.replace(h) != h {
                hide_tip(hwnd);
                KillTimer(hwnd, 9);
                if h != NONE && h >= 1 && pin_folder(h).is_some() {
                    SetTimer(hwnd, 9, 340, None); // a folder pin: unfold it instead of the tooltip
                } else if h != NONE {
                    SetTimer(hwnd, 2, 450, None);
                }
                InvalidateRect(hwnd, null(), 0);
            } else if dock() {
                // the lens follows the pointer everywhere on the pill — icons, the tray, the volume glyph, the clock —
                // not only over an app button: without this the right side only moved on the 70 ms water frames, which
                // read as a stepping lens
                InvalidateRect(hwnd, null(), 0);
            }
        }
        WM_MOUSELEAVE => {
            hide_tip(hwnd);
            KillTimer(hwnd, 9);
            HOT.set(-1);
            InvalidateRect(hwnd, null(), 0);
        }
        WM_MOUSEWHEEL => {
            add_volume(if (wp >> 16) as i16 > 0 { 2 } else { -2 }); // wheel anywhere on the bar = volume
            press(VOL_I); // the speaker flashes so it is clear what the wheel changed
            KillTimer(hwnd, 2);
            if !fly::any_open() {
                show_tip(vol_tip(), tip_cx(&bar_layout(hwnd), VOL_I)); // and the level shows above it for a moment
                SetTimer(hwnd, 6, 1200, None);
            }
            InvalidateRect(hwnd, null(), 0);
        }
        WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN => {
            let x = (lp & 0xffff) as i16 as i32;
            let y = (lp >> 16) as i16 as i32;
            let h = hit(hwnd, x, y);
            if msg == WM_LBUTTONDOWN {
                // a click on the bar folds an open fan, unless it is the very pin that opened it (that one toggles)
                if fan::is_open() && !pin_folder(h).is_some_and(|f| f.eq_ignore_ascii_case(&fan::folder())) {
                    fan::close();
                }
                if let Some(button) = button_key(h) {
                    BUTTON_DRAG.set(Some(ButtonDrag { button, start_x: x, start_y: y, moved: false }));
                    SetCapture(hwnd);
                    hide_tip(hwnd);
                    press(h);
                    InvalidateRect(hwnd, null(), 0);
                    return 0;
                }
                if let Some((t, key)) = tray_at(h) {
                    // a tray icon: it may be dragged onto the chevron, so the click waits for the release
                    BDRAG.set(Some(TrayDrag { t, key, x, y, moved: false }));
                    SetCapture(hwnd);
                    hide_tip(hwnd);
                    press(h);
                    InvalidateRect(hwnd, null(), 0);
                    return 0;
                }
            }
            let x = if vert() { (lp >> 16) as i16 as i32 } else { x }; // position along the bar
            hide_tip(hwnd);
            thumbs::hide_preview();
            if h != NONE {
                press(h);
            }
            if h == NONE && msg == WM_RBUTTONDOWN {
                fly::context_menu(x); // right click on an empty spot
            } else if h >= 1 && msg == WM_RBUTTONDOWN {
                app_menu(hwnd, h);
            } else {
                click(h, msg == WM_LBUTTONDOWN, msg == WM_MBUTTONDOWN);
            }
            InvalidateRect(hwnd, null(), 0);
        }
        WM_LBUTTONUP => {
            // take first: ReleaseCapture sends WM_CAPTURECHANGED, which otherwise clears the drag before we read it
            let tdrag = BDRAG.take();
            if let Some(d) = tdrag {
                ReleaseCapture();
                let (x, y) = ((lp & 0xffff) as i16 as i32, (lp >> 16) as i16 as i32);
                let target = hit(hwnd, x, y);
                if d.moved && (target == TAPP || over_fly(hwnd, x, y)) {
                    toggle_shown(&d.key); // dragged onto the chevron or the open panel: back into the overflow
                } else if !d.moved {
                    tray_click(d.t, true); // a plain click still opens the app, as it did on press before
                }
                HOT.set(NONE);
                KillTimer(hwnd, 9);
                hide_tip(hwnd); // the drop target's highlight goes
                InvalidateRect(hwnd, null(), 0);
                second::invalidate();
                return 0;
            }
            let drag = BUTTON_DRAG.take();
            if let Some(drag) = drag {
                ReleaseCapture();
                let target = hit(hwnd, (lp & 0xffff) as i16 as i32, (lp >> 16) as i16 as i32);
                if drag.moved {
                    if let Some(to) = drag_target(hwnd, (lp & 0xffff) as i16 as i32, (lp >> 16) as i16 as i32) { reorder_buttons(drag.button, to); }
                    save_button_order();
                } else if button_key(target).as_ref() == Some(&drag.button) {
                    click(target, true, false);
                }
                InvalidateRect(hwnd, null(), 0);
            }
        }
        WM_CAPTURECHANGED => {
            BDRAG.take();
            if BUTTON_DRAG.take().is_some_and(|d| d.moved) {
                save_button_order();
            }
        }
        CALLBACK => {
            if wp == ABN_FULLSCREENAPP as usize {
                fs_update(hwnd);
            } else if wp == ABN_POSCHANGED as usize && may_fix_drift() {
                place(hwnd);
            }
        }
        WM_DISPLAYCHANGE => place(hwnd),
        WM_SETTINGCHANGE if wp == SPI_SETWORKAREA as usize => {
            if work_area_drifted() && may_fix_drift() { place(hwnd); }
        }
        WM_DESTROY => {
            fan::close(); // a fan outlives nothing: it would sit on the desktop with no bar to belong to
            let mut ab: APPBARDATA = zeroed();
            ab.cbSize = size_of::<APPBARDATA>() as u32;
            ab.hWnd = hwnd;
            SHAppBarMessage(ABM_REMOVE, &mut ab);
            set_work_area(RECT { left: 0, top: 0, right: GetSystemMetrics(SM_CXSCREEN), bottom: GetSystemMetrics(SM_CYSCREEN) }); // ours: give the strip back
            second::release();
            show_taskbar(OLD_STATE.get());
            forget_taskbar_state();
            DestroyWindow(HOST.replace(null_mut()));
            announce(); // icons go back to explorer's tray
            PostQuitMessage(0);
        }
        _ => return DefWindowProcW(hwnd, msg, wp, lp),
    }
    0
}

/// Undo what a killed bar leaves behind (hidden taskbar, reserved work area): used from the panic hook, so the desktop
/// still has a taskbar when the bar is gone.
unsafe fn restore_for_crash() {
    show_taskbar(saved_taskbar_state().unwrap_or(ABS_ALWAYSONTOP as usize));
    set_work_area(RECT { left: 0, top: 0, right: GetSystemMetrics(SM_CXSCREEN), bottom: GetSystemMetrics(SM_CYSCREEN) });
    second::restore_work_areas();
}

fn main() {
    // A panic inside a window procedure takes the whole bar down (Windows reports 0xc000041d and no text at all): leave
    // the reason in a file next to the settings, so a crash can be read back instead of guessed.
    std::panic::set_hook(Box::new(|p| {
        let path = appdata_file("topbar-panic.txt");
        let at = p.location().map(|l| format!("{}:{}", l.file(), l.line())).unwrap_or_default();
        let _ = std::fs::write(&path, format!("{p}\n{at}\n"));
        // Windows ends the process right after a panic inside a window procedure: give the desktop its taskbar back first,
        // so a crash never leaves it without one (and without the strip the bar had reserved).
        unsafe { restore_for_crash() };
    }));
    unsafe {
        if std::env::args().any(|a| a == "--restore") {
            show_taskbar(saved_taskbar_state().unwrap_or(ABS_ALWAYSONTOP as usize));
            forget_taskbar_state();
            set_work_area(RECT { left: 0, top: 0, right: GetSystemMetrics(SM_CXSCREEN), bottom: GetSystemMetrics(SM_CYSCREEN) }); // a killed bar's reserved strip
            second::restore_work_areas();
            announce(); // a killed bar took its tray icons with it; apps re-register with explorer
            return;
        }
        // `topbar --probe-unread`: what the unread probe sees right now (unread.rs), for trying it out by hand
        if std::env::args().any(|a| a == "--probe-unread") {
            // no console in this subsystem: the answer goes to a file next to the temp folder
            let p = std::env::temp_dir().join("topbar-unread.txt");
            let _ = std::fs::write(&p, format!("wechat unread: {}", unread::wechat_unread()));
            return;
        }
        if std::env::args().any(|a| a == "--shot") {
            SetProcessDPIAware();
            let (mut tok, mut inp): (usize, GdiplusStartupInput) = (0, zeroed());
            inp.GdiplusVersion = 1;
            GdiplusStartup(&mut tok, &inp, null_mut());
            screenshot();
            return;
        }
        // `topbar --preview quick|wifi`: one flyout on its own (no bar, no hooks), to look at a style change; the process is closed by hand
        if let Some(p) = std::env::args().skip_while(|a| a != "--preview").nth(1) {
            SetProcessDPIAware();
            let (mut tok, mut inp): (usize, GdiplusStartupInput) = (0, zeroed());
            inp.GdiplusVersion = 1;
            GdiplusStartup(&mut tok, &inp, null_mut());
            fly::init(GetModuleHandleW(null()));
            fly::PREVIEW.store(true, Relaxed);
            fly::toggle(match p.as_str() {
                "wifi" => fly::Kind::Wifi,
                "vol" => fly::Kind::Vol,
                "cal" => fly::Kind::Cal,
                "start" => fly::Kind::Start,
                _ => fly::Kind::Quick,
            });
            let mut msg: MSG = zeroed();
            while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            return;
        }
        // Atomic single-instance guard (FindWindow alone raced when two launchers started us at once); the handle lives until exit.
        let m = windows_sys::Win32::System::Threading::CreateMutexW(null(), 0, wide("Local\\topbar-single").as_ptr());
        if m.is_null() || GetLastError() == ERROR_ALREADY_EXISTS || !FindWindowW(wide("topbar").as_ptr(), null()).is_null() {
            return; // already running
        }
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        // Without explorer nobody hides minimized windows: they sit as small caption stubs at the bottom left of the screen.
        // ARW_HIDE moves them off screen (this session only: fWinIni 0 does not touch the saved setting).
        let mut mm: MINIMIZEDMETRICS = zeroed();
        mm.cbSize = size_of::<MINIMIZEDMETRICS>() as u32;
        if SystemParametersInfoW(SPI_GETMINIMIZEDMETRICS, mm.cbSize, &mut mm as *mut _ as *mut _, 0) != 0 {
            mm.iArrange |= ARW_HIDE as i32;
            SystemParametersInfoW(SPI_SETMINIMIZEDMETRICS, mm.cbSize, &mut mm as *mut _ as *mut _, 0);
        }
        let (mut gtok, mut gin): (usize, GdiplusStartupInput) = (0, zeroed());
        gin.GdiplusVersion = 1;
        GdiplusStartup(&mut gtok, &gin, null_mut()); // anti-aliased shapes; fill() falls back to GDI if this failed
        TB_MSG.set(RegisterWindowMessageW(wide("TaskbarCreated").as_ptr()));
        SH_MSG.set(RegisterWindowMessageW(wide("SHELLHOOK").as_ptr()));
        SetProcessDPIAware();
        let dc = GetDC(null_mut());
        SCALE.set(GetDeviceCaps(dc, LOGPIXELSX as i32) as f32 / 96.0);
        ReleaseDC(null_mut(), dc);
        SHOWN.set(std::fs::read_to_string(appdata_file("topbar-tray.txt")).ok().map(|s| s.lines().map(str::to_string).collect()));
        load_pins();
        fly::init(GetModuleHandleW(null()));
        thread::spawn(fly::load_apps);
        unread::spawn_probe(); // WeChat's own window is the only place its unread state exists (unread.rs)
        thread::spawn(winrust_common::eco::auto_loop); // efficiency mode for background CPU hogs while the Game profile is on
        thread::spawn(winrust_common::mem::auto_loop); // standby purge when memory runs short, switched on from the task manager's Speed page
        let hi = GetModuleHandleW(null());
        let class = wide("topbar");
        let wc = WNDCLASSW { lpfnWndProc: Some(wndproc), hInstance: hi, hCursor: LoadCursorW(null_mut(), IDC_ARROW), lpszClassName: class.as_ptr(), ..zeroed() };
        RegisterClassW(&wc);
        let hwnd = CreateWindowExW(WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_LAYERED, class.as_ptr(), class.as_ptr(), WS_POPUP, 0, 0, GetSystemMetrics(SM_CXSCREEN), bar_h(), null_mut(), null_mut(), hi, null());
        // Our own Shell_TrayWnd (hidden, topmost, so apps find it before explorer's): apps register their tray icons here.
        let tc = wide("Shell_TrayWnd");
        RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(tray_proc), hInstance: hi, lpszClassName: tc.as_ptr(), ..zeroed() });
        HOST.set(CreateWindowExW(WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE, tc.as_ptr(), null(), WS_POPUP, 0, 0, 0, 0, null_mut(), null_mut(), hi, null()));
        // The bar may run elevated while apps and explorer do not; UIPI would drop their messages to us (icon data, appbar callbacks).
        ChangeWindowMessageFilterEx(HOST.get(), WM_COPYDATA, MSGFLT_ALLOW, null_mut());
        // ITaskbarList::HrInit reads the task band from this property of the first Shell_TrayWnd, which is ours: without it
        // HrInit failed (E_NOTIMPL) for every app while the bar ran. DeleteTab / AddTab then come here (tray_proc).
        SetPropW(HOST.get(), wide("TaskbandHWND").as_ptr(), HOST.get());
        ChangeWindowMessageFilterEx(HOST.get(), SH_MSG.get(), MSGFLT_ALLOW, null_mut());
        ChangeWindowMessageFilterEx(hwnd, CALLBACK, MSGFLT_ALLOW, null_mut());
        ChangeWindowMessageFilterEx(hwnd, TB_MSG.get(), MSGFLT_ALLOW, null_mut()); // explorer restarted (it runs unelevated)
        // files dragged from a normal-rights app onto the (elevated) bar: Start button = add to Start, elsewhere = pin
        DragAcceptFiles(hwnd, 1);
        for m in [WM_DROPFILES, 0x49 /* WM_COPYGLOBALDATA */, WM_COPYDATA] {
            ChangeWindowMessageFilterEx(hwnd, m, MSGFLT_ALLOW, null_mut());
        }
        let fc = wide("topbar_trayfly");
        RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(fly_proc), hInstance: hi, hCursor: LoadCursorW(null_mut(), IDC_ARROW), lpszClassName: fc.as_ptr(), ..zeroed() });
        TRAYFLY.set(CreateWindowExW(WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_LAYERED, fc.as_ptr(), null(), WS_POPUP, 0, 0, 1, 1, null_mut(), null_mut(), hi, null()));
        let tipc = wide("topbar_tip");
        RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(tip_proc), hInstance: hi, lpszClassName: tipc.as_ptr(), ..zeroed() });
        TIPWND.set(CreateWindowExW(WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE, tipc.as_ptr(), null(), WS_POPUP, 0, 0, 1, 1, null_mut(), null_mut(), hi, null()));
        let swc = wide("topbar_alttab");
        RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(sw_proc), hInstance: hi, lpszClassName: swc.as_ptr(), ..zeroed() });
        SWWND.set(CreateWindowExW(WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE, swc.as_ptr(), null(), WS_POPUP, 0, 0, 1, 1, null_mut(), null_mut(), hi, null()));
        let pvc = wide("topbar_preview");
        RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(thumbs::pv_proc), hInstance: hi, hCursor: LoadCursorW(null_mut(), IDC_ARROW), lpszClassName: pvc.as_ptr(), ..zeroed() });
        thumbs::PVWND.set(CreateWindowExW(WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE, pvc.as_ptr(), null(), WS_POPUP, 0, 0, 1, 1, null_mut(), null_mut(), hi, null()));
        OLD_STATE.set(remember_taskbar_state());
        appbar_new(hwnd);
        // Without explorer nobody is the "taskman" window, so Windows treats minimized windows as loose icons and leaves
        // them as caption stubs on the desktop. Becoming that window (what explorer's taskbar does) makes them hide properly
        // and gets us HSHELL_GETMINRECT. Only when explorer's taskbar is absent: with it running its own registration stays.
        if find_other("Shell_TrayWnd").is_null() {
            if let Some(f) = GetProcAddress(GetModuleHandleW(wide("user32.dll").as_ptr()), b"SetTaskmanWindow\0".as_ptr()) {
                std::mem::transmute::<_, unsafe extern "system" fn(HWND) -> i32>(f)(hwnd);
            }
        }
        // window events for the shell (minimize target, HSHELL_FLASH): also next to explorer, whose taskbar we hide
        RegisterShellHookWindow(hwnd);
        hide_taskbar();
        place(hwnd);
        // the middle bar is summoned (double Ctrl) rather than resident, so it starts away instead of sliding in
        refresh();
        announce(); // apps already running re-add their icons to us
        SetTimer(hwnd, 1, 1000, None); // status poll; windows come from win_event
        SetTimer(hwnd, 10, 120, None); // spring-loading: a drag resting on a folder unfolds it
        BAR.store(hwnd as isize, Relaxed);
        hist::init(hwnd);
        if middle() {
            ShowWindow(hwnd, SW_HIDE); // away until the first double Ctrl
        } else {
            bar_anim(hwnd); // the bar slides in (it starts hidden above the screen)
        }
        SetTimer(hwnd, 3, 250, None); // fullscreen watch
        windows_sys::Win32::UI::Accessibility::SetWinEventHook(0x000A, 0x000B, null_mut(), Some(snap_proc), 0, 0, 0); // EVENT_SYSTEM_MOVESIZESTART..END
        // foreground, minimize start/end, create..hide, name, cloaked/uncloaked (2 = WINEVENT_SKIPOWNPROCESS). Not
        // LOCATIONCHANGE: it fires for every caret and cursor move; a fullscreen switch comes as ABN_FULLSCREENAPP and the 1 s tick
        for (a, b) in [(0x0003, 0x0003), (0x0016, 0x0017), (0x8000, 0x8003), (0x800C, 0x800C), (0x8017, 0x8018)] {
            windows_sys::Win32::UI::Accessibility::SetWinEventHook(a, b, null_mut(), Some(win_event), 0, 0, 2);
        }
        thread::spawn(|| {
            // every key waits for this thread: a game using all cores must not delay it (#308)
            windows_sys::Win32::System::Threading::SetThreadPriority(windows_sys::Win32::System::Threading::GetCurrentThread(), 15); // THREAD_PRIORITY_TIME_CRITICAL
            let mut hook = SetWindowsHookExW(WH_KEYBOARD_LL, Some(kb_hook), GetModuleHandleW(null()), 0);
            // Windows silently drops a low-level hook that once answers too slowly (busy boot), leaving Win+R, Start and
            // Alt+Tab dead with no explorer to fall back on: set it again now and then. Callbacks run only inside
            // GetMessageW on this thread, so swapping here never delivers a key twice.
            SetTimer(null_mut(), 0, 30_000, None);
            let mut m: MSG = zeroed();
            while GetMessageW(&mut m, null_mut(), 0, 0) > 0 {
                if m.message == WM_TIMER {
                    let new = SetWindowsHookExW(WH_KEYBOARD_LL, Some(kb_hook), GetModuleHandleW(null()), 0);
                    if !new.is_null() {
                        if !hook.is_null() {
                            UnhookWindowsHookEx(hook);
                        }
                        hook = new;
                    }
                }
            }
        });
        let mut m: MSG = zeroed();
        while GetMessageW(&mut m, null_mut(), 0, 0) > 0 {
            TranslateMessage(&m);
            DispatchMessageW(&m);
        }
    }
}

#[cfg(test)]
mod pin_match_tests {
    use super::pin_of_other_exe;

    #[test]
    fn windows_find_their_pin_across_exes() {
        let up = r"c:\users\a\appdata\local\discord\update.exe";
        let app = r"c:\users\a\appdata\local\discord\app-1.0.9002\discord.exe";
        assert!(pin_of_other_exe(up, "--processStart Discord.exe", "", app, ""));
        assert!(pin_of_other_exe(up, "--processStart=\"Discord.exe\"", "", app, ""));
        assert!(pin_of_other_exe(r"c:\users\a\appdata\local\discord\app-1.0.9001\discord.exe", "", "", app, ""));
        assert!(pin_of_other_exe(r"c:\x\launcher.exe", "", "com.app", app, "com.app"));
        assert!(!pin_of_other_exe(up, "--processStart Slack.exe", "", app, ""));
        assert!(!pin_of_other_exe(r"c:\x\launcher.exe", "", "", app, ""));
        assert!(!pin_of_other_exe("", "", "", app, ""));
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn work_area_fights_end() {
        let mut g = (0, 0);
        let ok: Vec<bool> = (0..5).map(|i| { let (n, ok) = super::drift_gate(g, 1000 + i); g = n; ok }).collect();
        assert_eq!(ok, [true, true, true, false, false]);
        assert!(super::drift_gate(g, 70_000).1);
    }

    #[test]
    fn magnet_picks_the_nearest_edge_within_reach() {
        let r = windows_sys::Win32::Foundation::RECT { left: 105, top: 50, right: 505, bottom: 350 };
        assert_eq!(super::magnet(r, &[100, 900], &[0, 1000], 14), (-5, 0)); // left edge to 100
        assert_eq!(super::magnet(r, &[512, 100], &[], 14), (-5, 0)); // 105->100 (5) beats 505->512 (7)
        assert_eq!(super::magnet(r, &[515], &[340], 14), (10, -10)); // right edge to 515, bottom to 340
        assert_eq!(super::magnet(r, &[130, 0], &[80], 14), (0, 0)); // nothing close enough
    }

    #[test]
    fn a_far_off_appbar_edge_goes_back_to_the_screen_edge() {
        assert_eq!(super::sane_edge(48, 1080), 48); // another bar below ours: stack above it
        assert_eq!(super::sane_edge(540, 1080), 0); // half the screen (#106)
        assert_eq!(super::sane_edge(-20, 1080), 0);
    }

    /// The clock cell is measured from the time and the date in the bar's own fonts, so the air around the block is the
    /// same in every language, and the date of a locale still fits (no ellipsis, no clipped slash).
    #[test]
    fn clock_cell_fits_every_locale() {
        use super::*;
        const LOCALES: [(u32, &str); 5] = [(0x0409, "en-US"), (0x0419, "ru-RU"), (0x0411, "ja-JP"), (0x0416, "pt-BR"), (0x0804, "zh-CN")];
        unsafe {
            SCALE.set(2.0); // the 200 % case, the tightest one: everything else scales with it
            let [_, f_date, _, f_time] = bar_fonts(); // the fonts the bar paints the clock with
            let dc = CreateCompatibleDC(null_mut());
            for (locale, name) in LOCALES {
                let (tm, dt) = clock_texts_of(locale);
                let (tw, dw) = (text_size(dc, f_time, &tm).0, text_size(dc, f_date, &dt).0);
                let w = clock_cell_w(tw, dw);
                assert!(tw <= w - 2 * sc(CLOCK_PAD), "{name}: the time {tm} does not fit its cell");
                assert!(dw <= w - 2 * sc(CLOCK_PAD), "{name}: the date {dt} does not fit its cell");
                assert!(w >= sc(CLOCK_MIN), "{name}: the cell is narrower than the minimum");
            }
            DeleteDC(dc);
        }
    }

    /// The right group ends where its last icon ends: a wider slot was the hole between the volume icon and the clock
    /// (and a battery panel under a click on empty space).
    #[test]
    fn system_group_is_as_wide_as_it_draws() {
        use super::*;
        // the same slots paint() draws at, whichever bar this is (the dock scales the whole group up)
        let group = |bat: bool| rs(SYS_LANG + SYS_VOL + SYS_END + if bat { SYS_BAT } else { 0 });
        BAT.set((-1, false)); // a desktop: no battery in the group
        WIFI.set(70); // on wifi: the icon has its slot
        INET.set(true);
        assert_eq!(sys_w(), group(false) + rs(SYS_WIFI));
        BAT.set((80, false));
        assert_eq!(sys_w(), group(true) + rs(SYS_WIFI));
        BAT.set((-1, false));
        // a cable draws no icon at all, so its slot goes away instead of leaving a hole in the pill
        WIFI.set(-1);
        assert_eq!(sys_w(), group(false));
        INET.set(false);
        assert_eq!(sys_w(), group(false) + rs(SYS_WIFI)); // offline keeps the crossed-out icon
    }

    #[test]
    fn borderless_games_count_as_fullscreen() {
        use super::{RECT, covers_monitor};
        let m = RECT { left: 0, top: 0, right: 1920, bottom: 1080 };
        assert!(covers_monitor(m, m, false, false)); // plain borderless / exclusive fullscreen
        assert!(covers_monitor(m, m, true, false)); // borderless window that kept its caption style
        // Minecraft (SDL_app): caption style, not maximized, sized one pixel past the monitor — still fullscreen
        assert!(covers_monitor(RECT { left: 0, top: 0, right: 1921, bottom: 1080 }, m, true, false));
        assert!(!covers_monitor(RECT { left: -8, top: -8, right: 1928, bottom: 1088 }, m, true, true)); // framed maximized window (#88)
        assert!(!covers_monitor(m, m, true, true)); // a maximized window is never a game
        assert!(!covers_monitor(RECT { left: -8, top: -8, right: 1928, bottom: 1088 }, m, true, false)); // same, IsZoomed false (#237)
        assert!(!covers_monitor(RECT { left: 0, top: 0, right: 1920, bottom: 1032 }, m, false, false)); // leaves the bar's strip
    }

    #[test]
    fn a_middle_click_goes_round_the_monitors() {
        let m = [[0, 0, 1000, 1000], [1000, 0, 3000, 500]];
        assert_eq!(super::next_spot((500, 500), &m), Some((2000, 250)));
        assert_eq!(super::next_spot((2000, 250), &m), Some((500, 500)));
        assert_eq!(super::next_spot((500, 500), &m[..1]), None);
    }

    #[test]
    fn a_window_keeps_its_place_on_the_next_monitor() {
        let r = |l, t, rr, b| super::RECT { left: l, top: t, right: rr, bottom: b };
        let (a, b) = ([0, 0, 1920, 1080], [1920, 0, 3200, 1024]);
        assert_eq!(super::same_spot(r(100, 50, 900, 650), a, b), (2020, 50));
        assert_eq!(super::same_spot(r(1200, 600, 1900, 1070), a, b), (2500, 554)); // pulled in
        assert_eq!(super::same_spot(r(0, 0, 1920, 1080), a, b), (1920, 0)); // bigger than the monitor: its corner
    }

    #[test]
    fn slots_follow_start() {
        use super::slot_key;
        let row = |corner| (0..4).map(|i| slot_key(i, corner)).collect::<Vec<_>>();
        assert_eq!(row(false), [0, 1, 2, 3]); // slot 0 is Start
        assert_eq!(row(true), [1, 2, 3, 4]); // Start in the corner: the row starts at button 1
    }

    #[test]
    fn pinned_and_running_items_can_be_reordered_together() {
        use super::DragButton::{Pin, Window};
        let mut items = vec![Pin(vec![1]), Window(42), Pin(vec![2])];
        assert!(super::move_item(&mut items, 0, 1));
        assert!(matches!(items.as_slice(), [Window(42), Pin(_), Pin(_)]));
        assert!(super::move_item(&mut items, 2, 0));
        assert!(matches!(items.as_slice(), [Pin(_), Window(42), Pin(_)]));
    }
    #[test]
    fn drag_accepts_gaps_and_edges_without_targeting_start() {
        // 5 buttons of 40 px and a 4 px gap from x0 = 100; slot 0 is Start and is never a drop target
        assert_eq!(super::drag_slot(100, 100, 40, 4, 5, 400, 0), Some(1));
        assert_eq!(super::drag_slot(208, 100, 40, 4, 5, 400, 0), Some(2));
        assert_eq!(super::drag_slot(399, 100, 40, 4, 5, 400, 0), Some(4)); // clamped to the last button
        assert_eq!(super::drag_slot(400, 100, 40, 4, 5, 400, 0), None); // past the buttons
        assert_eq!(super::drag_slot(98, 100, 40, 4, 5, 400, 0), None); // before them
        // Start in the corner: the row's first slot holds button 1
        assert_eq!(super::drag_slot(100, 100, 40, 4, 5, 400, 1), Some(1));
        assert_eq!(super::drag_slot(300, 100, 40, 4, 5, 400, 1), Some(4));
    }
    #[test]
    fn network_icon_state() {
        use super::{INET, Link, WIFI, arcs_lit, net};
        let at = |q: i32, inet: bool| {
            WIFI.set(q);
            INET.set(inet);
            net()
        };
        assert!(at(80, true) == Link::Wifi(80));
        assert!(at(80, false) == Link::NoInternet(80)); // wifi without a way out: the warning icon
        assert!(at(-1, true) == Link::Cable);
        assert!(at(-1, false) == Link::Offline); // nothing at all: the crossed-out wifi icon
        assert_eq!((arcs_lit(0), arcs_lit(40), arcs_lit(100)), (1, 2, 3));
    }

    #[test]
    fn file_manager_windows_belong_to_the_file_explorer_pin() {
        use super::as_pinned_exe;
        let (rx, ex) = (r"c:\program files\rust-explorer\rust-explorer.exe", r"c:\windows\explorer.exe");
        assert_eq!(as_pinned_exe(rx, ex, true), ex); // the pin the user clicks gets the windows
        assert_eq!(as_pinned_exe(rx, ex, false), rx); // no such pin: the file manager's own pin keeps them
        assert_eq!(as_pinned_exe(r"c:\tools\other.exe", ex, true), r"c:\tools\other.exe");
    }

    #[test]
    fn bar_fonts_key_changes_with_icon_size() {
        let a = super::bar_fonts_key(1.0, "Segoe UI Variable", "Segoe Fluent Icons", 60);
        let b = super::bar_fonts_key(1.0, "Segoe UI Variable", "Segoe Fluent Icons", 100);
        assert_ne!(a, b);
    }

    #[test]
    fn mix_blends() {
        assert_eq!(super::mix(super::rgb(0, 0, 0), super::rgb(200, 100, 50), 0.0), super::rgb(0, 0, 0));
        assert_eq!(super::mix(super::rgb(0, 0, 0), super::rgb(200, 100, 50), 1.0), super::rgb(200, 100, 50));
        assert_eq!(super::mix(super::rgb(0, 0, 0), super::rgb(200, 100, 50), 0.5), super::rgb(100, 50, 25));
    }

    #[test]
    fn msix_family_from_package_path() {
        let f = super::msix_family(r"C:\Program Files\WindowsApps\Claude_5.11492.5.0_x64__pzs8sxrjxfjjc\app\claude.exe");
        assert_eq!(f, Some(("claude_pzs8sxrjxfjjc".into(), r"app\claude.exe".into())));
        assert_eq!(super::msix_family(r"C:\Program Files\Steam\steam.exe"), None);
    }

    #[test]
    #[cfg(not(target_vendor = "win7"))]
    fn stale_claude_pin_resolves_to_installed_version() {
        // real system check: skipped where the Claude package is not installed (CI)
        let old = r"c:\program files\windowsapps\claude_5.11492.5.0_x64__pzs8sxrjxfjjc\app\claude.exe";
        let Some((fam, _)) = super::msix_family(old) else { panic!() };
        let mut n = 0u32;
        let mut len = 0u32;
        unsafe { windows_sys::Win32::Storage::Packaging::Appx::GetPackagesByPackageFamily(super::wide(&fam).as_ptr(), &mut n, std::ptr::null_mut(), &mut len, std::ptr::null_mut()) };
        if n == 0 {
            return;
        }
        let tmp = std::env::temp_dir().join("topbar-msix-test.lnk");
        let _ = std::fs::remove_file(&tmp);
        unsafe {
            use windows::Win32::System::Com::*;
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let sl: windows::Win32::UI::Shell::IShellLinkW = CoCreateInstance(&windows::Win32::UI::Shell::ShellLink, None, CLSCTX_INPROC_SERVER).unwrap();
            sl.SetPath(windows::core::PCWSTR(super::wide(old).as_ptr())).unwrap();
            windows::core::Interface::cast::<IPersistFile>(&sl).unwrap().Save(windows::core::PCWSTR(super::wide(&tmp.to_string_lossy()).as_ptr()), true).unwrap();
            let lnk = super::wide(&tmp.to_string_lossy());
            let new = super::fix_msix_pin(&lnk, old).expect("re-pointed");
            assert!(std::path::Path::new(&new).exists() && new.ends_with(r"\app\claude.exe"), "{new}");
            assert_eq!(super::lnk_target(&lnk), new);
        }
        let _ = std::fs::remove_file(&tmp);
    }
}

#[cfg(test)]
mod env_tests {
    #[test]
    fn expands_known_variables_only() {
        let windir = std::env::var("windir").unwrap();
        assert_eq!(super::expand_env(r"%windir%\explorer.exe"), format!(r"{windir}\explorer.exe"));
        assert_eq!(super::expand_env(r"%no_such_var_x%\a.exe"), r"%no_such_var_x%\a.exe");
        assert_eq!(super::expand_env("100% sure"), "100% sure");
    }
}

#[cfg(test)]
mod restore_rect_tests {
    use super::*;

    #[test]
    fn maximized_restore_rect_fits_under_a_top_bar() {
        let m = RECT { left: 0, top: 0, right: 1920, bottom: 1080 };
        let work = workspace(RECT { top: 40, ..m }, m);
        let mut n = RECT { left: -8, top: -8, right: 1928, bottom: 1088 };
        assert!(clamp_rect(&mut n, work));
        assert_eq!((n.left, n.top, n.right, n.bottom), (0, 0, 1920, 1040));
        assert!(!clamp_rect(&mut n, work));
    }
}

#[cfg(test)]
mod monitor_tests {
    use super::*;

    #[test]
    fn each_bar_gets_its_own_windows() {
        let h = |n: usize| n as HWND;
        let b = |pin, wins: Vec<HWND>| Btn { pin, wins, icon: null_mut(), mon: 0 };
        // window numbers double as their monitor: 1 = primary, 2 = the other one
        let (out, primary) = by_monitor(vec![b(None, vec![]), b(Some(0), vec![h(2)]), b(None, vec![h(1), h(2)])], 1, |w| w as isize);
        let got: Vec<(isize, usize)> = out.iter().map(|b| (b.mon, b.wins.len())).collect();
        assert_eq!(primary, 3); // Start, the idle pin, the loose app
        assert_eq!(got, [(0, 0), (0, 0), (0, 1), (2, 1), (2, 1)]);
    }
}

// ---------- the Start orb ----------

/// The Windows 7 Start orb: a wet blue glass ball with the four-coloured flag on it. It is written into the bar's DIB
/// pixel by pixel, because it is the one piece of the bar that needs its own alpha — its hover glow is translucent, and
/// GDI leaves the alpha byte alone.
///
/// Ball, flag and specular are opaque, so they go in *before* paint() turns the DIB into a layered image: they come out
/// as content on the glass, like any icon. `cov` is anti-aliased against what is already in the buffer.
unsafe fn start_orb(bits: *mut u32, w: i32, h: i32, cx: i32, cy: i32, r: f32, hot: f32, press: f32, phase: f32) {
    if r < 3.0 || w <= 0 || h <= 0 {
        return;
    }
    let px = std::slice::from_raw_parts_mut(bits, (w * h) as usize);
    let dim = 1.0 - 0.10 * press; // a press sinks the glass a little
    let orb = Orb { dim, hot, phase };
    let (x0, x1) = ((cx as f32 - r).max(0.0) as i32, ((cx as f32 + r).min(w as f32 - 1.0)) as i32);
    let (y0, y1) = ((cy as f32 - r).max(0.0) as i32, ((cy as f32 + r).min(h as f32 - 1.0)) as i32);
    // the water's two waves depend on u alone: the same sin recurs for every row of a column, so it is worked out once
    // per column and subsample instead of once per subsample per pixel (that was most of the orb's cost)
    let cols = (x1 - x0 + 1).max(0) as usize;
    let mut waves: Vec<(f32, f32)> = Vec::with_capacity(cols * 2);
    for xi in x0..=x1 {
        for ox in [0.25f32, 0.75] {
            let u = (xi as f32 + ox - cx as f32) / r;
            waves.push(((u * 2.3 + phase).sin(), (u * 3.7 - phase * 1.6).sin()));
        }
    }
    for y in y0..=y1 {
        for x in x0..=x1 {
            // 2x2 supersamples: the rim, the flag's edges and the cross between its panes all want them
            let (mut sr, mut sg, mut sb, mut sa) = (0.0f32, 0.0, 0.0, 0.0);
            for (k, (ox, oy)) in [(0.25, 0.25), (0.75, 0.25), (0.25, 0.75), (0.75, 0.75)].into_iter().enumerate() {
                let (u, v) = ((x as f32 + ox - cx as f32) / r, (y as f32 + oy - cy as f32) / r);
                let d = (u * u + v * v).sqrt();
                let cov = ((1.0 - d) * r + 0.5).clamp(0.0, 1.0); // anti-aliased rim
                if cov <= 0.0 {
                    continue;
                }
                let wave = waves[((x - x0) as usize) * 2 + (if k == 0 || k == 2 { 0 } else { 1 })];
                let c = orb.pixel(u, v, d, wave);
                sr += c.0 * cov;
                sg += c.1 * cov;
                sb += c.2 * cov;
                sa += cov;
            }
            if sa <= 0.0 {
                continue;
            }
            let i = (y * w + x) as usize;
            let dst = px[i];
            // premultiplied "over" the finished image: the orb is opaque, so its edge only has to be anti-aliased
            let a = (sa / 4.0).min(1.0);
            let keep = 1.0 - a;
            let da = ((dst >> 24) & 255) as f32;
            let ch = |s: u32| ((dst >> s) & 255) as f32 * keep;
            let (rr, gg, bb) = (sr / sa * a, sg / sa * a, sb / sa * a);
            px[i] = ((a * 255.0 + da * keep).min(255.0) as u32) << 24
                | ((rr + ch(16)).min(255.0) as u32) << 16
                | ((gg + ch(8)).min(255.0) as u32) << 8
                | (bb + ch(0)).min(255.0) as u32;
        }
    }
}

/// The orb's glass, flag and specular at one point of its unit circle (`u`, `v` in -1..1, `d` their length).
struct Orb {
    dim: f32,
    hot: f32,
    phase: f32, // seconds: drives the water's slow wave
}

impl Orb {
    /// The flag leans over the ball: a shear and a small tilt, the way the orb's flag sits on the glass.
    const EX: (f32, f32) = (0.46, 0.09); // its "right", in ball units
    const EY: (f32, f32) = (-0.06, 0.37); // its "down"
    const AT: (f32, f32) = (-0.02, 0.00); // the flag's middle

    fn pixel(&self, u: f32, v: f32, d: f32, wave: (f32, f32)) -> (f32, f32, f32) {
        // the glass: bright toward the top left, deep navy toward the rim, darker still at the very edge
        let lit = (-(u * 0.60 + v * 0.80)).clamp(-1.0, 1.0); // 1 = toward the top left
        let mut c = mix3((16.0, 78.0, 158.0), (202.0, 234.0, 253.0), 0.22 + 0.72 * lit);
        let l = lit.max(0.0);
        c = mix3(c, (226.0, 243.0, 255.0), l * l * 0.38); // the broad sheen of the lit half (x^2 for x^1.7: same look, no powf)
        let d2 = d * d;
        c = mix3(c, (5.0, 26.0, 60.0), d2 * d2 * 0.55 * (1.0 - 0.75 * l)); // the far side only (d^4)
        // the water: the ball is half full, its surface drifting like a slow wave (paint() advances the phase)
        let surface = -0.03 + 0.02 * self.hot + 0.05 * wave.0 + 0.022 * wave.1;
        let wet = v > surface;
        if wet {
            let depth = ((v - surface) / (1.3 - surface)).clamp(0.0, 1.0);
            let water = mix3((104.0, 198.0, 236.0), (6.0, 56.0, 116.0), depth.sqrt()); // a gradient: sqrt reads the same
            c = mix3(c, water, 0.87);
            let crest = (1.0 - (v - surface).abs() * 16.0).clamp(0.0, 1.0); // the thin bright line of the surface
            c = mix3(c, (214.0, 244.0, 255.0), crest * 0.7);
            let lit_water = (1.0 - (v - surface - 0.10).abs() * 7.0).clamp(0.0, 1.0); // and the shallow water it lights
            c = mix3(c, (120.0, 212.0, 244.0), lit_water * 0.35);
        }
        // the four panes light the glass around themselves: the squares glow, the ball adds no halo of its own
        let emit = 0.15 + 0.6 * self.hot;
        for (fu, fv, col) in [
            (-0.52f32, -0.52f32, (242.0f32, 76.0f32, 30.0f32)),
            (0.52, -0.52, (126.0, 190.0, 0.0)),
            (-0.52, 0.52, (0.0, 168.0, 242.0)),
            (0.52, 0.52, (255.0, 188.0, 0.0)),
        ] {
            let (pu, pv) = (Self::AT.0 + fu * Self::EX.0 + fv * Self::EY.0, Self::AT.1 + fu * Self::EX.1 + fv * Self::EY.1);
            let (du, dv) = (u - pu, v - pv);
            let q = (du * du + dv * dv).sqrt();
            let k = (1.0 - q / 0.72).max(0.0);
            c = mix3(c, col, k * k * emit);
        }
        // the flag, over the glass: (u, v) mapped back into the flag's own -1..1 grid
        let (det, (dx, dy)) = (Self::EX.0 * Self::EY.1 - Self::EX.1 * Self::EY.0, (u - Self::AT.0, v - Self::AT.1));
        let (fu, fv) = ((dx * Self::EY.1 - dy * Self::EY.0) / det, (dy * Self::EX.0 - dx * Self::EX.1) / det);
        let mut on_flag = false;
        if d < 0.94 && fu.abs() <= 1.0 && fv.abs() <= 1.0 {
            let gap = 0.045; // the cross between the four panes
            let pane = match (fu >= gap, fv >= gap) {
                (false, false) if fu < -gap && fv < -gap => Some((242.0, 76.0, 30.0)),  // red, top left
                (true, false) if fu > gap && fv < -gap => Some((126.0, 190.0, 0.0)),   // green, top right
                (false, true) if fu < -gap && fv > gap => Some((0.0, 168.0, 242.0)),   // blue, bottom left
                (true, true) if fu > gap && fv > gap => Some((255.0, 188.0, 0.0)),     // yellow, bottom right
                _ => None,
            };
            if let Some((pr, pg, pb)) = pane {
                // the flag lies under the same glass: it dims a little where the ball darkens, and every pane is a
                // shade lighter at its top edge than at its foot (the real flag is lit from above)
                let grad = 1.12 - 0.24 * ((fv + 1.0) * 0.5);
                let shade = (0.84 + 0.16 * lit).clamp(0.6, 1.0) * (1.0 - 0.18 * d * d) * if wet { 0.94 } else { 1.0 } * grad;
                c = mix3(c, ((pr * shade).min(255.0), (pg * shade).min(255.0), (pb * shade).min(255.0)), 0.96);
                on_flag = true;
            }
        }
        // the wet gloss: a crescent hugging the rim where the glass faces the light (top left), not a flat wash
        let facing = ((u * 0.52 + v * 0.60) / 0.795).clamp(0.0, 1.0);
        let gloss = facing * facing * 0.75 * if on_flag { 0.22 } else { 1.0 };
        c = mix3(c, (250.0, 253.0, 255.0), gloss * (0.9 + 0.1 * self.hot));
        // the bounce of light along the bottom rim, kept to the middle: the corners stay dark
        if v > 0.05 {
            let ring = 1.0 - ((d - 0.91).abs() * 20.0).min(1.0); // a thin bright arc just inside the rim
            c = mix3(c, (150.0, 205.0, 245.0), ring * (v - 0.05).min(0.9) * (1.0 - u.abs()).max(0.0) * 0.45);
        }
        // the dark outline that makes it a ball and not a disc: only on the side away from the light, the lit rim
        // keeps the crescent above
        if d > 0.86 {
            let edge = ((d - 0.86) / 0.14).min(1.0);
            c = mix3(c, (3.0, 16.0, 38.0), edge * 0.9 * (1.0 - lit.max(0.0)));
        }
        (c.0 * self.dim, c.1 * self.dim, c.2 * self.dim)
    }
}

fn mix3(a: (f32, f32, f32), b: (f32, f32, f32), t: f32) -> (f32, f32, f32) {
    let t = t.clamp(0.0, 1.0);
    (a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t, a.2 + (b.2 - a.2) * t)
}

/// The light a tray icon throws when its app has something unread: warm, wide, and (after the 130/180 ms glide of
/// `hv`) still. Written into the premultiplied layered image like `start_glow`, so it lifts the frost instead of
/// painting a mark on it. It follows the pill's own outline (`capsule_cover`), so no light ever leaks onto the desktop
/// next to it. No badge, no colour block, no blinking: an app that would flash its icon just glows.
unsafe fn aura(bits: *mut u32, w: i32, winh: i32, lift: i32, cx: i32, cy: i32, r: f32, t: f32, pill: (f32, f32, f32)) {
    if t <= 0.02 || r < 3.0 {
        return;
    }
    let reach = r * 2.2;
    let peak = 0.28 * t.min(1.0); // 28 % at its brightest: a visible halo, still far from a solid spot
    let (x0, x1) = (((cx as f32 - reach) as i32).max(0), ((cx as f32 + reach) as i32).min(w - 1));
    let (y0, y1) = (((cy as f32 - reach) as i32 + lift).max(0), ((cy as f32 + reach) as i32 + lift).min(winh - 1));
    let (fl, fr, fh) = pill;
    let px = std::slice::from_raw_parts_mut(bits, (w * winh) as usize);
    for y in y0..=y1 {
        let wy = y - lift; // back into the bar's own coordinates (the slot spans the bar, the buffer the whole window)
        for x in x0..=x1 {
            let (dx, dy) = (x as f32 + 0.5 - cx as f32, wy as f32 + 0.5 - cy as f32);
            let d = (dx * dx + dy * dy).sqrt();
            if d < r {
                continue; // behind the icon: its own pixels stay what they are
            }
            let u = (1.0 - (d - r) / (reach - r)).max(0.0); // 1 at the icon's rim, 0 where the light ends
            // the pill's outline: a glow beyond its edge would sit on the desktop, not on the glass
            let a = (u * u * peak * capsule_cover(x as f32 + 0.5, wy as f32 + 0.5, fl, fr, fh)).clamp(0.0, 1.0);
            if a < 0.004 {
                continue;
            }
            let i = (y * w + x) as usize;
            let dst = px[i];
            let da = ((dst >> 24) & 255) as f32 / 255.0;
            let keep = 1.0 - a;
            let ch = |s: u32| ((dst >> s) & 255) as f32 * keep; // the buffer is premultiplied
            let out_a = (a + da * keep).min(1.0);
            px[i] = ((out_a * 255.0) as u32) << 24
                | ((1.00 * 255.0 * a + ch(16)).min(255.0) as u32) << 16 // a little sun: warm, not red
                | ((0.93 * 255.0 * a + ch(8)).min(255.0) as u32) << 8
                | ((0.78 * 255.0 * a + ch(0)).min(255.0) as u32);
        }
    }
}

#[cfg(test)]
mod lens_tests {
    use super::*;

    fn lens_at(c: i32) -> Lens {
        Lens { c: c as f32, r: 166.0, a: DOCK_GROW, k: 1.0 }
    }

    /// The pointer sliding along the dock must move the right end's cells smoothly. A cell that teleported by its own
    /// growth at the instant the pointer crossed it is what read as a jump (39 px for a tray slot, ~100 px for the clock).
    #[test]
    fn the_right_end_never_jumps() {
        // a tray slot, the speaker, and the clock's cell (the widest one, so the biggest jump before)
        let cells = [(1000, 60), (1120, 47), (1214, 150)];
        let mut worst = 0;
        for p in 900..1300 {
            for &(x, w) in &cells {
                let here = lens_span(Some(&lens_at(p)), x, w, 1920).0;
                let next = lens_span(Some(&lens_at(p + 1)), x, w, 1920).0;
                worst = worst.max((next - here).abs());
            }
        }
        assert!(worst <= 3, "a cell of the right end moved {worst} px for a 1 px move of the pointer");
    }

    #[test]
    fn clock_background_moves_smoothly_across_centre() {
        let edge = |p| clock_edge(&lens_at(p), 1160, 1260, 1920).max(1260);
        for p in 1100..1320 {
            assert!((edge(p + 1) - edge(p)).abs() <= 3, "clock edge jumped at {p}");
        }
    }

    /// And the cells stay edge to edge: neighbours share the edge between them, so no gap opens as the lens swells them.
    #[test]
    fn the_row_stays_edge_to_edge() {
        let lens = lens_at(1150);
        let (x, w) = lens_span(Some(&lens), 1120, 47, 1920);
        let (nx, _) = lens_span(Some(&lens), 1167, 47, 1920);
        assert!((x + w - nx).abs() <= 1, "{x}+{w} vs {nx}");
    }
}
