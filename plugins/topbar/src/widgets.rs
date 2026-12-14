//! topbar: widgets: the built-in processor and memory ones (#205) and the mods'. The `widget` blocks of the mods run in rs-launcher (with the user's normal rights, never in this
//! elevated bar); their texts arrive in %LOCALAPPDATA%\WinRust\widgets.txt, one per line, rewritten only when one
//! changes. They sit as small pills between the tray icons and the system group. Not on a side bar: text does not fit.
use super::*;
use std::sync::Mutex;

static TEXTS: Mutex<Vec<String>> = Mutex::new(Vec::new());
static STAMP: Mutex<Option<std::time::SystemTime>> = Mutex::new(None);

fn file() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(|a| PathBuf::from(a).join(r"WinRust\widgets.txt"))
}

static OWN: Mutex<Vec<String>> = Mutex::new(Vec::new()); // the built-in ones, left of the mods'
static TIMES: Mutex<(u64, u64)> = Mutex::new((0, 0)); // (idle, total) processor time at the last look

/// Percent busy between two (idle, total) readings.
fn busy(was: (u64, u64), now: (u64, u64)) -> u64 {
    let (idle, total) = (now.0.saturating_sub(was.0), now.1.saturating_sub(was.1));
    if total == 0 { 0 } else { (total.saturating_sub(idle) * 100 + total / 2) / total }
}

fn own() -> Vec<String> {
    use windows_sys::Win32::System::{SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX}, Threading::GetSystemTimes};
    let mut v = Vec::new();
    if crate::opt(Opt::CpuWidget) != 0 {
        let mut t: [FILETIME; 3] = unsafe { zeroed() };
        let [idle, kernel, user] = &mut t;
        unsafe { GetSystemTimes(idle, kernel, user) };
        let n = |f: &FILETIME| (f.dwHighDateTime as u64) << 32 | f.dwLowDateTime as u64;
        let now = (n(&t[0]), n(&t[1]) + n(&t[2])); // kernel time includes the idle time
        let was = std::mem::replace(&mut *TIMES.lock().unwrap(), now);
        v.push(format!("CPU {}%", busy(was, now)));
    }
    if crate::opt(Opt::MemWidget) != 0 {
        let mut m: MEMORYSTATUSEX = unsafe { zeroed() };
        m.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
        unsafe { GlobalMemoryStatusEx(&mut m) };
        v.push(format!("RAM {}%", m.dwMemoryLoad));
    }
    v
}

fn texts() -> Vec<String> {
    let mut v = OWN.lock().unwrap().clone();
    v.extend(TEXTS.lock().unwrap().iter().cloned());
    v
}

/// Once a second: true when a widget's text changed.
pub(crate) fn poll() -> bool {
    let new = own();
    let changed = std::mem::replace(&mut *OWN.lock().unwrap(), new.clone()) != new;
    poll_mods() | changed
}

/// Reads the file again when it changed; true when the texts did.
fn poll_mods() -> bool {
    let Some(f) = file() else { return false };
    let stamp = std::fs::metadata(&f).and_then(|m| m.modified()).ok();
    if *STAMP.lock().unwrap() == stamp {
        return false;
    }
    *STAMP.lock().unwrap() = stamp;
    let new = parse(&std::fs::read_to_string(&f).unwrap_or_default());
    let mut t = TEXTS.lock().unwrap();
    let changed = *t != new;
    *t = new;
    changed
}

/// At most 6 widgets of at most 40 characters: a mod must not push the tray off the bar.
fn parse(s: &str) -> Vec<String> {
    s.lines().map(str::trim).filter(|l| !l.is_empty()).map(|l| l.chars().take(40).collect()).take(6).collect()
}

const PAD: i32 = 10; // inside a pill, each side
const GAP: i32 = 4;

/// The width the widgets take on the bar (0 without any, or on a side bar).
pub(crate) fn width() -> i32 {
    let t = texts();
    if t.is_empty() || vert() {
        return 0;
    }
    unsafe {
        let [_, f_small, _, _] = bar_fonts();
        let dc = CreateCompatibleDC(null_mut());
        let w: i32 = t.iter().map(|s| text_size(dc, f_small, s).0 + 2 * sc(PAD) + sc(GAP)).sum();
        DeleteDC(dc);
        w + sc(GAP)
    }
}

pub(crate) unsafe fn paint(dc: HDC, x0: i32, top: i32, bot: i32, win: i32, lens: Option<&Lens>) {
    let t = texts();
    if t.is_empty() || vert() {
        return;
    }
    let [_, f_small, _, _] = bar_fonts();
    let mut x = x0 + sc(GAP);
    let (pt, pb) = (top + sc(4), bot - sc(4));
    for s in &t {
        let w = text_size(dc, f_small, s).0 + 2 * sc(PAD);
        // on the glass dock a widget is a frosted chip, not a dark slab
        let chip = if dock() { glass_boost(0.5) } else { mix(pal().bg, pal().hover, 0.8) };
        // the chip is an element of the row like the icons: it swells with the lens, and its label grows with it
        let (cx, cw) = lens_span(lens, x, w, win);
        fill(dc, RECT { left: cx, top: pt, right: cx + cw, bottom: pb }, chip, sc(8));
        SelectObject(dc, f_small);
        let rest = RECT { left: x, top: pt, right: x + w, bottom: pb };
        let scaled = lens_begin(dc, lens, rest);
        text(dc, s, rest, pal().text, DT_CENTER);
        if scaled {
            lens_end(dc);
        }
        x += w + sc(GAP);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn processor_load_is_the_share_not_idle() {
        assert_eq!(super::busy((100, 200), (150, 400)), 75);
        assert_eq!(super::busy((0, 0), (0, 0)), 0);
    }

    #[test]
    fn caps() {
        let many = (0..9).map(|i| format!("w{i}")).collect::<Vec<_>>().join("\n");
        assert_eq!(super::parse(&many).len(), 6);
        assert_eq!(super::parse(&"x".repeat(80))[0].chars().count(), 40);
        assert_eq!(super::parse("\n  \nCPU 5%\n"), vec!["CPU 5%"]);
    }
}
