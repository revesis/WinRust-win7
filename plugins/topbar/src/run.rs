//! topbar: run (split out of main.rs; shares its items through `super::*`).
use super::*;

static TILE_KEY_DOWN: AtomicBool = AtomicBool::new(false);
thread_local! { static CTRL_TAPS: Cell<CtrlTaps> = const { Cell::new(CtrlTaps::new()) }; }

/// Double Ctrl summons the middle bar: two *lone* Ctrl taps in a row. Any other key in between (Ctrl+C, Ctrl+V,
/// Ctrl+Shift) clears the state, so no shortcut ever ends up summoning the bar. The two taps must be close together.
#[derive(Clone, Copy)]
pub(crate) struct CtrlTaps {
    tap: bool,   // the last Ctrl press was a lone tap
    clean: bool, // nothing else was pressed while this Ctrl is down
    taken: bool, // this Ctrl press was ours: its release must go too
    down_at: u64, // when this Ctrl went down, ms
    up_at: u64,  // when that lone tap came up, ms
}

/// How long a Ctrl press may last and still count as a tap (a held Ctrl is a drag or a menu, not a tap).
const TAP_MS: u64 = 250;
/// The longest pause between the two taps.
const DOUBLE_MS: u64 = 400;

impl CtrlTaps {
    const fn new() -> CtrlTaps {
        CtrlTaps { tap: false, clean: false, taken: false, down_at: 0, up_at: 0 }
    }
    /// A Ctrl press: true when it is the second lone tap, i.e. the bar comes up now.
    fn press(&mut self, chord: bool, now: u64) -> bool {
        let was_tap = std::mem::replace(&mut self.tap, false);
        self.clean = !chord; // a Ctrl held with Alt/Shift/Win (or a mouse button) is a chord, never a lone tap
        self.down_at = now;
        let double = was_tap && !chord && self.up_at != 0 && now.saturating_sub(self.up_at) <= DOUBLE_MS;
        self.taken = double;
        double
    }
    /// A Ctrl release: true when the caller must swallow it (the press was taken).
    fn release(&mut self, now: u64) -> bool {
        let taken = std::mem::replace(&mut self.taken, false);
        let clean = std::mem::replace(&mut self.clean, false);
        if taken {
            return true;
        }
        // a tap is short: a Ctrl held through a drag or a menu must never count as one
        self.tap = clean && now.saturating_sub(self.down_at) <= TAP_MS;
        self.up_at = now;
        false
    }
    /// Any other key: a chord, not a tap.
    fn other(&mut self) {
        self.tap = false;
        self.clean = false;
    }
}
static WIN_DOWN: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0); // LWin 1, RWin 2, from every event the hook sees

/// TOPBAR_KEYLOG=1 makes the hook write every key it sees to %TEMP%\topbar-keys.log: the keys a shortcut takes
/// (and the switcher state behind that decision) are otherwise invisible, which is exactly what is needed when a
/// program reports that a key "does not work".
fn keylog_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("TOPBAR_KEYLOG").is_some())
}

unsafe fn keylog(k: &KBDLLHOOKSTRUCT, down: bool, owner: &str) {
    use std::io::Write;
    let Some(dir) = std::env::var_os("TEMP").map(std::path::PathBuf::from) else { return };
    let path = dir.join("topbar-keys.log");
    if std::fs::metadata(&path).map(|m| m.len() > 512 * 1024).unwrap_or(false) {
        let _ = std::fs::remove_file(&path); // a long session must not grow it without end
    }
    let held = |vk: u16| GetAsyncKeyState(vk as i32) < 0;
    let line = format!(
        "vk={:04x} {} flags={:03x} switcher={} shown={} alt={} ctrl={} shift={} owner={owner}\n",
        k.vkCode,
        if down { "down" } else { "up" },
        k.flags & 0xFF,
        u8::from(SWITCHING.load(Relaxed)),
        u8::from(SW_SHOWN.load(Relaxed)),
        u8::from(held(VK_MENU)),
        u8::from(held(VK_CONTROL)),
        u8::from(held(VK_SHIFT)),
    );
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        let _ = f.write_all(line.as_bytes());
    }
}

/// The Win keys Windows still holds down although their release already went by.
fn stuck_win(seen: u8, system: u8) -> u8 {
    system & !seen
}

/// The Windows "Run" box. `rundll32 shell32.dll,#61` cannot do it: ordinal 61 is RunFileDlg(hwnd, icon, dir, title,
/// prompt, flags) and rundll32 passes other arguments. Its own thread: the box runs a modal loop until closed.
pub(crate) fn run_dialog() {
    std::thread::spawn(|| unsafe {
        let sh = LoadLibraryW(wide("shell32.dll").as_ptr());
        if let Some(f) = GetProcAddress(sh, 61 as *const u8) {
            type RunFileDlg = unsafe extern "system" fn(HWND, HICON, *const u16, *const u16, *const u16, u32);
            std::mem::transmute::<_, RunFileDlg>(f)(null_mut(), null_mut(), null(), null(), null(), 0);
        }
    });
}

/// Win+R and the Start menu's "Run": rs-launcher's own Run mode when it runs (history, folder completion, the WinRust
/// look), else the Windows box.
pub(crate) unsafe fn run_box() {
    let mut h: HWND = null_mut();
    EnumWindows(Some(find_launcher), &mut h as *mut _ as LPARAM);
    if h.is_null() {
        return run_dialog();
    }
    let mut pid = 0;
    GetWindowThreadProcessId(h, &mut pid);
    AllowSetForegroundWindow(pid); // the card must take the keyboard, or the typing goes to the window below
    PostMessageW(h, WM_HOTKEY, 2, 0); // id 2: Run mode (1 is its Alt+Space)
}

/// Win key on its own opens our Start. Runs on its own thread so a busy bar can never stall the system keyboard.
pub(crate) unsafe extern "system" fn kb_hook(n: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    if n >= 0 {
        let k = &*(l as *const KBDLLHOOKSTRUCT);
        let down0 = w == WM_KEYDOWN as usize || w == WM_SYSKEYDOWN as usize;
        // without explorer nobody handles the volume keys, and Surface's power + volume-up arrives as an injected Win+PrtSc
        // (the injected events are skipped below, so these two are taken before that check)
        if !EXPLORER_UP.load(Relaxed) {
            let vol = [(VK_VOLUME_UP, 0), (VK_VOLUME_DOWN, 1), (VK_VOLUME_MUTE, 2)].into_iter().find(|&(vk, _)| k.vkCode == vk as u32);
            if let Some((_, v)) = vol {
                if down0 {
                    PostMessageW(BAR.load(Relaxed) as HWND, VOLKEY, v, 0);
                }
                return 1;
            }
            if k.vkCode == VK_SNAPSHOT as u32 && k.flags & LLKHF_INJECTED != 0 {
                if down0 {
                    PostMessageW(BAR.load(Relaxed) as HWND, SNIP, 1, 0);
                }
                return 1;
            }
        }
        let win_bit = match k.vkCode as u16 { VK_LWIN => 1, VK_RWIN => 2, _ => 0 };
        if win_bit != 0 {
            if down0 { WIN_DOWN.fetch_or(win_bit, Relaxed) } else { WIN_DOWN.fetch_and(!win_bit, Relaxed) };
        } else if down0 && k.flags & LLKHF_INJECTED == 0 {
            // a lost release leaves Win held: typing G then opened the Game Bar (#308)
            let sys = (GetAsyncKeyState(VK_LWIN as i32) < 0) as u8 | ((GetAsyncKeyState(VK_RWIN as i32) < 0) as u8) << 1;
            let stuck = stuck_win(WIN_DOWN.load(Relaxed), sys);
            for (bit, vk) in [(1, VK_LWIN), (2, VK_RWIN)] {
                if stuck & bit != 0 {
                    win_release(vk);
                }
            }
        }
        if k.flags & LLKHF_INJECTED == 0 {
            if keylog_on() {
                keylog(&k, down0, ""); // unsafe: the hook runs inside the unsafe extern fn
            }
            // Win+Shift+S is our own region clipper (also under Explorer); without explorer nobody opens the screen
            // capture either: PrtSc (when Windows is set to snip with it; otherwise it copies the screen by itself) does it here
            let held = |vk: u16| GetAsyncKeyState(vk as i32) < 0;
            // Double Ctrl: the middle bar comes up, or goes away again. Only two lone Ctrl taps count - any other key in
            // between (Ctrl+C, Ctrl+V, Ctrl+Shift) clears the state, so no shortcut ever ends up summoning the bar. The
            // first tap passes through untouched (a lone Ctrl does nothing), the second is swallowed: it must not reach
            // the app behind.
            if matches!(k.vkCode as u16, VK_CONTROL | VK_LCONTROL | VK_RCONTROL) {
                // a mouse button down means Ctrl+click, not a tap to type with
                let chord = held(VK_MENU) || held(VK_SHIFT) || held(VK_LWIN) || held(VK_RWIN) || held(VK_LBUTTON) || held(VK_RBUTTON);
                let (double, swallow) = CTRL_TAPS.with(|c| {
                    let mut taps = c.get();
                    let double = down0 && taps.press(chord, now_ms());
                    let swallow = !down0 && taps.release(now_ms());
                    c.set(taps);
                    (double, swallow)
                });
                if swallow {
                    return 1;
                }
                if double && middle() {
                    PostMessageW(BAR.load(Relaxed) as HWND, SUMMON, 0, 0);
                    return 1;
                }
            } else if down0 {
                CTRL_TAPS.with(|c| {
                    let mut taps = c.get();
                    taps.other();
                    c.set(taps);
                });
            }
            // Ctrl+Alt+T opens a terminal, Ctrl+Alt+Shift+T runs the same tiling action as the bar settings window.
            if k.vkCode == b'T' as u32 {
                if !down0 {
                    if TILE_KEY_DOWN.swap(false, Relaxed) { return 1; }
                } else if held(VK_CONTROL) && held(VK_MENU) && !held(VK_LWIN) && !held(VK_RWIN) {
                    let shift = held(VK_SHIFT);
                    if !TILE_KEY_DOWN.swap(true, Relaxed) {
                        PostMessageW(BAR.load(Relaxed) as HWND, if shift { TILE_WINDOWS } else { OPEN_TERMINAL }, 0, 0);
                    }
                    return 1;
                }
            }
            let snip_key = !EXPLORER_UP.load(Relaxed) && k.vkCode == VK_SNAPSHOT as u32;
            let win_shift_s = k.vkCode == b'S' as u32 && down0 && (held(VK_LWIN) || held(VK_RWIN)) && held(VK_SHIFT);
            if snip_key || win_shift_s {
                if down0 {
                    WIN_ALONE.store(false, Relaxed);
                    if win_shift_s {
                        // a key between Win down and up, so Windows does not open its Start menu on the release
                        keybd_event(0xE8, 0, 0, 0);
                        keybd_event(0xE8, 0, KEYEVENTF_KEYUP, 0);
                    }
                    PostMessageW(BAR.load(Relaxed) as HWND, SNIP, snip_key as usize, 0); // wp 1: PrtSc, 0: Win+Shift+S
                }
                return 1;
            }
            // Win+1..9: the n-th app button of the bar (Windows 11 taskbar behaviour)
            if (0x31..=0x39).contains(&k.vkCode) && (held(VK_LWIN) || held(VK_RWIN)) && !held(VK_CONTROL) && !held(VK_MENU) && !held(VK_SHIFT) {
                if down0 {
                    WIN_ALONE.store(false, Relaxed);
                    keybd_event(0xE8, 0, 0, 0); // a key between Win down and up: no Start menu on release
                    keybd_event(0xE8, 0, KEYEVENTF_KEYUP, 0);
                    PostMessageW(BAR.load(Relaxed) as HWND, WIN_NUM, k.vkCode as usize - 0x31, 0);
                }
                return 1;
            }
            // Win+Space / Win+Shift+Space: without explorer nobody switches the keyboard layout (Alt+Shift still works, the
            // system handles that one itself). Our own Start in front: the system switcher's request never reaches the elevated
            // bar (UIPI drops it), so it is done here too (#105).
            if (!EXPLORER_UP.load(Relaxed) || own_foreground()) && k.vkCode == VK_SPACE as u32 && (held(VK_LWIN) || held(VK_RWIN)) && !held(VK_CONTROL) && !held(VK_MENU) {
                if down0 {
                    WIN_ALONE.store(false, Relaxed);
                    keybd_event(0xE8, 0, 0, 0); // a key between Win down and up: no Start menu on release
                    keybd_event(0xE8, 0, KEYEVENTF_KEYUP, 0);
                    PostMessageW(BAR.load(Relaxed) as HWND, NEXT_LANG, held(VK_SHIFT) as usize, 0);
                }
                return 1;
            }
            // Win+R: always our Run box, also while Explorer runs (lent to Settings, or not replaced): its own box is the plain one
            if k.vkCode == b'R' as u32 && (held(VK_LWIN) || held(VK_RWIN)) && !held(VK_CONTROL) && !held(VK_MENU) && !held(VK_SHIFT) {
                if down0 {
                    WIN_ALONE.store(false, Relaxed);
                    keybd_event(0xE8, 0, 0, 0); // a key between Win down and up: no Start menu on release
                    keybd_event(0xE8, 0, KEYEVENTF_KEYUP, 0);
                    run_box();
                }
                return 1;
            }
            // Win+S: our search card when it runs (rust-search switches Windows' own search off, so Win+S opened nothing)
            if k.vkCode == b'S' as u32 && (held(VK_LWIN) || held(VK_RWIN)) && !held(VK_CONTROL) && !held(VK_MENU) && !held(VK_SHIFT) {
                let h = FindWindowW(wide("rs_launcher").as_ptr(), null());
                if !h.is_null() {
                    if down0 {
                        WIN_ALONE.store(false, Relaxed);
                        keybd_event(0xE8, 0, 0, 0); // a key between Win down and up: no Start menu on release
                        keybd_event(0xE8, 0, KEYEVENTF_KEYUP, 0);
                        let mut pid = 0;
                        GetWindowThreadProcessId(h, &mut pid);
                        AllowSetForegroundWindow(pid);
                        PostMessageW(h, WM_HOTKEY, 1, 0); // id 1: search mode, like its Alt+Space
                    }
                    return 1;
                }
            }
            // Win+V: clipboard history is Explorer's; without it, ours (#171)
            if !EXPLORER_UP.load(Relaxed) && k.vkCode == b'V' as u32 && (held(VK_LWIN) || held(VK_RWIN)) && !held(VK_CONTROL) && !held(VK_MENU) && !held(VK_SHIFT) {
                if down0 {
                    WIN_ALONE.store(false, Relaxed);
                    keybd_event(0xE8, 0, 0, 0); // a key between Win down and up: no Start menu on release
                    keybd_event(0xE8, 0, KEYEVENTF_KEYUP, 0);
                    PostMessageW(BAR.load(Relaxed) as HWND, WIN_V, 0, 0);
                }
                return 1;
            }
            // Win+X: our power-user menu (the one Start's right click opens); Explorer's needs its own taskbar, which is hidden
            if k.vkCode == b'X' as u32 && (held(VK_LWIN) || held(VK_RWIN)) && !held(VK_CONTROL) && !held(VK_MENU) && !held(VK_SHIFT) {
                if down0 {
                    WIN_ALONE.store(false, Relaxed);
                    keybd_event(0xE8, 0, 0, 0); // a key between Win down and up: no Start menu on release
                    keybd_event(0xE8, 0, KEYEVENTF_KEYUP, 0);
                    PostMessageW(BAR.load(Relaxed) as HWND, WIN_X, 0, 0);
                }
                return 1;
            }
            let down = w == WM_KEYDOWN as usize || w == WM_SYSKEYDOWN as usize;
            let bar = BAR.load(Relaxed) as HWND;
            // Alt+Tab: our own switcher. Without explorer Windows only flips to the next window blindly, and a fullscreen
            // game often takes the focus straight back.
            if k.vkCode == VK_TAB as u32 && k.flags & LLKHF_ALTDOWN != 0 && GetAsyncKeyState(VK_CONTROL as i32) >= 0 {
                if down {
                    SWITCHING.store(true, Relaxed);
                    PostMessageW(bar, ALT_TAB, (GetAsyncKeyState(VK_SHIFT as i32) < 0) as usize, 0);
                }
                return 1;
            }
            // The switcher owns the arrows, Enter and Delete - but only while its window is really on screen. A flag
            // left set (a message lost, a window rebuilt) must never make Enter dead in every other program.
            if SWITCHING.load(Relaxed) && !SW_SHOWN.load(Relaxed) {
                SWITCHING.store(false, Relaxed);
            }
            if SWITCHING.load(Relaxed) {
                if k.vkCode == VK_ESCAPE as u32 && down {
                    SWITCHING.store(false, Relaxed);
                    PostMessageW(bar, ALT_UP, 1, 0);
                    return 1;
                }
                // the switcher owns these keys while open (they must not reach the app behind it, #92)
                if matches!(k.vkCode as u16, VK_LEFT | VK_RIGHT | VK_UP | VK_DOWN | VK_DELETE | VK_RETURN) {
                    if down {
                        match k.vkCode as u16 {
                            VK_LEFT | VK_UP => { PostMessageW(bar, ALT_TAB, 1, 0); }
                            VK_RIGHT | VK_DOWN => { PostMessageW(bar, ALT_TAB, 0, 0); }
                            VK_DELETE => { PostMessageW(bar, ALT_UP, 2, 0); }
                            _ => {
                                // Enter: switch now; the Alt release afterwards must not open the menu bar
                                SWITCHING.store(false, Relaxed);
                                PostMessageW(bar, ALT_UP, 0, 0);
                                keys(&[0xE8]);
                            }
                        }
                    }
                    return 1;
                }
                if matches!(k.vkCode as u16, VK_LMENU | VK_RMENU | VK_MENU) && !down {
                    SWITCHING.store(false, Relaxed);
                    keys(&[0xE8]); // the target app must not take the lone Alt release as "open the menu bar"
                    PostMessageW(bar, ALT_UP, 0, 0);
                }
            }
            // Esc puts the summoned middle bar away; its own panels (Start, the flyouts) keep Esc themselves, and the
            // app behind gets it back as soon as the bar is gone
            if middle() && crate::summoned() && !fly::any_open() && k.vkCode == VK_ESCAPE as u32 && down0 {
                PostMessageW(BAR.load(Relaxed) as HWND, DISMISS, 0, 0);
                return 1;
            }
            if k.vkCode == VK_LWIN as u32 || k.vkCode == VK_RWIN as u32 {
                if down {
                    // A modifier held *before* the Win press is not a key down the hook still sees: Ctrl+Win (or Alt/Win,
                    // Shift+Win) arrives as "Ctrl down, Win down, Win up" and used to open Start on that release.
                    let chord = held(VK_CONTROL) || held(VK_MENU) || held(VK_SHIFT);
                    WIN_ALONE.store(!chord, Relaxed);
                } else if WIN_ALONE.swap(false, Relaxed) && !held(VK_CONTROL) && !held(VK_MENU) && !held(VK_SHIFT) {
                    // A lone Win *release* is what opens Windows' own Start. An E8 sent from here used to be queued behind
                    // the release already being dispatched, so the shell sometimes saw no other key in time and opened its
                    // Start on top of ours. Swallow the real release and hand the shell an E8 and then a synthetic Win-up:
                    // it sees a key between down and up (so no Start), and the synthetic up still clears the Win key for
                    // everything else (our own hook skips it: injected). A Win+key chord never reaches here: the key down
                    // clears WIN_ALONE before the release.
                    let sent = win_release(k.vkCode as u16);
                    PostMessageW(BAR.load(Relaxed) as HWND, WIN_START, 0, 0);
                    if sent {
                        return 1; // not sent (UIPI, secure desktop): the real release must get through
                    }
                }
            } else if down {
                WIN_ALONE.store(false, Relaxed); // Win+something else: a shortcut, not a Start press
            }
        }
    }
    CallNextHookEx(null_mut(), n, w, l)
}

#[cfg(test)]
mod tests {
    use super::{stuck_win, CtrlTaps};

    #[test]
    fn two_lone_ctrl_taps_summon_and_its_release_is_swallowed() {
        let mut t = CtrlTaps::new();
        assert!(!t.press(false, 1000));
        assert!(!t.release(1050));
        assert!(t.press(false, 1200)); // the second lone tap: the bar comes up
        assert!(t.release(1250)); // and its release goes with it
        assert!(!t.press(false, 1300)); // a third tap starts over
    }

    #[test]
    fn a_key_between_the_taps_is_a_shortcut_not_a_summon() {
        let mut t = CtrlTaps::new();
        assert!(!t.press(false, 1000));
        t.other(); // the C of a Ctrl+C
        assert!(!t.release(1100));
        assert!(!t.press(false, 1200));
        // and a slow pair is not a double tap either
        let mut t = CtrlTaps::new();
        assert!(!t.press(false, 1000));
        assert!(!t.release(1100));
        assert!(!t.press(false, 1700));
    }

    #[test]
    fn a_ctrl_chord_never_counts_as_a_tap() {
        let mut t = CtrlTaps::new();
        assert!(!t.press(true, 1000)); // Ctrl+Shift held
        assert!(!t.release(1100));
        assert!(!t.press(false, 1200)); // the press before was a chord, not a lone tap
    }

    #[test]
    fn only_a_released_win_key_is_stuck() {
        assert_eq!(stuck_win(0, 1), 1);
        assert_eq!(stuck_win(1, 1), 0); // really held
        assert_eq!(stuck_win(2, 3), 1);
        assert_eq!(stuck_win(1, 0), 0); // Windows cannot say (an elevated app in front)
    }
}

// ---------- drawing ----------
