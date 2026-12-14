// Own flyouts instead of the stock Windows ones: Start (search + all apps + power), Wi-Fi, volume, battery
// (+ brightness), calendar. One popup window; what it shows depends on `Kind`.
use super::*;
use std::sync::Mutex;
use std::{
    collections::HashMap,
    sync::atomic::{AtomicI32, Ordering::Relaxed},
};

#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
    Quick,
    Wifi,
    Vol, // the macOS-style sound popover: one slider, nothing else
    Cal,
    Start,
    Menu, // right-click menu of the bar
}

#[derive(Clone, Copy, PartialEq)]
enum Act {
    VolSlide,
    BrightSlide,
    Mute,
    WifiSwitch,
    Tile(u8),
    WifiMore,
    Net(usize),
    NetOff, // the connected network's Disconnect button (shown on hover)
    Ctx(u8), // an item of the Wi-Fi panel's right-click menu
    Settings(&'static str),
    Menu(u8),
    CalPrev,
    CalNext,
    CalToday,
    Note(u32), // dismiss this notification
    NoteOpen(u32), // read it in full (#339)
    NoteClear,
    App(usize), // index into the filtered list
    Media(u8),  // quick settings' player: 0 previous, 1 play / pause, 2 next
    Search,     // the launchpad's search field: it has the keyboard already, a click just keeps it open
}

/// Start's banner: the mod store lives in the search card (rs-launcher), opened on its "mods" page (hotkey id 3).
pub(crate) unsafe fn open_store() -> bool {
    let h = FindWindowW(wide("rs_launcher").as_ptr(), null());
    if h.is_null() {
        return false;
    }
    let mut pid = 0;
    GetWindowThreadProcessId(h, &mut pid);
    AllowSetForegroundWindow(pid); // the card must take the keyboard
    PostMessageW(h, WM_HOTKEY, 3, 0);
    true
}

/// The touch keyboard (TabTip), else the classic on-screen keyboard. Windows opens it by itself only for the Explorer shell.
pub fn touch_keyboard() {
    let tip = std::env::var_os("CommonProgramFiles").map(|p| std::path::PathBuf::from(p).join(r"microsoft shared\ink\TabTip.exe"));
    let exe = tip.filter(|p| p.is_file()).unwrap_or_else(|| "osk.exe".into());
    let _ = std::process::Command::new(exe).spawn();
}

struct Net {
    ssid: String,
    q: i32,
    secure: bool,
    profile: Option<String>,
    connected: bool,
    auth: i32,
    g: windows_sys::core::GUID, // the adapter that sees it
}

struct Conn {
    ssid: String,
    auth: i32,
    q: i32,
    rx: u32, // Mbps
    tx: u32,
    phy: &'static str,
}

fn auth_name(a: i32) -> &'static str {
    match a {
        1 => t!("Открытая", "Open", ja: "オープン", pt: "Aberta", zh: "开放"),
        2 => "WEP",
        3 => "WPA",
        4 => "WPA‑Personal",
        6 => "WPA2",
        7 => "WPA2‑Personal",
        8 => "WPA3",
        9 => "WPA3‑Personal",
        _ => t!("Защищено", "Secured", ja: "保護あり", pt: "Protegida", zh: "已加密"),
    }
}

fn phy_name(t: i32) -> &'static str {
    match t {
        7 => "Wi‑Fi 4",
        8 => "Wi‑Fi 5",
        10 => "Wi‑Fi 6",
        11 => "Wi‑Fi 7",
        4..=6 => "802.11a/b/g",
        _ => "Wi‑Fi",
    }
}

static APPS: Mutex<Vec<(String, Vec<u16>, String)>> = Mutex::new(Vec::new()); // Start menu shortcuts: (name, .lnk path, the exe's name as a second name to search by)
pub static PREVIEW: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false); // `--preview`: stays open without focus
static BRIGHT: AtomicI32 = AtomicI32::new(-1); // -1 = no controllable display (desktop PC)
// The app list starts under the store banner, or in its place (#352).

thread_local! {
    static FLY: Cell<Option<Kind>> = const { Cell::new(None) };
    static FH: Cell<HWND> = const { Cell::new(null_mut()) };
    static DEACT: Cell<(Option<Kind>, u64)> = const { Cell::new((None, 0)) }; // panel closed by losing focus, and when
    static CAL: Cell<(i32, i32)> = const { Cell::new((2026, 1)) };
    static NETS: RefCell<Vec<Net>> = const { RefCell::new(Vec::new()) };
    static CONN: RefCell<Option<Conn>> = const { RefCell::new(None) };
    static PASS: RefCell<Option<(usize, String)>> = const { RefCell::new(None) };
    static NOTE: RefCell<String> = const { RefCell::new(String::new()) };
    static CONNECTING: RefCell<Option<(String, u64)>> = const { RefCell::new(None) }; // the network being joined and since when: its row animates
    static CTX: RefCell<Option<(String, i32, i32, u64)>> = const { RefCell::new(None) }; // Wi-Fi right-click menu: network (by name: the list reorders), x, y (px), opened at
    static QUERY: RefCell<String> = const { RefCell::new(String::new()) };
    static SCROLL: Cell<usize> = const { Cell::new(0) };
    static SELALL: Cell<bool> = const { Cell::new(false) }; // Ctrl+A in the search: the next key replaces the query
    static ICONS: RefCell<HashMap<Vec<u16>, HICON>> = RefCell::new(HashMap::new()); // by path: the app list is reloaded and reordered
    static SEL: Cell<usize> = const { Cell::new(0) }; // Start: the row Enter opens (arrow keys move it)
    static OVER: Cell<Option<Act>> = const { Cell::new(None) };
    static DRAG: Cell<u8> = const { Cell::new(0) }; // 0 none, 1 volume slider, 2 brightness slider
    static MENU_X: Cell<i32> = const { Cell::new(0) };
    static CONFIRM: Cell<i32> = const { Cell::new(-1) };
    static FIN: Cell<(i32, i32)> = const { Cell::new((0, 0)) }; // where the open flyout rests
    static T0: Cell<u64> = const { Cell::new(0) }; // when it started opening
    static JUST: RefCell<(String, u64)> = const { RefCell::new((String::new(), 0)) }; // the app pinned last and when: its row pulses
    static GHOST: Cell<(HWND, u64, (i32, i32))> = const { Cell::new((null_mut(), 0, (0, 0))) }; // the closing flyout: window, start, position
}

/// January..December in the UI language; Japanese and Chinese name the month by its number (see `month_title`).
fn month_name(m: i32) -> &'static str {
    [
        t!("Январь", "January", ja: "1月", pt: "Janeiro", zh: "1月"),
        t!("Февраль", "February", ja: "2月", pt: "Fevereiro", zh: "2月"),
        t!("Март", "March", ja: "3月", pt: "Março", zh: "3月"),
        t!("Апрель", "April", ja: "4月", pt: "Abril", zh: "4月"),
        t!("Май", "May", ja: "5月", pt: "Maio", zh: "5月"),
        t!("Июнь", "June", ja: "6月", pt: "Junho", zh: "6月"),
        t!("Июль", "July", ja: "7月", pt: "Julho", zh: "7月"),
        t!("Август", "August", ja: "8月", pt: "Agosto", zh: "8月"),
        t!("Сентябрь", "September", ja: "9月", pt: "Setembro", zh: "9月"),
        t!("Октябрь", "October", ja: "10月", pt: "Outubro", zh: "10月"),
        t!("Ноябрь", "November", ja: "11月", pt: "Novembro", zh: "11月"),
        t!("Декабрь", "December", ja: "12月", pt: "Dezembro", zh: "12月"),
    ][(m.clamp(1, 12) - 1) as usize]
}

/// The calendar header: "Сентябрь 2026", "2026年9月".
fn month_title(y: i32, m: i32) -> String {
    match winrust_common::lang!() {
        winrust_common::Lang::Ja | winrust_common::Lang::Zh => format!("{y}年{m}月"),
        _ => format!("{} {y}", month_name(m)),
    }
}

/// Weekday initials of the calendar's first row, Monday first.
fn weekday_initials() -> [&'static str; 7] {
    [
        t!("Пн", "Mo", ja: "月", pt: "seg", zh: "一"),
        t!("Вт", "Tu", ja: "火", pt: "ter", zh: "二"),
        t!("Ср", "We", ja: "水", pt: "qua", zh: "三"),
        t!("Чт", "Th", ja: "木", pt: "qui", zh: "四"),
        t!("Пт", "Fr", ja: "金", pt: "sex", zh: "五"),
        t!("Сб", "Sa", ja: "土", pt: "sáb", zh: "六"),
        t!("Вс", "Su", ja: "日", pt: "dom", zh: "日"),
    ]
}

/// Weekday names, Monday first (the order the calendar uses).
fn weekday_names() -> [&'static str; 7] {
    [
        t!("Понедельник", "Monday", ja: "月曜日", pt: "segunda-feira", zh: "星期一"),
        t!("Вторник", "Tuesday", ja: "火曜日", pt: "terça-feira", zh: "星期二"),
        t!("Среда", "Wednesday", ja: "水曜日", pt: "quarta-feira", zh: "星期三"),
        t!("Четверг", "Thursday", ja: "木曜日", pt: "quinta-feira", zh: "星期四"),
        t!("Пятница", "Friday", ja: "金曜日", pt: "sexta-feira", zh: "星期五"),
        t!("Суббота", "Saturday", ja: "土曜日", pt: "sábado", zh: "星期六"),
        t!("Воскресенье", "Sunday", ja: "日曜日", pt: "domingo", zh: "星期日"),
    ]
}

/// The big date of the notification centre: "11 декабря", "12月11日".
fn day_month(d: i32, m: i32) -> String {
    match winrust_common::lang!() {
        winrust_common::Lang::Ja | winrust_common::Lang::Zh => format!("{m}月{d}日"),
        _ => format!("{d} {}", month_name(m)),
    }
}

// ---------- data ----------

/// Background: collects the Start menu shortcuts once.
pub fn load_apps() {
    fn walk(dir: &std::path::Path, depth: u8, out: &mut Vec<(String, Vec<u16>, String)>) {
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() && depth < 4 {
                walk(&p, depth + 1, out);
            } else if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("lnk")) {
                let name = p.file_stem().unwrap_or_default().to_string_lossy().to_string();
                if !name.to_lowercase().contains("uninstall") {
                    out.push((name, wide(&p.to_string_lossy()), String::new()));
                }
            }
        }
    }
    let mut v = Vec::new();
    for (var, sub) in [("ProgramData", r"Microsoft\Windows\Start Menu\Programs"), ("APPDATA", r"Microsoft\Windows\Start Menu\Programs")] {
        if let Some(b) = std::env::var_os(var) {
            walk(&PathBuf::from(b).join(sub), 0, &mut v);
        }
    }
    // Store apps (Settings, Calculator, Terminal, Photos...) have no .lnk: the shell's Apps folder lists them
    let have: std::collections::HashSet<String> = v.iter().map(|a| a.0.to_lowercase()).collect();
    for (name, id) in apps_folder() {
        let ok = id.contains('!') || id.to_lowercase().ends_with(".exe") || id.starts_with("Microsoft.Windows."); // apps, not docs / web links
        if ok && !have.contains(&name.to_lowercase()) && !name.to_lowercase().contains("uninstall") {
            v.push((name, wide(&format!(r"shell:AppsFolder\{id}")), String::new()));
        }
    }
    // the classic panels Windows' own search finds and neither list above has (#307)
    let sys = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    for (name, file) in [
        (t!("Программы и компоненты", "Programs and Features", ja: "プログラムと機能", pt: "Programas e Recursos", zh: "程序和功能"), "appwiz.cpl"),
        (t!("Диспетчер устройств", "Device Manager", ja: "デバイス マネージャー", pt: "Gerenciador de Dispositivos", zh: "设备管理器"), "devmgmt.msc"),
        (t!("Управление дисками", "Disk Management", ja: "ディスクの管理", pt: "Gerenciamento de Disco", zh: "磁盘管理"), "diskmgmt.msc"),
        (t!("Сетевые подключения", "Network Connections", ja: "ネットワーク接続", pt: "Conexões de Rede", zh: "网络连接"), "ncpa.cpl"),
        (t!("Свойства системы", "System Properties", ja: "システムのプロパティ", pt: "Propriedades do Sistema", zh: "系统属性"), "sysdm.cpl"),
    ] {
        v.push((name.to_string(), wide(&format!(r"{sys}\System32\{file}")), String::new()));
    }
    v.sort_by_key(|a| a.0.to_lowercase());
    v.dedup_by(|a, b| a.0.eq_ignore_ascii_case(&b.0));
    // the name of the exe a shortcut starts, as one more name to search by (a browser shortcut called "Supermium" answers
    // to "chrome" too). Each .lnk is read for it once: what the previous open found is kept, so a re-read is rare.
    let known: std::collections::HashMap<Vec<u16>, String> = APPS.lock().unwrap().iter().filter(|a| !a.2.is_empty()).map(|a| (a.1.clone(), a.2.clone())).collect();
    let mut com = false;
    for a in &mut v {
        if let Some(x) = known.get(&a.1) {
            a.2 = x.clone();
        } else if wstr(&a.1).to_lowercase().ends_with(".lnk") {
            if !com {
                let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }; // IShellLink needs COM on this thread
                com = true;
            }
            a.2 = unsafe { alias_of(&a.0, &a.1) };
        }
    }
    if com {
        unsafe { CoUninitialize() };
    }
    // a row for every Start menu folder with several apps in it (#273): "group:<folder>" opens and closes it
    let mut count = std::collections::BTreeMap::<String, u32>::new();
    v.iter().filter_map(|a| group_of(&wstr(&a.1)).map(str::to_string)).for_each(|g| *count.entry(g).or_default() += 1);
    v.extend(count.into_iter().filter(|c| c.1 > 1).map(|(g, _)| { let id = wide(&format!("{GROUP}{g}")); (g, id, String::new()) }));
    v.sort_by_key(|a| a.0.to_lowercase());
    *APPS.lock().unwrap() = v;
}

/// The name a shortcut's exe goes by, lower-case ("chrome" for Supermium's chrome.exe, "devenv" for Visual Studio); ""
/// when the shortcut starts no file of its own (a Store app) or that name is the label already.
unsafe fn alias_of(name: &str, path: &[u16]) -> String {
    let target = lnk_target(path); // lower-case, "" when it has none
    let stem = std::path::Path::new(&target).file_stem().unwrap_or_default().to_string_lossy().to_string();
    if stem.is_empty() || stem.eq_ignore_ascii_case(name) { String::new() } else { stem }
}

const GROUP: &str = "group:";
static OPEN_GROUP: Mutex<String> = Mutex::new(String::new());

/// The Start menu folder a shortcut sits in (the first one below "Programs").
fn group_of(path: &str) -> Option<&str> {
    path.split_once(r"\Start Menu\Programs\")?.1.split_once('\\').map(|p| p.0)
}

/// The list with nothing typed: `first` (the pinned apps), then loose apps and folders A to Z; the open folder's apps under it.
fn grouped(paths: &[String], first: Vec<usize>, open: &str) -> Vec<usize> {
    let has_row = |g: &str| paths.iter().any(|p| p.strip_prefix(GROUP) == Some(g));
    let mut v = first;
    let pinned = v.len();
    for i in 0..paths.len() {
        if v[..pinned].contains(&i) || group_of(&paths[i]).is_some_and(has_row) {
            continue;
        }
        v.push(i);
        if let Some(g) = paths[i].strip_prefix(GROUP).filter(|g| *g == open) {
            let own: Vec<usize> = (0..paths.len()).filter(|&k| group_of(&paths[k]) == Some(g) && !v[..pinned].contains(&k)).collect();
            v.extend(own);
        }
    }
    v
}

/// (display name, app id) of everything in the shell's Apps folder (what the Windows Start menu lists).
pub fn apps_folder() -> Vec<(String, String)> {
    use windows::Win32::{
        UI::Shell::{BHID_EnumItems, FOLDERID_AppsFolder, IEnumShellItems, IShellItem, KF_FLAG_DEFAULT, SHGetKnownFolderItem, SIGDN, SIGDN_NORMALDISPLAY, SIGDN_PARENTRELATIVEPARSING},
    };
    // ole32's CoTaskMemFree: the `windows` crate binds it to combase.dll, absent on Windows 7
    use winrust_common::com::co_task_mem_free as CoTaskMemFree;
    let mut out = vec![];
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED); // this runs on its own thread
        let Ok(folder) = SHGetKnownFolderItem::<IShellItem>(&FOLDERID_AppsFolder, KF_FLAG_DEFAULT, None) else { return out };
        let Ok(en) = folder.BindToHandler::<_, IEnumShellItems>(None, &BHID_EnumItems) else { return out };
        loop {
            let mut items = [None];
            let mut got = 0u32;
            if en.Next(&mut items, Some(&mut got)).is_err() || got == 0 {
                break;
            }
            let Some(it) = items[0].take() else { break };
            let name = |k: SIGDN| {
                it.GetDisplayName(k).ok().map(|p| {
                    let s = p.to_string().unwrap_or_default();
                    CoTaskMemFree(Some(p.0 as *const _));
                    s
                })
            };
            if let (Some(n), Some(id)) = (name(SIGDN_NORMALDISPLAY), name(SIGDN_PARENTRELATIVEPARSING)) {
                out.push((n, id));
            }
        }
    }
    out
}

const EN_KEYS: &str = "qwertyuiop[]asdfghjkl;'zxcvbnm,.`";
const RU_KEYS: &str = "йцукенгшщзхъфывапролджэячсмитьбюё";

/// The same keys typed in the other layout: "сркщьу" -> "chrome", "ntktuhfv" -> "телеграм".
fn flip_layout(q: &str) -> String {
    let (en, ru): (Vec<char>, Vec<char>) = (EN_KEYS.chars().collect(), RU_KEYS.chars().collect());
    q.chars().map(|c| en.iter().position(|&x| x == c).map(|i| ru[i]).or_else(|| ru.iter().position(|&x| x == c).map(|i| en[i])).unwrap_or(c)).collect()
}

/// How well an app name matches the query (both lower-case): 0 the name starts with it, 1 a word does, 2 the word
/// initials do ("vsc" = Visual Studio Code), 3 it is somewhere inside; None = no match.
fn score(name: &str, q: &str) -> Option<u8> {
    if q.is_empty() {
        return None;
    }
    let words: Vec<&str> = name.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect();
    let initials: String = words.iter().filter_map(|w| w.chars().next()).collect();
    if name.starts_with(q) {
        Some(0)
    } else if words.iter().any(|w| w.starts_with(q)) {
        Some(1)
    } else if q.chars().count() >= 2 && initials.starts_with(q) {
        Some(2)
    } else if name.contains(q) {
        Some(3)
    } else {
        None
    }
}

// ---------- apps pinned to the Start panel (empty at first; added from right-click menus) ----------

static PINNED: Mutex<Vec<String>> = Mutex::new(Vec::new()); // paths of .lnk / .exe files, in the order they were added

fn pin_file() -> PathBuf {
    appdata_file("topbar-start.txt")
}

fn pinned_load() {
    *PINNED.lock().unwrap() = std::fs::read_to_string(pin_file()).map(|s| s.lines().filter(|l| !l.is_empty()).map(str::to_string).collect()).unwrap_or_default();
}

fn wstr(w: &[u16]) -> String {
    String::from_utf16_lossy(&w[..w.iter().position(|&c| c == 0).unwrap_or(w.len())])
}

pub fn start_pinned(path: &str) -> bool {
    PINNED.lock().unwrap().iter().any(|p| p.eq_ignore_ascii_case(path))
}

/// Files dropped on the open Start panel are added to it; the panel stays open and the new row pulses.
unsafe fn on_files(hw: HWND, hd: HDROP) {
    let n = DragQueryFileW(hd, u32::MAX, null_mut(), 0);
    let mut added = vec![];
    for i in 0..n {
        let len = DragQueryFileW(hd, i, null_mut(), 0) as usize;
        let mut b = vec![0u16; len + 1];
        DragQueryFileW(hd, i, b.as_mut_ptr(), b.len() as u32);
        let path = String::from_utf16_lossy(&b[..len]);
        if start_pin(&path) {
            added.push(std::path::Path::new(&path).file_stem().unwrap_or_default().to_string_lossy().to_string());
        }
    }
    DragFinish(hd);
    note(&match added.len() {
        0 => t!("Уже в Пуске", "Already in Start", ja: "すでにスタートにあります", pt: "Já está no Iniciar", zh: "已在开始菜单中").to_string(),
        1 => format!("Added to Start: {}", added[0]),
        n => format!("Added {n} items to Start"),
    });
    KillTimer(hw, 6);
    InvalidateRect(hw, null(), 0);
    force_fg(hw); // active again, so a later click elsewhere closes it as usual
}

/// Adds the app to the Start panel unless it is already there (a drop on the Start button). true = it was added.
pub fn start_pin(path: &str) -> bool {
    if start_pinned(path) {
        return false;
    }
    start_toggle(path);
    JUST.set((path.to_string(), unsafe { now_ms() }));
    true
}

pub fn is_open(k: Kind) -> bool {
    FLY.get() == Some(k)
}

pub fn any_open() -> bool {
    FLY.get().is_some()
}

/// Short status line shown at the bottom of the open panel (Start: "Added to Start: ...").
pub fn note(s: &str) {
    NOTE.set(s.to_string());
}

/// Adds the app to the Start panel, or removes it when it is already there.
pub fn start_toggle(path: &str) {
    let mut p = PINNED.lock().unwrap();
    match p.iter().position(|x| x.eq_ignore_ascii_case(path)) {
        Some(i) => drop(p.remove(i)),
        None => p.push(path.to_string()),
    }
    let _ = std::fs::write(pin_file(), p.join("\n"));
}

static EXE_GEN: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Programs that have no Start menu shortcut (a loose loliland.exe): asks rust-search for .exe files matching what is typed
/// and adds them to the app list, where the normal ranking picks them up. Debounced; the panel repaints when they arrive.
fn find_loose_exes(hw: HWND) {
    let q = QUERY.with_borrow(|q| q.trim().to_string());
    let gen_ = EXE_GEN.fetch_add(1, Relaxed) + 1;
    let rs = PathBuf::from(std::env::var_os("ProgramFiles").unwrap_or_default()).join(r"rs-search\rs.exe");
    if q.chars().count() < 2 || !rs.is_file() {
        return;
    }
    let hw = hw as isize;
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(200));
        if EXE_GEN.load(Relaxed) != gen_ {
            return; // typed on: a newer search is coming
        }
        // straight to the service's pipe: no rs.exe process per query (and no full disk scan when the service is down)
        let found = winrust_common::search::ask_all(&q);
        let mut apps = APPS.lock().unwrap();
        let mut added = false;
        for line in found.iter().filter(|l| l.to_lowercase().ends_with(".exe")).take(12) {
            let w = wide(line);
            if apps.iter().any(|a| a.1 == w) {
                continue;
            }
            let name = std::path::Path::new(line).file_stem().unwrap_or_default().to_string_lossy().to_string();
            apps.push((name, w, String::new()));
            added = true;
        }
        drop(apps);
        if added {
            unsafe { InvalidateRect(hw as HWND, null(), 0) };
        }
    });
}

fn filtered() -> Vec<usize> {
    let q = QUERY.with_borrow(|q| q.to_lowercase());
    let mut apps = APPS.lock().unwrap();
    if q.is_empty() {
        let pinned = PINNED.lock().unwrap();
        // nothing pinned yet: every app, like Windows' "All apps" (an empty Start read as "no apps found", #72)
        // nothing typed: what the user pinned (an app that is not a Start menu shortcut joins the list on demand), then the
        // rest, so one pinned app does not hide all the others (#273)
        let v: Vec<usize> = pinned
            .iter()
            .map(|p| {
                let w = wide(p);
                apps.iter().position(|a| a.1 == w).unwrap_or_else(|| {
                    let stem = std::path::Path::new(p).file_stem().unwrap_or_default().to_string_lossy().to_string();
                    let name: String = stem.chars().take(1).flat_map(char::to_uppercase).chain(stem.chars().skip(1)).collect();
                    apps.push((name, w, String::new()));
                    apps.len() - 1
                })
            })
            .collect();
        let paths: Vec<String> = apps.iter().map(|a| wstr(&a.1)).collect();
        return grouped(&paths, v, &OPEN_GROUP.lock().unwrap());
    }
    // typed in the wrong layout: those matches come after the direct ones
    let fq = flip_layout(&q);
    let mut v: Vec<(u8, u32, usize)> = apps
        .iter()
        .enumerate()
        .filter(|(_, a)| !wstr(&a.1).starts_with(GROUP))
        .filter_map(|(i, a)| {
            let n = a.0.to_lowercase();
            // the shortcut's exe answers too, one step below a hit on the label itself ("chrome" -> Supermium)
            let s = score(&n, &q)
                .or_else(|| score(&a.2, &q).map(|s| s + 1))
                .or_else(|| score(&n, &fq).map(|s| s + 4))
                .or_else(|| score(&a.2, &fq).map(|s| s + 5))?;
            Some((s, u32::MAX - uses(&n), i))
        })
        .collect();
    v.sort_unstable(); // best match, then most launched, then alphabetical (the list is sorted by name)
    v.into_iter().map(|x| x.2).collect()
}

/// The built-in panel through the video driver (`\\.\LCD`, what Windows' own slider talks to): needs no admin rights and no
/// PowerShell. IOCTL_VIDEO_QUERY_DISPLAY_BRIGHTNESS 0x230498 answers (policy, AC %, DC %); IOCTL_VIDEO_SET_DISPLAY_BRIGHTNESS
/// 0x23049C takes the same three bytes (policy 3: both). No panel (a desktop PC) = the open fails.
fn lcd_io(code: u32, input: Option<[u8; 3]>) -> Option<[u8; 3]> {
    use windows_sys::Win32::{
        Storage::FileSystem::{CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING},
        System::IO::DeviceIoControl,
    };
    unsafe {
        let h = CreateFileW(wide(r"\\.\LCD").as_ptr(), 0xC000_0000, FILE_SHARE_READ | FILE_SHARE_WRITE, null(), OPEN_EXISTING, 0, null_mut());
        if h == INVALID_HANDLE_VALUE {
            return None;
        }
        let (mut out, mut n) = ([0u8; 3], 0u32);
        let ok = match input {
            Some(i) => DeviceIoControl(h, code, i.as_ptr().cast(), 3, null_mut(), 0, &mut n, null_mut()),
            None => DeviceIoControl(h, code, null(), 0, out.as_mut_ptr().cast(), 3, &mut n, null_mut()),
        } != 0;
        CloseHandle(h);
        ok.then_some(out)
    }
}

fn read_brightness() {
    std::thread::spawn(|| {
        let ac = unsafe {
            let mut s: windows_sys::Win32::System::Power::SYSTEM_POWER_STATUS = zeroed();
            windows_sys::Win32::System::Power::GetSystemPowerStatus(&mut s) != 0 && s.ACLineStatus == 1
        };
        let v = lcd_io(0x23_0498, None).map(|b| if ac { b[1] } else { b[2] } as i32).filter(|v| *v <= 100).or_else(|| {
            // no answer from the driver: WMI (some panels only show up there)
            crate::wmi::int(r"root\WMI", "SELECT CurrentBrightness FROM WmiMonitorBrightness", "CurrentBrightness")
        });
        BRIGHT.store(v.unwrap_or(-1), Relaxed);
    });
}

fn set_brightness(v: i32) {
    std::thread::spawn(move || {
        let b = v.clamp(0, 100) as u8;
        if lcd_io(0x23_049C, Some([3, b, b])).is_none() {
            crate::wmi::set_brightness(b);
        }
    });
}

/// Runs `f` for every Wi-Fi adapter with one open WLAN handle.
unsafe fn for_each_wlan(mut f: impl FnMut(HANDLE, &windows_sys::core::GUID)) {
    let (mut h, mut ver) = (null_mut(), 0u32);
    if WlanOpenHandle(2, null(), &mut ver, &mut h) != 0 {
        return;
    }
    let mut list: *mut WLAN_INTERFACE_INFO_LIST = null_mut();
    if WlanEnumInterfaces(h, null(), &mut list) == 0 {
        let l = &*list;
        for i in 0..l.dwNumberOfItems as usize {
            f(h, &(*l.InterfaceInfo.as_ptr().add(i)).InterfaceGuid);
        }
        WlanFreeMemory(list as *const _);
    }
    WlanCloseHandle(h, null());
}

/// Runs `f` with an open WLAN handle for the adapter `g`.
unsafe fn with_iface<T>(g: &windows_sys::core::GUID, f: impl FnOnce(HANDLE, &windows_sys::core::GUID) -> T) -> Option<T> {
    let (mut h, mut ver) = (null_mut(), 0u32);
    if WlanOpenHandle(2, null(), &mut ver, &mut h) != 0 {
        return None;
    }
    let r = f(h, g);
    WlanCloseHandle(h, null());
    Some(r)
}

/// The visible networks and the current connection of one adapter.
/// Windows 11 24H2 hides the networks around while location access is off for desktop apps (#279).
static NO_ACCESS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

unsafe fn read_one(h: HANDLE, g: &windows_sys::core::GUID) -> (Vec<Net>, Option<Conn>) {
    {
        let mut out: Vec<Net> = Vec::new();
        let mut list: *mut WLAN_AVAILABLE_NETWORK_LIST = null_mut();
        let err = WlanGetAvailableNetworkList(h, g, 0, null(), &mut list);
        NO_ACCESS.store(err == ERROR_ACCESS_DENIED, Relaxed);
        if err == 0 {
            let l = &*list;
            for i in 0..l.dwNumberOfItems as usize {
                let n = &*l.Network.as_ptr().add(i);
                let ssid = String::from_utf8_lossy(&n.dot11Ssid.ucSSID[..n.dot11Ssid.uSSIDLength as usize]).to_string();
                if ssid.is_empty() {
                    continue;
                }
                let pn = String::from_utf16_lossy(&n.strProfileName[..n.strProfileName.iter().position(|&c| c == 0).unwrap_or(0)]);
                let net = Net { ssid, q: n.wlanSignalQuality as i32, secure: n.bSecurityEnabled != 0, profile: (n.dwFlags & 2 != 0 && !pn.is_empty()).then_some(pn), connected: n.dwFlags & 1 != 0, auth: n.dot11DefaultAuthAlgorithm as i32, g: *g };
                match out.iter_mut().find(|o| o.ssid == net.ssid) {
                    Some(o) if o.q < net.q => *o = net,
                    Some(_) => {}
                    None => out.push(net),
                }
            }
            WlanFreeMemory(list as *const _);
        }
        out.sort_by_key(|n| (!n.connected, -n.q));
        let (mut size, mut data) = (0u32, null_mut());
        let conn = (WlanQueryInterface(h, g, wlan_intf_opcode_current_connection, null(), &mut size, &mut data, null_mut()) == 0).then(|| {
            let at = &*(data as *const WLAN_CONNECTION_ATTRIBUTES);
            let a = &at.wlanAssociationAttributes;
            let ssid = String::from_utf8_lossy(&a.dot11Ssid.ucSSID[..a.dot11Ssid.uSSIDLength as usize]).to_string();
            let c = Conn { ssid, auth: at.wlanSecurityAttributes.dot11AuthAlgorithm as i32, q: a.wlanSignalQuality as i32, rx: a.ulRxRate / 1000, tx: a.ulTxRate / 1000, phy: phy_name(a.dot11PhyType as i32) };
            WlanFreeMemory(data);
            c
        });
        // the network we are on can be missing from the scan list (hidden / not rescanned yet): show it anyway
        if let Some(c) = &conn {
            match out.iter().position(|n| n.ssid == c.ssid) {
                Some(i) => {
                    out[i].connected = true;
                    out.swap(0, i);
                }
                None => out.insert(0, Net { ssid: c.ssid.clone(), q: c.q, secure: c.auth != 1, profile: Some(c.ssid.clone()), connected: true, auth: c.auth, g: *g }),
            }
        }
        (out, conn)
    }
}

unsafe fn read_nets() {
    let mut nets: Vec<Net> = vec![];
    let mut conn: Option<Conn> = None;
    for_each_wlan(|h, g| {
        let (o, c) = read_one(h, g);
        for n in o {
            // one entry per network: the adapter that is connected to it, else the one with the better signal
            match nets.iter_mut().find(|x| x.ssid == n.ssid) {
                Some(x) if (n.connected && !x.connected) || (!x.connected && x.q < n.q) => *x = n,
                Some(_) => {}
                None => nets.push(n),
            }
        }
        if conn.is_none() {
            conn = c;
        }
    });
    nets.sort_by_key(|n| (!n.connected, -n.q));
    nets.truncate(7);
    NETS.set(nets);
    CONN.set(conn);
    // the joining animation ends when the network shows up as connected, or gives up after 25 s
    let on = NETS.with_borrow(|n| n.iter().find(|n| n.connected).map(|n| n.ssid.clone()));
    if let Some((ssid, t0)) = CONNECTING.with_borrow(|c| c.clone()) {
        if on.as_deref() == Some(ssid.as_str()) {
            CONNECTING.set(None);
            NOTE.set(String::new());
        } else if now_ms().saturating_sub(t0) > 25_000 {
            CONNECTING.set(None);
            NOTE.set(tf!("Не удалось подключиться к «{ssid}»", "Could not connect to “{ssid}”", ja: "「{ssid}」に接続できませんでした", pt: "Não foi possível conectar a “{ssid}”", zh: "无法连接到“{ssid}”"));
        }
    }
}

unsafe fn start_connecting(ssid: &str) {
    CONNECTING.set(Some((ssid.to_string(), now_ms())));
    NOTE.set(String::new());
}

/// Deletes the saved profile of `ssid` (Windows drops the connection if it is the current one).
unsafe fn forget(ssid: &str) {
    let Some(p) = NETS.with_borrow(|n| n.iter().find(|n| n.ssid == ssid).and_then(|n| n.profile.clone())) else { return };
    let w = wide(&p);
    let mut ok = false;
    for_each_wlan(|h, g| ok |= WlanDeleteProfile(h, g, w.as_ptr(), null()) == 0);
    NOTE.set(if ok { tf!("Сеть «{ssid}» забыта", "Forgot “{ssid}”", ja: "「{ssid}」を削除しました", pt: "“{ssid}” esquecida", zh: "已忘记“{ssid}”") } else { tf!("Не удалось забыть «{ssid}»", "Could not forget “{ssid}”", ja: "「{ssid}」を削除できませんでした", pt: "Não foi possível esquecer “{ssid}”", zh: "无法忘记“{ssid}”") });
    read_nets();
}

unsafe fn wifi_connect(profile: &str, g: &windows_sys::core::GUID) {
    let p = wide(profile);
    with_iface(g, |h, g| {
        let params = WLAN_CONNECTION_PARAMETERS { wlanConnectionMode: wlan_connection_mode_profile, strProfile: p.as_ptr(), pDot11Ssid: null_mut(), pDesiredBssidList: null_mut(), dot11BssType: dot11_BSS_type_any, dwFlags: 0 };
        WlanConnect(h, g, &params, null());
    });
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// Saves a profile for a new network and connects. shortcut: only open and WPA/WPA2/WPA3 personal (password) networks; enterprise ones go to Windows settings.
unsafe fn wifi_join(n: &Net, pass: &str) {
    let (auth, key) = match n.auth {
        1 => ("open", String::new()),
        4 => ("WPAPSK", pass.into()),
        7 => ("WPA2PSK", pass.into()),
        _ => ("WPA3SAE", pass.into()),
    };
    let sec = if auth == "open" {
        "<authEncryption><authentication>open</authentication><encryption>none</encryption><useOneX>false</useOneX></authEncryption>".to_string()
    } else {
        format!("<authEncryption><authentication>{auth}</authentication><encryption>AES</encryption><useOneX>false</useOneX></authEncryption><sharedKey><keyType>passPhrase</keyType><protected>false</protected><keyMaterial>{}</keyMaterial></sharedKey>", esc(&key))
    };
    let name = esc(&n.ssid);
    let xml = format!("<?xml version=\"1.0\"?><WLANProfile xmlns=\"http://www.microsoft.com/networking/WLAN/profile/v1\"><name>{name}</name><SSIDConfig><SSID><name>{name}</name></SSID></SSIDConfig><connectionType>ESS</connectionType><connectionMode>auto</connectionMode><MSM><security>{sec}</security></MSM></WLANProfile>");
    let x = wide(&xml);
    let mut reason = 0u32;
    let ok = with_iface(&n.g, |h, g| WlanSetProfile(h, g, 0, x.as_ptr(), null(), 1, null_mut(), &mut reason) == 0).unwrap_or(false);
    if ok {
        wifi_connect(&n.ssid, &n.g);
        start_connecting(&n.ssid);
    } else {
        NOTE.set(t!("Не удалось сохранить сеть (неверный формат пароля?)", "Could not save the network (wrong password format?)", ja: "ネットワークを保存できませんでした (パスワードの形式が違いませんか?)", pt: "Não foi possível salvar a rede (formato de senha errado?)", zh: "无法保存网络（密码格式有误？）").into());
    }
}

// ---------- geometry ----------

const CAL_W: i32 = 340; // the notification centre: a little wider than a settings panel, like the mac's
const CAL_TOP: i32 = 70; // the big date above the calendar card
const CAL_H: i32 = CAL_TOP + 252; // the calendar card and the gap under it
const NOTE_H: i32 = 64; // one notification card and its gap
const NOTES_H: i32 = 32 + NOTE_H * crate::notif::ROWS as i32 + 8; // the notifications below it (#126)
/// What the notification part needs now: the cards, or just the hint when there is nothing to show (Windows 7 has no
/// notification store at all, so the section collapses instead of leaving a tall empty half).
fn notes_h() -> i32 {
    match crate::notif::LIST.lock().unwrap().as_deref() {
        Some([_, ..]) => NOTES_H,
        _ => 40,
    }
}

/// The calendar card: a raised surface, the month inside it.
fn cal_card(w: i32) -> RECT {
    r(10, CAL_TOP, w - 10, CAL_TOP + 244)
}
/// The month's ‹ and › buttons, inside the top right of the card.
fn cal_prev(w: i32) -> RECT {
    r(w - 82, CAL_TOP + 10, w - 54, CAL_TOP + 38)
}
fn cal_next(w: i32) -> RECT {
    r(w - 52, CAL_TOP + 10, w - 24, CAL_TOP + 38)
}
/// The day grid inside the card: 7 columns of 40, 6 rows of 30, Monday first.
fn cal_grid(w: i32) -> (i32, i32) {
    (10 + (w - 20 - 7 * 40) / 2, CAL_TOP + 56)
}
/// The dismiss button of notification card `i` (it only shows while the card is under the pointer).
fn note_x(w: i32, i: i32) -> RECT {
    let top = CAL_H + 32 + NOTE_H * i;
    r(w - 40, top + 8, w - 14, top + 34)
}

// ---------- the launchpad (what the Start button opens) ----------

const LP_COLS: i32 = 7;
const LP_ROWS: i32 = 5;
const LP_ICON: i32 = 64;

/// A screen pixel count in the bar's logical px (the panel is laid out in logical px and scaled when it is created).
fn lp_logical(px: i32) -> i32 {
    (px as f32 / SCALE.get().max(0.5)).round() as i32
}

/// One item's cell on a page of the launchpad grid. `n` is how many items the page holds: a short row (a search with
/// two hits) sits in the middle of the grid instead of hugging the left edge.
fn lp_cell(w: i32, slot: i32, n: i32) -> RECT {
    let cw = (w - sc(80)).min(sc(132) * LP_COLS) / LP_COLS;
    let ch = sc(118);
    let (col, row) = (slot % LP_COLS, slot / LP_COLS);
    let count = (n - row * LP_COLS).clamp(0, LP_COLS);
    let left = w / 2 - cw * LP_COLS / 2 + (LP_COLS - count) * cw / 2 + col * cw;
    let top = sc(150) + row * ch;
    r(left, top, left + cw, top + ch)
}

/// The search field at the top of the launchpad.
fn lp_search(w: i32) -> RECT {
    let sw = sc(420).min(w - sc(80));
    r(w / 2 - sw / 2, sc(64), w / 2 + sw / 2, sc(64) + sc(36))
}

fn lp_per_page() -> usize {
    (LP_COLS * LP_ROWS) as usize
}
fn lp_pages(n: usize) -> usize {
    n.div_ceil(lp_per_page())
}

fn size(k: Kind) -> (i32, i32) {
    match k {
        Kind::Quick => (360, 252 + 84 + MEDIA_H + 44 * sliders()),
        Kind::Vol => (264, 96), // small on purpose: clicking the speaker should not unfold a control centre
        Kind::Cal => (CAL_W, CAL_H + notes_h()),
        Kind::Wifi => (360, wifi_rows().2),
        // the launchpad covers the screen, like the mac's
        Kind::Start => unsafe { (lp_logical(GetSystemMetrics(SM_CXSCREEN)), lp_logical(GetSystemMetrics(SM_CYSCREEN))) },
        Kind::Menu => (MW, menu_rows().1),
    }
}

/// Wi-Fi panel rows in logical px: (top, bottom) per network (the connected one is a taller card),
/// y of the "Other networks" label, and the panel height.
fn wifi_rows() -> (Vec<(i32, i32)>, Option<i32>, i32) {
    NETS.with_borrow(|n| {
        let (mut y, mut rows, mut label) = (64, vec![], None);
        for net in n.iter() {
            if net.connected {
                rows.push((y, y + 60));
                y += 74;
            } else {
                if label.is_none() {
                    label = Some(y);
                    y += 26;
                }
                rows.push((y, y + 46));
                y += 46;
            }
        }
        (rows, label, y + if n.is_empty() { 70 } else { 10 } + 44)
    })
}

/// Quick settings: how many slider rows (volume, plus brightness on a laptop).
const TILES: u8 = 9; // a 3x3 grid

// the tiles can be dragged into another order (#166)
thread_local! {
    static ORDER: Cell<Option<[u8; TILES as usize]>> = const { Cell::new(None) }; // tile ids by place, read on first use
    // the tile the button went down on, where it went down and where the pointer is now (client px)
    static TILE_GRAB: Cell<Option<(u8, (i32, i32), (i32, i32))>> = const { Cell::new(None) };
    static TILE_POS: Cell<[(f32, f32); TILES as usize]> = const { Cell::new([(0.0, 0.0); TILES as usize]) }; // where each is drawn, unscaled
    static TILE_T: Cell<u64> = const { Cell::new(0) }; // when they were last drawn
}

fn order_file() -> std::path::PathBuf {
    std::path::PathBuf::from(std::env::var_os("APPDATA").unwrap_or_default()).join(r"WinRust\tiles.txt")
}

/// The saved order; unknown and repeated ids are skipped and tiles it does not name follow in their usual order.
fn parse_order(s: &str) -> [u8; TILES as usize] {
    let mut v: Vec<u8> = vec![];
    for id in s.split_whitespace().filter_map(|w| w.parse().ok()).chain(0..TILES) {
        if id < TILES && !v.contains(&id) {
            v.push(id);
        }
    }
    std::array::from_fn(|i| v[i])
}

/// The dragged tile takes the target's place; the ones in between move up.
fn moved(mut o: [u8; TILES as usize], tile: u8, onto: u8) -> [u8; TILES as usize] {
    let at = |id: u8| o.iter().position(|&x| x == id);
    if let (Some(a), Some(b)) = (at(tile), at(onto)) {
        if a < b { o[a..=b].rotate_left(1) } else { o[b..=a].rotate_right(1) }
    }
    o
}

fn order() -> [u8; TILES as usize] {
    ORDER.get().unwrap_or_else(|| {
        let o = parse_order(&std::fs::read_to_string(order_file()).unwrap_or_default());
        ORDER.set(Some(o));
        o
    })
}

fn set_order(o: [u8; TILES as usize]) {
    ORDER.set(Some(o));
    let f = order_file();
    let _ = f.parent().map(std::fs::create_dir_all);
    let _ = std::fs::write(f, o.map(|i| i.to_string()).join(" "));
}

/// Top left of grid place `p`, in unscaled pixels.
fn slot(p: usize) -> (i32, i32) {
    (16 + 112 * (p % 3) as i32, 16 + 84 * (p / 3) as i32)
}

/// Top left of a tile, in unscaled pixels.
fn tile_at(id: u8) -> (i32, i32) {
    slot(order().iter().position(|&x| x == id).unwrap_or(0))
}

/// The tile whose place is under client point `x, y`.
fn tile_under(x: i32, y: i32) -> Option<u8> {
    (0..TILES).find(|&i| {
        let (l, t) = tile_at(i);
        let rc = r(l, t, l + 104, t + 76);
        x >= rc.left && x < rc.right && y >= rc.top && y < rc.bottom
    })
}

/// The pointer went far enough from where the button went down for a drag, not a click.
fn dragging(g: (u8, (i32, i32), (i32, i32))) -> bool {
    let (_, (dx, dy), (x, y)) = g;
    (x - dx).abs().max((y - dy).abs()) > sc(4)
}

/// One step of a glide toward `to`: frame-rate independent, about 90% of the way in 160 ms.
fn glide(from: f32, to: f32, dt: f32) -> f32 {
    if dt > 100.0 { to } else { to + (from - to) * (-dt / 70.0).exp() }
}

/// Where each tile is drawn this frame, unscaled: the dragged one under the pointer, the others gliding to the places
/// they would take if it were dropped now; after the drop it glides into its new place.
unsafe fn tiles_drawn() -> [(i32, i32); TILES as usize] {
    let now = now_ms();
    let dt = now.saturating_sub(TILE_T.replace(now)) as f32; // a long gap (the panel just opened) snaps them in place
    let grab = TILE_GRAB.get().filter(|&g| dragging(g));
    let o = match grab {
        Some((t, _, (x, y))) => tile_under(x, y).map_or(order(), |u| moved(order(), t, u)),
        None => order(),
    };
    let mut pos = TILE_POS.get();
    for (id, p) in pos.iter_mut().enumerate() {
        let to = match grab {
            Some((t, (dx, dy), (x, y))) if t as usize == id => {
                let (l, tp) = tile_at(t);
                let s = sc(100) as f32 / 100.0;
                (l as f32 + (x - dx) as f32 / s, tp as f32 + (y - dy) as f32 / s)
            }
            _ => {
                let (l, tp) = slot(o.iter().position(|&x| x as usize == id).unwrap_or(0));
                (l as f32, tp as f32)
            }
        };
        if grab.is_some_and(|g| g.0 as usize == id) {
            *p = to;
        } else {
            *p = (glide(p.0, to.0, dt), glide(p.1, to.1, dt));
            if (p.0 - to.0).abs() > 0.3 || (p.1 - to.1).abs() > 0.3 {
                BUSY.set(true);
            } else {
                *p = to;
            }
        }
    }
    TILE_POS.set(pos);
    pos.map(|(x, y)| (x.round() as i32, y.round() as i32))
}
const SL_TOP: i32 = 16 + 84 * 3 + 4; // the sliders' first row, under the tiles
const MEDIA_H: i32 = 68; // the player card (and its gap) under the sliders

/// The player card: under the sliders, above the footer.
fn media_card(w: i32) -> RECT {
    let t = SL_TOP + 44 * sliders() + 12;
    r(16, t, w - 16, t + MEDIA_H - 8)
}

fn sliders() -> i32 {
    if BRIGHT.load(Relaxed) >= 0 { 2 } else { 1 }
}

const CTX_W: i32 = 196; // right-click menu width, logical px
const CTX_ROW: i32 = 34;

/// The right-click menu's items for a network: (label, what it does: 0 connect, 1 disconnect, 2 forget, 3 known networks).
fn ctx_items(ssid: &str) -> Vec<(&'static str, u8)> {
    NETS.with_borrow(|n| {
        let Some(n) = n.iter().find(|n| n.ssid == ssid) else { return vec![] };
        let mut v = vec![if n.connected { (t!("Отключиться", "Disconnect", ja: "切断", pt: "Desconectar", zh: "断开连接"), 1) } else { (t!("Подключиться", "Connect", ja: "接続", pt: "Conectar", zh: "连接"), 0) }];
        if n.profile.is_some() {
            v.push((t!("Забыть сеть", "Forget network", ja: "ネットワークを削除", pt: "Esquecer rede", zh: "忘记网络"), 2));
        }
        v.push((t!("Известные сети…", "Known networks…", ja: "既知のネットワーク…", pt: "Redes conhecidas…", zh: "已知网络…"), 3));
        v
    })
}

fn ctx_rects() -> Vec<(RECT, Act)> {
    CTX.with_borrow(|c| match c {
        Some((ssid, x, y, _)) => (0..ctx_items(ssid).len() as i32).map(|j| (RECT { left: x + sc(6), top: y + sc(6 + CTX_ROW * j), right: x + sc(CTX_W - 6), bottom: y + sc(6 + CTX_ROW * (j + 1)) }, Act::Ctx(j as u8))).collect(),
        None => vec![],
    })
}

fn r(l: i32, t: i32, rr: i32, b: i32) -> RECT {
    RECT { left: sc(l), top: sc(t), right: sc(rr), bottom: sc(b) }
}

/// The tile's corner button: Wi-Fi's network list, the settings pages of Bluetooth and the hotspot.
fn more(tile: u8) -> Option<Act> {
    match tile {
        0 => Some(Act::WifiMore),
        1 => Some(Act::Settings("ms-settings:bluetooth")),
        6 => Some(Act::Settings("ms-settings:network-mobilehotspot")),
        _ => None,
    }
}

fn rects(k: Kind) -> Vec<(RECT, Act)> {
    let (w, h) = size(k);
    match k {
        Kind::Quick => {
            // a 3x3 grid of tiles; Wi-Fi, Bluetooth and the hotspot have a round "more" button in the corner (found first: act_at searches backwards)
            let mut v = vec![];
            for i in 0..TILES {
                let (tl, tt) = tile_at(i);
                v.push((r(tl, tt, tl + 104, tt + 76), Act::Tile(i)));
                if let Some(a) = more(i) {
                    v.push((r(tl + 66, tt + 8, tl + 96, tt + 38), a));
                }
            }
            let mc = media_card(w);
            for j in 0..3u8 {
                let x = mc.right - sc(16 + 40 * (3 - j as i32));
                v.push((RECT { left: x, top: mc.top + sc(10), right: x + sc(36), bottom: mc.bottom - sc(10) }, Act::Media(j)));
            }
            let mut y = SL_TOP;
            if BRIGHT.load(Relaxed) >= 0 {
                v.push((r(64, y, w - 24, y + 40), Act::BrightSlide));
                y += 44;
            }
            v.push((r(24, y, 60, y + 40), Act::Mute));
            v.push((r(64, y, w - 24, y + 40), Act::VolSlide));
            v.push((r(w - 54, h - 50, w - 14, h - 10), Act::Settings("ms-settings:")));
            v
        }
        Kind::Vol => vec![(r(12, 12, 48, 48), Act::Mute), (r(20, 48, w - 20, 84), Act::VolSlide)],
        Kind::Cal => {
            let mut v = vec![(cal_prev(w), Act::CalPrev), (cal_next(w), Act::CalNext), (r(18, 10, w - 18, 64), Act::CalToday)];
            if let Some(list) = crate::notif::LIST.lock().unwrap().as_ref().filter(|l| !l.is_empty()) {
                v.push((r(w - 116, CAL_H + 2, w - 14, CAL_H + 30), Act::NoteClear));
                v.extend(list.iter().take(crate::notif::ROWS).enumerate().flat_map(|(i, n)| {
                    let top = CAL_H + 32 + NOTE_H * i as i32;
                    [(r(12, top, w - 12, top + 58), Act::NoteOpen(n.id)), (note_x(w, i as i32), Act::Note(n.id))]
                }));
            }
            v
        }
        Kind::Wifi => {
            let rows = wifi_rows().0;
            let mut v: Vec<_> = rows.iter().enumerate().map(|(i, &(t, b))| (r(12, t, w - 12, b), Act::Net(i))).collect();
            if let Some(i) = NETS.with_borrow(|n| n.iter().position(|n| n.connected)) {
                let (t, b) = rows[i];
                v.push((r(w - 12 - 108, t + 14, w - 24, b - 14), Act::NetOff));
            }
            v.push((r(w - 58, 18, w - 16, 42), Act::WifiSwitch));
            v.push((r(12, h - 44, w - 84, h - 8), Act::Settings("ms-settings:network-wifi")));
            v.push((r(w - 80, h - 44, w - 12, h - 8), Act::Settings("ms-settings:network-vpn"))); // #340
            v.extend(ctx_rects()); // last: on top of the rows
            v
        }
        Kind::Menu => {
            menu_rows().0.into_iter().enumerate().map(|(i, (t, b))| (r(6, t, w - 6, b), Act::Menu(i as u8))).collect()
        }
        Kind::Start => {
            // one page of the grid: the items from SCROLL on, `lp_per_page` at a time
            let f = filtered();
            let start = SCROLL.get();
            let n = f.len().saturating_sub(start).min(lp_per_page());
            let mut v: Vec<(RECT, Act)> = (0..n).map(|j| (lp_cell(w, j as i32, n as i32), Act::App(start + j))).collect();
            v.push((lp_search(w), Act::Search)); // clicking the field must not count as clicking the canvas
            v
        }
    }
}

fn act_at(k: Kind, x: i32, y: i32) -> Option<(RECT, Act)> {
    rects(k).into_iter().rev().find(|(r, _)| x >= r.left && x < r.right && y >= r.top && y < r.bottom)
}

// ---------- open / close ----------

pub fn init(hi: HINSTANCE) {
    pinned_load();
    unsafe {
        let class = wide("topbar_fly");
        let wc = WNDCLASSW { lpfnWndProc: Some(proc), hInstance: hi, hCursor: LoadCursorW(null_mut(), IDC_ARROW), lpszClassName: class.as_ptr(), ..zeroed() };
        RegisterClassW(&wc);
    }
}

/// One row of a menu flyout: a label (with a window's icon when it stands for a window), a dim keyboard hint on the right,
/// a dot when it is the current choice, red when it destroys something, a separator line above it when `sep`.
pub struct MItem {
    pub icon: HICON,
    pub label: String,
    pub hint: std::borrow::Cow<'static, str>,
    pub on: bool,
    pub danger: bool,
    pub sep: bool,
}

impl MItem {
    pub fn new(label: impl Into<String>) -> Self {
        MItem { icon: null_mut(), label: label.into(), hint: "".into(), on: false, danger: false, sep: false }
    }
    pub fn hint(mut self, h: impl Into<std::borrow::Cow<'static, str>>) -> Self {
        self.hint = h.into();
        self
    }
    pub fn on(mut self, on: bool) -> Self {
        self.on = on;
        self
    }
    pub fn danger(mut self) -> Self {
        self.danger = true;
        self
    }
    pub fn sep(mut self) -> Self {
        self.sep = true;
        self
    }
}

type Pick = Box<dyn FnOnce(usize)>;
thread_local! {
    static MITEMS: RefCell<Vec<MItem>> = const { RefCell::new(Vec::new()) };
    static MHEAD: RefCell<Option<(HICON, &'static str, String, String)>> = const { RefCell::new(None) }; // icon (or a glyph when null), title, subtitle
    static MPICK: RefCell<Option<Pick>> = const { RefCell::new(None) };
    static MKEYS: RefCell<(String, &'static [&'static str])> = const { RefCell::new((String::new(), &[])) };
}
const MW: i32 = 272; // menu width
const MROW: i32 = 38;
const MHEAD_H: i32 = 58;

/// Menu flyout above the bar, centered on screen x `cx`. `pick` gets the index of the chosen item (not called on cancel).
/// A right click while a menu is open replaces it.
pub fn menu(cx: i32, head: Option<(HICON, &'static str, String, String)>, items: Vec<MItem>, pick: impl FnOnce(usize) + 'static) {
    if is_open(Kind::Menu) {
        close_now();
    }
    MITEMS.set(items);
    MHEAD.set(head);
    MPICK.set(Some(Box::new(pick)));
    MKEYS.set((String::new(), &[]));
    MENU_X.set(if vert() { cx } else { cx - sc(MW) / 2 }); // along a side bar it holds the anchor y
    toggle(Kind::Menu);
}

/// Letters that pick an item of the menu just opened, by its index ("" = none, two letters = typed one after the other).
pub fn menu_keys(keys: &'static [&'static str]) {
    // shown after the name: the letters were there but nothing told which (#321)
    MITEMS.with_borrow_mut(|items| {
        for (it, k) in items.iter_mut().zip(keys).filter(|(_, k)| !k.is_empty()) {
            it.label += &format!(" ({})", k.to_uppercase());
        }
    });
    MKEYS.set((String::new(), keys));
}

/// (top, bottom) of each menu item in logical px, and the panel height.
fn menu_rows() -> (Vec<(i32, i32)>, i32) {
    let mut y = if MHEAD.with_borrow(|h| h.is_some()) { MHEAD_H + 9 } else { 6 };
    // a long menu on a small or scaled screen gets lower rows instead of running off it
    let row = MITEMS.with_borrow(|m| {
        let seps = m.iter().filter(|i| i.sep).count() as i32;
        let room = (unsafe { GetSystemMetrics(SM_CYSCREEN) } - bar_h() - sc(24)) * 100 / sc(100).max(1);
        ((room - y - 6 - 9 * seps) / (m.len() as i32).max(1)).clamp(22, MROW)
    });
    let rows = MITEMS.with_borrow(|m| {
        m.iter()
            .map(|it| {
                if it.sep {
                    y += 9;
                }
                y += row;
                (y - row, y)
            })
            .collect()
    });
    (rows, y + 6)
}

/// Right-click menu of an empty spot of the bar.
pub fn context_menu(x: i32) {
    let pu = crate::purge_installed();
    let mut items = vec![
        MItem::new(t!("Параметры Windows", "Windows Settings", ja: "Windows の設定", pt: "Configurações do Windows", zh: "Windows 设置")).hint("Win+I"),
        MItem::new(t!("Персонализация", "Personalization", ja: "個人用設定", pt: "Personalização", zh: "个性化")),
        MItem::new(t!("Диспетчер задач", "Task Manager", ja: "タスク マネージャー", pt: "Gerenciador de Tarefas", zh: "任务管理器")).hint("Ctrl+Shift+Esc").sep(),
        MItem::new(t!("Чистильщик диска", "Disk Cleaner", ja: "ディスク クリーナー", pt: "Limpador de Disco", zh: "磁盘清理")),
        MItem::new(t!("Безопасное извлечение устройств", "Safely remove hardware", ja: "ハードウェアの安全な取り外し", pt: "Remover hardware com segurança", zh: "安全删除硬件")),
        MItem::new(t!("Настройки панели", "Bar settings", ja: "バーの設定", pt: "Configurações da barra", zh: "任务栏设置")),
        MItem::new(t!("Закрыть панель", "Close the bar", ja: "バーを閉じる", pt: "Fechar a barra", zh: "关闭任务栏")).danger().sep(),
    ];
    if pu {
        items.insert(6, MItem::new(t!("Удалить мусор Windows (необратимо)", "Remove Windows junk (irreversible)", ja: "Windows の不要なものを削除 (元に戻せません)", pt: "Remover lixo do Windows (irreversível)", zh: "删除 Windows 垃圾文件（不可恢复）")).danger());
    }
    menu(x, None, items, move |i| unsafe {
        let i = if pu && i == 6 { 99 } else { i };
        match i {
            0 => open(&wide("ms-settings:")),
            1 => open(&wide("ms-settings:personalization")),
            // with rtaskmgr-win32 installed this is our task manager; a full path because explorer.exe does not search PATH
            2 => open(&wide(&format!(r"{}\System32\taskmgr.exe", std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into())))),
            3 => open_cleaner(),
            99 => crate::open_purge(),
            // Explorer's tray icon is gone with its taskbar; this is the dialog behind it (#303)
            4 => _ = Command::new("rundll32.exe").args(["shell32.dll,Control_RunDLL", "hotplug.dll"]).spawn(),
            5 => crate::bar_settings(),
            _ => crate::close_bar(), // quits the bar, brings the Windows taskbar back
        }
    });
}

/// Starts the fade-out of the open flyout (it stays as a ghost window until the fade ends).
pub fn close() {
    let h = FH.replace(null_mut());
    FLY.set(None);
    if h.is_null() {
        return;
    }
    unsafe {
        repaint_bar(); // the search pill drops the typed text
        kill_ghost();
        GHOST.set((h, now_ms(), FIN.get()));
        KillTimer(h, 1);
        KillTimer(h, 2);
        SetTimer(h, 3, 15, None);
    }
}

/// Closes without the fade (another flyout replaces it, or a fullscreen app needs the screen).
pub fn close_now() {
    close();
    unsafe { kill_ghost() };
}

unsafe fn kill_ghost() {
    let (g, _, _) = GHOST.replace((null_mut(), 0, (0, 0)));
    if !g.is_null() {
        DestroyWindow(g);
    }
}

/// One frame of a flyout fade: opening rises up from the bar while fading in, closing fades out while sinking back down.
unsafe fn anim_step(hw: HWND) {
    let now = now_ms();
    let (g, gt0, gpos) = GHOST.get();
    if hw == g {
        let t = (now.saturating_sub(gt0) as f32 / 150.0).min(1.0);
        let q = t * t;
        SetLayeredWindowAttributes(hw, 0, ((1.0 - q) * 255.0) as u8, LWA_ALPHA);
        SetWindowPos(hw, null_mut(), gpos.0, gpos.1 + (q * sc(10) as f32) as i32, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
        if t >= 1.0 {
            kill_ghost();
        }
    } else if hw == FH.get() {
        let t = (now.saturating_sub(T0.get()) as f32 / 220.0).min(1.0);
        let p = 1.0 - (1.0 - t).powi(3);
        SetLayeredWindowAttributes(hw, 0, (p * 255.0) as u8, LWA_ALPHA);
        let (x, y) = FIN.get();
        let slide = if FLY.get() == Some(Kind::Start) { 0 } else { ((1.0 - p) * sc(14) as f32) as i32 };
        SetWindowPos(hw, null_mut(), x, y + slide, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
        if t >= 1.0 {
            KillTimer(hw, 3);
        }
    } else {
        KillTimer(hw, 3);
    }
}

/// toggle() for a click on the panel's own bar button. The click can deactivate the panel first (closing it), and a
/// plain toggle then opened it again with its animation (#140): a panel of this kind closed that way just now stays closed.
pub fn toggle_click(k: Kind) {
    let (dk, t) = DEACT.replace((None, 0));
    if dk == Some(k) && unsafe { now_ms() }.saturating_sub(t) < 400 {
        return;
    }
    toggle(k);
}

unsafe fn repaint_bar() {
    InvalidateRect(crate::BAR.load(Relaxed) as HWND, null(), 0);
}

/// Moves the just opened panel next to another monitor's bar (`bar`, screen coordinates).
pub(crate) fn move_to_bar(k: Kind, bar: RECT, top: bool) {
    if !is_open(k) {
        return;
    }
    let (w, h) = (sc(size(k).0), sc(size(k).1));
    let x = if k == Kind::Start { (bar.left + bar.right - w) / 2 } else { bar.right - w - sc(8) };
    let y = if top { bar.bottom + sc(8) } else { bar.top - sc(8) - h };
    FIN.set((x, y));
    unsafe { SetWindowPos(FH.get(), null_mut(), x, y + sc(14), 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE) };
}

pub fn toggle(k: Kind) {
    // The panel counts as open only while its window is alive: Alt+F4 (or anything else destroying the window behind our
    // back) leaves the state saying "open", and then every Win press would only "close" a dead window and never open a new
    // one — the button looks dead until the bar restarts.
    if FLY.get() == Some(k) && unsafe { IsWindow(FH.get()) } != 0 {
        return close();
    }
    // No debounce here: a Win press right after the panel closed (or while it is still fading out) must open it. The bar is
    // WS_EX_NOACTIVATE, so the click that closes the panel never comes back as a second toggle of its own.
    close();
    unsafe {
        HV.with_borrow_mut(|m| m.retain(|k, _| *k < 1_000_000)); // flyout keys are >= 1_000_000: no stale glow from the last panel
        CTX.set(None);
        QUERY.set(String::new());
        SELALL.set(false);
        SCROLL.set(0);
        SEL.set(0);
        PASS.set(None);
        NOTE.set(String::new());
        CONFIRM.set(-1);
        OVER.set(None);
        let mut t: SYSTEMTIME = zeroed();
        GetLocalTime(&mut t);
        CAL.set((t.wYear as i32, t.wMonth as i32));
        match k {
            Kind::Wifi => {
                for_each_wlan(|h, g| _ = WlanScan(h, g, null(), null(), null()));
                read_nets();
            }
            Kind::Quick => {
                read_brightness();
                read_nets();
                crate::quick::refresh();
            }
            Kind::Cal => crate::notif::refresh(),
            Kind::Start => {
                pinned_load(); // the search card (rs-launcher) can add to this list from another process
                std::thread::spawn(load_apps); // apps installed since the last open show up (the panel repaints every second)
            }
            _ => {}
        }
        let (w, h) = (sc(size(k).0), sc(size(k).1));
        let sw = GetSystemMetrics(SM_CXSCREEN);
        let x = if k == Kind::Start { 0 } else if vert() { side_x(w) } else { match k {
            Kind::Start => if i18n::style::start_left() || i18n::style::align_left() { sc(8) } else { (sw - w) / 2 },
            Kind::Menu => MENU_X.get().min(sw - w - sc(8)).max(sc(8)),
            _ => sw - w - sc(8),
        } };
        let class = wide("topbar_fly");
        // min/max, not clamp: a page taller than the screen (the bar page at 150 %) made clamp panic and the menu never
        // showed on a side bar (#271)
        let fy = if k == Kind::Start { 0 } else if vert() && k == Kind::Menu { (MENU_X.get() - h / 2).min(GetSystemMetrics(SM_CYSCREEN) - h - sc(8)).max(sc(8)) } else { pop_y(h) }; // above the bar (below it at the top of the screen)
        let hw = CreateWindowExW(WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_LAYERED, class.as_ptr(), null(), WS_POPUP, x, fy + sc(14), w, h, null_mut(), null_mut(), GetModuleHandleW(null()), null());
        SetLayeredWindowAttributes(hw, 0, 0, LWA_ALPHA); // starts invisible, anim_step fades it in
        if k == Kind::Start {
            // accept file drops (an app dragged onto the panel is added to Start); the bar may be elevated, so lift UIPI for them
            DragAcceptFiles(hw, 1);
            for m in [WM_DROPFILES, 0x49 /* WM_COPYGLOBALDATA */, WM_COPYDATA] {
                ChangeWindowMessageFilterEx(hw, m, MSGFLT_ALLOW, null_mut());
            }
        }
        FIN.set((x, fy));
        T0.set(now_ms());
        if k != Kind::Start {
            SetWindowRgn(hw, CreateRoundRectRgn(0, 0, w + 1, h + 1, rr(16), rr(16)), 1); // the launchpad covers the screen: square corners
        }
        FH.set(hw);
        FLY.set(Some(k));
        ShowWindow(hw, SW_SHOW);
        force_fg(hw);
        SetTimer(hw, 1, 1000, None);
        SetTimer(hw, 3, 15, None);
    }
}

// ---------- actions ----------

unsafe fn slide(a: Act, x: i32, rect: RECT) {
    let f = ((x - rect.left - sc(8)) as f32 / (rect.right - rect.left - sc(16)) as f32).clamp(0.0, 1.0);
    if a == Act::VolSlide {
        set_volume((f * 100.0).round() as i32);
    } else {
        BRIGHT.store(((f * 100.0) as i32).max(1), Relaxed);
    }
}

/// Wi-Fi radio on/off (the Wi-Fi tile), software radio of every adapter (first PHY of each).
unsafe fn wifi_radio(on: bool) {
    crate::quick::set_wifi(on, move || unsafe { wifi_radio_wlan(on) });
}

/// The adapter's own software radio switch (the fallback): it cannot undo what Windows' radio manager switched off.
unsafe fn wifi_radio_wlan(on: bool) {
    for_each_wlan(|h, g| {
        let s = WLAN_PHY_RADIO_STATE { dwPhyIndex: 0, dot11SoftwareRadioState: if on { dot11_radio_state_on } else { dot11_radio_state_off }, dot11HardwareRadioState: dot11_radio_state_on };
        WlanSetInterface(h, g, wlan_intf_opcode_radio_state, size_of::<WLAN_PHY_RADIO_STATE>() as u32, &s as *const _ as *const _, null());
    });
}

/// Starts the i-th app of the filtered Start list and counts the launch (search ranks by it). false = no such row.
unsafe fn launch(i: usize) -> bool {
    let Some(app) = filtered().get(i).and_then(|&ai| APPS.lock().unwrap().get(ai).cloned()) else { return false };
    if let Some(g) = wstr(&app.1).strip_prefix(GROUP) {
        let mut open = OPEN_GROUP.lock().unwrap();
        *open = if *open == g { String::new() } else { g.to_string() };
        InvalidateRect(FH.get(), null(), 0);
        return false; // the panel stays
    }
    if wstr(&app.1).starts_with("shell:") {
        bump_name(&app.0); // open() counts only .lnk files
    }
    open(&app.1);
    true
}

/// Right-click menu of a Start app: open, open as administrator, show the shortcut's folder.
unsafe fn app_menu(hw: HWND, i: usize, x: i32, y: i32) {
    let Some(lnk) = filtered().get(i).and_then(|&ai| APPS.lock().unwrap().get(ai).map(|a| a.1.clone())) else { return };
    let m = CreatePopupMenu();
    let path = wstr(&lnk);
    if path.starts_with(GROUP) {
        DestroyMenu(m);
        return;
    }
    let file = !path.starts_with("shell:"); // Store apps have no file to run elevated or to show in a folder
    let pin_label = if start_pinned(&path) { t!("Убрать из Пуска", "Remove from Start", ja: "スタートから削除", pt: "Remover do Iniciar", zh: "从开始菜单移除") } else { t!("Добавить в Пуск", "Add to Start", ja: "スタートに追加", pt: "Adicionar ao Iniciar", zh: "添加到开始菜单") };
    let menu = [
        (1, t!("Открыть", "Open", ja: "開く", pt: "Abrir", zh: "打开")),
        (2, t!("Запуск от имени администратора", "Run as administrator", ja: "管理者として実行", pt: "Executar como administrador", zh: "以管理员身份运行")),
        (3, t!("Расположение файла", "Open file location", ja: "ファイルの場所を開く", pt: "Abrir local do arquivo", zh: "打开文件所在位置")),
        (4, pin_label),
    ];
    for (id, label) in menu {
        if file || id == 1 || id == 4 {
            AppendMenuW(m, MF_STRING, id, wide(label).as_ptr());
        }
    }
    let mut pt = POINT { x, y };
    ClientToScreen(hw, &mut pt);
    let cmd = TrackPopupMenu(m, TPM_RETURNCMD | TPM_RIGHTBUTTON, pt.x, pt.y, 0, hw, null());
    DestroyMenu(m);
    match cmd {
        1 => _ = launch(i),
        2 => {
            ShellExecuteW(null_mut(), wide("runas").as_ptr(), lnk.as_ptr(), null(), null(), SW_SHOWNORMAL);
        }
        3 => {
            let p = String::from_utf16_lossy(&lnk[..lnk.len().saturating_sub(1)]);
            winrust_common::reveal(&p);
        }
        4 => {
            start_toggle(&path);
            return; // stay open, the list just changed
        }
        _ => return,
    }
    close();
}

unsafe fn run_act(a: Act, rect: RECT, x: i32) {
    match a {
        Act::VolSlide | Act::BrightSlide => {
            DRAG.set(if a == Act::VolSlide { 1 } else { 2 });
            SetCapture(FH.get());
            slide(a, x, rect);
        }
        Act::WifiMore => toggle(Kind::Wifi),
        Act::WifiSwitch => wifi_radio(WIFI.get() < 0 && NETS.with_borrow(|n| n.is_empty())),
        Act::Tile(i) => match i {
            0 => wifi_radio(WIFI.get() < 0),
            5 => {
                close();
                keys(&[VK_LWIN, VK_CONTROL, b'L' as u16]); // live captions
            }
            1 => match crate::quick::bluetooth() {
                Some(on) => crate::quick::set(false, !on),
                None => {
                    // no answer from the radio list (still reading, or Windows hides it from us): do not sit silent, show Windows' page
                    crate::quick::refresh();
                    NOTE.set(t!("Нет данных о Bluetooth, открываю параметры", "No Bluetooth state, opening Settings", ja: "Bluetooth の状態を取得できません。設定を開きます", pt: "Sem estado do Bluetooth, abrindo as Configurações", zh: "无法获取蓝牙状态，正在打开设置").into());
                    open(&wide("ms-settings:bluetooth"));
                    close();
                }
            },
            2 => crate::quick::set(true, !crate::quick::airplane().unwrap_or(false)),
            3 => {
                let mut pt: POINT = zeroed();
                GetCursorPos(&mut pt);
                let (nar, mag) = (crate::quick::running("Narrator.exe"), crate::quick::running("Magnify.exe"));
                let (sticky, filter) = (crate::quick::sticky_keys(), crate::quick::filter_keys());
                let items = vec![
                    MItem::new(t!("Экранный диктор", "Narrator", ja: "ナレーター", pt: "Narrador", zh: "讲述人")).hint("Win+Ctrl+Enter").on(nar),
                    MItem::new(t!("Экранная лупа", "Magnifier", ja: "拡大鏡", pt: "Lupa", zh: "放大镜")).hint("Win +/Esc").on(mag),
                    MItem::new(t!("Залипание клавиш", "Sticky keys", ja: "固定キー機能", pt: "Teclas de Aderência", zh: "粘滞键")).on(sticky).sep(),
                    MItem::new(t!("Фильтрация ввода", "Filter keys", ja: "フィルター キー機能", pt: "Teclas de Filtro", zh: "筛选键")).on(filter),
                ];
                menu(pt.x, None, items, move |i| match i {
                    0 => keys(&[VK_LWIN, VK_CONTROL, VK_RETURN]),
                    1 => keys(if mag { &[VK_LWIN, VK_ESCAPE] } else { &[VK_LWIN, VK_OEM_PLUS] }),
                    2 => crate::quick::set_keys(false, !sticky),
                    _ => crate::quick::set_keys(true, !filter),
                });
            }
            4 => crate::quick::set_energy_saver(!crate::quick::energy_saver()),
            6 => match crate::quick::hotspot() {
                Some(on) => crate::quick::set_hotspot(!on),
                None => {
                    NOTE.set(t!("Нет подключения к интернету для раздачи, открываю параметры", "No internet connection to share, opening Settings", ja: "共有できるインターネット接続がありません。設定を開きます", pt: "Sem conexão com a internet para compartilhar, abrindo as Configurações", zh: "没有可共享的互联网连接，正在打开设置").into());
                    open(&wide("ms-settings:network-mobilehotspot"));
                    close();
                }
            },
            7 => {
                if !crate::quick::set_night_light(!crate::quick::night_light().unwrap_or(false)) {
                    open(&wide("ms-settings:nightlight")); // no state of its own yet (never set up) or an unknown layout
                    close();
                }
            }
            8 => {
                close();
                let _ = std::process::Command::new("DisplaySwitch.exe").spawn(); // Win+P's own panel; it needs no Explorer
            }
            _ => {}
        },
        Act::Media(j) => {
            if crate::quick::MEDIA.lock().unwrap().is_some() {
                crate::quick::media(j);
            }
        }
        Act::Search => {} // the field already owns the keyboard: a click only keeps the panel open
        Act::Mute => toggle_mute(),
        Act::Menu(i) => {
            close();
            if let Some(pick) = MPICK.take() {
                pick(i as usize);
            }
        }
        Act::Settings(u) => {
            open(&wide(u));
            close();
        }
        Act::CalPrev | Act::CalNext => {
            let (mut y, mut m) = CAL.get();
            m += if a == Act::CalNext { 1 } else { -1 };
            (y, m) = if m < 1 { (y - 1, 12) } else if m > 12 { (y + 1, 1) } else { (y, m) };
            CAL.set((y, m));
        }
        Act::Note(id) => crate::notif::dismiss(id),
        Act::NoteOpen(id) => crate::notif::open(id),
        Act::NoteClear => crate::notif::clear(),
        Act::CalToday => {
            let mut t: SYSTEMTIME = zeroed();
            GetLocalTime(&mut t);
            CAL.set((t.wYear as i32, t.wMonth as i32));
        }
        Act::Net(i) => {
            let n = NETS.with_borrow(|n| n.get(i).map(|n| (n.connected, n.profile.clone(), n.auth, n.secure, n.ssid.clone(), n.g)));
            let Some((connected, profile, auth, secure, ssid, iface)) = n else { return };
            if connected {
                // the card is information; its Disconnect button is the action
            } else if let Some(p) = profile {
                wifi_connect(&p, &iface);
                start_connecting(&ssid);
            } else if !secure {
                NETS.with_borrow(|l| wifi_join(&l[i], ""));
            } else if matches!(auth, 4 | 7 | 8 | 9) {
                PASS.set(Some((i, String::new())));
            } else {
                open(&wide("ms-settings:network-wifi"));
                close();
            }
        }
        Act::NetOff => {
            for_each_wlan(|h, g| _ = WlanDisconnect(h, g, null()));
            NOTE.set(t!("Отключено", "Disconnected", ja: "切断", pt: "Desconectado", zh: "已断开").into());
        }
        Act::Ctx(j) => {
            let Some((ssid, ..)) = CTX.take() else { return };
            match ctx_items(&ssid).get(j as usize).map(|i| i.1) {
                Some(0) => {
                    if let Some(i) = NETS.with_borrow(|n| n.iter().position(|n| n.ssid == ssid)) {
                        run_act(Act::Net(i), rect, x);
                    }
                }
                Some(1) => run_act(Act::NetOff, rect, x),
                Some(2) => forget(&ssid),
                Some(3) => {
                    open(&wide("ms-settings:network-wifisettings"));
                    close();
                }
                _ => {}
            }
        }
        Act::App(i) => {
            if launch(i) {
                close();
            }
        }
    }
}

pub use winrust_common::power::sleep_now;

// ---------- painting ----------

/// A slider: a thick rounded track filled in the accent up to `frac`, and a white knob with a soft shadow.
unsafe fn track(dc: HDC, rc: RECT, frac: f32) {
    let (l, rr, m, th) = (rc.left + sc(10), rc.right - sc(10), (rc.top + rc.bottom) / 2, sc(3));
    fill(dc, RECT { left: l, top: m - th, right: rr, bottom: m + th }, mix(card(), pal().text, 0.12), 2 * th);
    let x = l + ((rr - l) as f32 * frac.clamp(0.0, 1.0)) as i32;
    fill(dc, RECT { left: l, top: m - th, right: x.max(l + 2 * th), bottom: m + th }, pal().accent, 2 * th);
    let kr = sc(10);
    fill(dc, RECT { left: x - kr - 1, top: m - kr, right: x + kr + 1, bottom: m + kr + sc(2) }, mix(card(), 0, 0.22), 2 * kr + 2);
    fill(dc, RECT { left: x - kr, top: m - kr, right: x + kr, bottom: m + kr }, if style().light() { rgb(255, 255, 255) } else { mix(pal().text, card(), 0.04) }, 2 * kr);
}

/// A raised rounded surface: a hairline edge (a soft shadow on the light style) around `base`.
unsafe fn surface(dc: HDC, rc: RECT, base: u32, rad: i32) {
    let light = style().light();
    if light {
        fill(dc, RECT { top: rc.top + sc(1), bottom: rc.bottom + sc(2), ..rc }, mix(pal().bg, pal().dim, 0.16), rad);
    }
    fill(dc, rc, if light { mix(pal().bg, pal().line, 0.9) } else { mix(base, pal().text, 0.07) }, rad);
    fill(dc, RECT { left: rc.left + 1, top: rc.top + 1, right: rc.right - 1, bottom: rc.bottom - 1 }, base, rad - 2);
}

fn inset(rc: RECT, d: i32) -> RECT {
    RECT { left: rc.left + d, top: rc.top + d, right: rc.right - d, bottom: rc.bottom - d }
}

unsafe fn paint(hw: HWND, k: Kind) {
    let mut ps: PAINTSTRUCT = zeroed();
    let wdc = BeginPaint(hw, &mut ps);
    let mut cr: RECT = zeroed();
    GetClientRect(hw, &mut cr);
    BUSY.set(false);
    let (dc, bmp) = (CreateCompatibleDC(wdc), CreateCompatibleBitmap(wdc, cr.right, cr.bottom));
    let old = SelectObject(dc, bmp);
    let rad = if k == Kind::Menu { sc(12) } else { sc(20) };
    fill(dc, cr, if style().light() { mix(pal().bg, pal().dim, 0.3) } else { mix(pal().bg, pal().text, 0.12) }, rad);
    fill(dc, inset(cr, 1), pal().bg, rad);
    winrust_common::style::backdrop(dc, inset(cr, 1), sc(100) as f32 / 100.0);
    SetBkMode(dc, TRANSPARENT as i32);
    let (face, gface) = (wide(ui_face()), wide(winrust_common::style::icon_face()));
    let font = |f: &[u16], px: i32, wt: i32| CreateFontW(-sc(px), 0, 0, 0, wt, 0, 0, 0, 1, 0, 0, 5, 0, f.as_ptr());
    let (ipx, ispx) = (winrust_common::iconfont::icon_px(16), winrust_common::iconfont::icon_px(11));
    let (f_txt, f_small, f_glyph, f_title, f_big) = (font(&face, 13, 400), font(&face, 12, 400), font(&gface, ipx, 400), font(&face, 15, 600), font(&face, 34, 600));
    let (f_semi, f_head, f_gs, f_label) = (font(&face, 13, 600), font(&face, 18, 700), font(&gface, ispx, 400), font(&face, 12, 600));
    let f_date = font(&face, 22, 700); // the notification centre's big date
    let card = card();
    let of = SelectObject(dc, f_txt);
    let (w, h) = size(k);
    let over = OVER.get();
    let hot = |a: Act| over == Some(a);
    // hover highlight that fades; the key is the element's position (flyout keys start at 1_000_000)
    let g = |a: Act, rc: RECT, from: u32, to: u32, rad: i32| glow(dc, rc.top * 4096 + rc.left + 1_000_000, hot(a), rc, from, to, rad);
    let (vol, muted) = VOL.get();

    match k {
        Kind::Quick => {
            let rs = rects(k);
            let q = WIFI.get();
            let ssid = NETS.with_borrow(|n| n.iter().find(|n| n.connected).map(|n| n.ssid.clone()));
            let wsub = match (q >= 0, ssid) {
                (true, Some(s)) => s,
                (true, None) => t!("Подключено", "Connected", ja: "接続済み", pt: "Conectado", zh: "已连接").into(),
                _ if NETS.with_borrow(|n| n.is_empty()) => t!("Выключен", "Off", ja: "オフ", pt: "Desligado", zh: "关").into(),
                _ => t!("Не подключено", "Not connected", ja: "未接続", pt: "Não conectado", zh: "未连接").into(),
            };
            let (bt, air, acc, eco) = (crate::quick::bluetooth(), crate::quick::airplane(), crate::quick::accessibility_on(), crate::quick::energy_saver());
            let onoff = |b: Option<bool>| match b {
                Some(true) => t!("Вкл.", "On", ja: "オン", pt: "Ligado", zh: "开").to_string(),
                Some(false) => t!("Выкл.", "Off", ja: "オフ", pt: "Desligado", zh: "关").to_string(),
                None => t!("Нет", "None", ja: "なし", pt: "Nenhum", zh: "无").to_string(),
            };
            let (hot, night) = (crate::quick::hotspot(), crate::quick::night_light());
            let states = [q >= 0, bt == Some(true), air == Some(true), acc, eco, false, hot == Some(true), night == Some(true), false];
            let tiles = [
                ("\u{E701}", "Wi‑Fi".to_string(), wsub),
                ("\u{E702}", t!("Bluetooth", "Bluetooth", ja: "Bluetooth", pt: "Bluetooth", zh: "蓝牙").to_string(), onoff(bt)),
                ("\u{E709}", t!("Авиарежим", "Airplane mode", ja: "機内モード", pt: "Modo avião", zh: "飞行模式").to_string(), onoff(air)),
                ("\u{E776}", t!("Спец. возможности", "Accessibility", ja: "アクセシビリティ", pt: "Acessibilidade", zh: "辅助功能").to_string(), onoff(Some(acc))),
                ("\u{E945}", t!("Экономия энергии", "Energy saver", ja: "省エネ", pt: "Economia de energia", zh: "节能模式").to_string(), onoff(Some(eco))),
                ("\u{E7F0}", t!("Субтитры", "Live captions", ja: "ライブ キャプション", pt: "Legendas ao vivo", zh: "实时字幕").to_string(), String::new()),
                ("\u{E704}", t!("Точка доступа", "Mobile hotspot", ja: "モバイル ホットスポット", pt: "Hotspot móvel", zh: "移动热点").to_string(), onoff(hot)),
                ("\u{E708}", t!("Ночной свет", "Night light", ja: "夜間モード", pt: "Luz noturna", zh: "夜间模式").to_string(), onoff(night)),
                ("\u{E7F4}", t!("Проецировать", "Project", ja: "表示", pt: "Projetar", zh: "投影").to_string(), String::new()),
            ];
            let drawn = tiles_drawn();
            let lifted = TILE_GRAB.get().filter(|&g| dragging(g)).map(|g| g.0 as usize);
            // the dragged tile last, so it passes over the others
            let mut ids: Vec<usize> = (0..tiles.len()).filter(|&i| Some(i) != lifted).collect();
            ids.extend(lifted);
            for i in ids {
                let (glyph, label, sub) = &tiles[i];
                let (tl, tt) = drawn[i];
                let full = r(tl, tt, tl + 104, tt + 76);
                if lifted == Some(i) {
                    // lifted off the grid: a soft shadow under it
                    fill(dc, RECT { left: full.left - sc(2), top: full.top + sc(4), right: full.right + sc(2), bottom: full.bottom + sc(8) }, mix(pal().bg, 0, if style().light() { 0.12 } else { 0.5 }), sc(20));
                }
                let on = states[i];
                let base = if on { mix(card, pal().accent, 0.12) } else { card };
                surface(dc, full, base, sc(18));
                g(Act::Tile(i as u8), inset(full, 1), base, mix(base, pal().text, 0.05), sc(16));
                // the round icon badge: lit in the accent when on
                let badge = r(tl + 12, tt + 12, tl + 44, tt + 44);
                fill(dc, badge, if on { pal().accent } else { mix(card, pal().text, 0.08) }, sc(32));
                let ink = if on { on_accent() } else { pal().text };
                if i == 0 {
                    // the same arcs as the bar: lit by the signal, a cross when not connected
                    wifi_glyph(dc, (badge.left + badge.right) / 2, (badge.top + badge.bottom) / 2 - sc(1), sc(15), if q >= 0 { arcs_lit(q) } else { 0 }, ink, mix(ink, if on { pal().accent } else { card }, 0.55), if q < 0 { 1 } else { 0 });
                } else {
                    SelectObject(dc, f_glyph);
                    text(dc, glyph, badge, ink, DT_CENTER);
                }
                if let Some(m) = more(i as u8) {
                    let mr = r(tl + 66, tt + 8, tl + 96, tt + 38);
                    g(m, mr, base, mix(base, pal().text, 0.1), sc(30));
                    SelectObject(dc, f_gs);
                    text(dc, "\u{E76C}", mr, pal().dim, DT_CENTER);
                }
                SelectObject(dc, f_label);
                text(dc, label.as_str(), r(tl + 12, tt + 46, tl + 102, tt + 62), pal().text, DT_LEFT);
                if !sub.is_empty() {
                    SelectObject(dc, f_small);
                    text(dc, sub, r(tl + 12, tt + 61, tl + 100, tt + 75), pal().dim, DT_LEFT);
                }
            }
            // sliders sit together on one card
            let n = sliders();
            surface(dc, r(16, SL_TOP - 4, w - 16, SL_TOP + 4 + 44 * n), card, sc(18));
            let mut y = SL_TOP;
            let b = BRIGHT.load(Relaxed);
            if b >= 0 {
                SelectObject(dc, f_glyph);
                text(dc, "\u{E706}", r(24, y, 60, y + 40), mix(pal().dim, pal().text, 0.5), DT_CENTER);
                track(dc, rs.iter().find(|(_, a)| *a == Act::BrightSlide).unwrap().0, b as f32 / 100.0);
                y += 44;
            }
            g(Act::Mute, r(24, y + 2, 60, y + 38), card, mix(card, pal().text, 0.08), sc(36));
            SelectObject(dc, f_glyph);
            text(dc, if muted || vol == 0 { "\u{E74F}" } else { "\u{E767}" }, r(24, y, 60, y + 40), if muted { BAD } else { mix(pal().dim, pal().text, 0.5) }, DT_CENTER);
            track(dc, rs.iter().find(|(_, a)| *a == Act::VolSlide).unwrap().0, if muted { 0.0 } else { vol.max(0) as f32 / 100.0 });
            // the player: what plays now, previous / play-pause / next
            let mc = media_card(w);
            surface(dc, mc, card, sc(18));
            let m = crate::quick::MEDIA.lock().unwrap().clone();
            let tr = RECT { left: mc.left + sc(14), top: mc.top + sc(9), right: mc.right - sc(16 + 40 * 3 + 4), bottom: mc.top + sc(29) };
            SelectObject(dc, f_semi);
            match &m {
                Some(m) => {
                    text(dc, if m.title.is_empty() { t!("Без названия", "Untitled", ja: "タイトルなし", pt: "Sem título", zh: "无标题") } else { m.title.as_str() }, tr, pal().text, DT_LEFT | DT_END_ELLIPSIS);
                    SelectObject(dc, f_small);
                    text(dc, &m.artist, RECT { top: tr.bottom, bottom: tr.bottom + sc(18), ..tr }, pal().dim, DT_LEFT | DT_END_ELLIPSIS);
                }
                None => text(dc, t!("Ничего не воспроизводится", "Nothing playing", ja: "再生中のメディアはありません", pt: "Nada em reprodução", zh: "没有正在播放的内容"), RECT { bottom: mc.bottom - sc(9), ..tr }, pal().dim, DT_LEFT | DT_VCENTER | DT_SINGLELINE),
            }
            SelectObject(dc, f_glyph);
            for (rc, a) in rs.iter().filter(|(_, a)| matches!(a, Act::Media(_))) {
                let Act::Media(j) = *a else { continue };
                if m.is_some() {
                    g(*a, *rc, card, mix(card, pal().text, 0.08), sc(36));
                }
                let glyph = match j { 0 => "\u{E892}", 2 => "\u{E893}", _ if m.as_ref().is_some_and(|m| m.playing) => "\u{E769}", _ => "\u{E768}" };
                text(dc, glyph, *rc, if m.is_some() { pal().text } else { pal().dim }, DT_CENTER);
            }
            // footer: the battery in a pill, the settings gear in a circle
            let (pct, ac) = BAT.get();
            if pct >= 0 {
                let pill = r(16, h - 48, 102, h - 12);
                surface(dc, pill, card, sc(36));
                SelectObject(dc, f_glyph);
                text(dc, if ac { "\u{E83E}" } else { "\u{E83F}" }, r(26, h - 48, 50, h - 12), if ac { GOOD } else if pct <= 15 { BAD } else { pal().text }, DT_CENTER);
                SelectObject(dc, f_semi);
                text(dc, &format!("{pct}%"), r(54, h - 48, 98, h - 12), pal().text, DT_LEFT);
            }
            let gear = r(w - 54, h - 50, w - 14, h - 10);
            surface(dc, gear, card, sc(40));
            g(Act::Settings("ms-settings:"), inset(gear, 1), card, mix(card, pal().text, 0.08), sc(38));
            SelectObject(dc, f_glyph);
            text(dc, "\u{E713}", gear, pal().text, DT_CENTER);
        }
        Kind::Vol => {
            // one slider under its speaker: the sound popover as macOS shows it, without the control centre around it
            let pct = if muted { 0 } else { vol.max(0) };
            SelectObject(dc, f_glyph);
            let gly = if muted || vol <= 0 { "\u{E74F}" } else if vol < 34 { "\u{E993}" } else if vol < 67 { "\u{E994}" } else { "\u{E995}" };
            text(dc, gly, r(12, 12, 48, 48), if muted { BAD } else { pal().text }, DT_CENTER);
            SelectObject(dc, f_semi);
            text(dc, t!("Звук", "Sound", ja: "サウンド", pt: "Som", zh: "声音"), r(52, 14, w - 68, 46), pal().text, DT_LEFT);
            SelectObject(dc, f_small);
            text(dc, &format!("{pct}%"), r(w - 66, 16, w - 14, 44), pal().dim, DT_RIGHT);
            track(dc, r(20, 48, w - 20, 84), pct as f32 / 100.0);
        }
        Kind::Cal => {
            // the notification centre, as the mac shows it: the date up top, the month on a card, then the notifications
            let (y, m) = CAL.get();
            let mut now: SYSTEMTIME = zeroed();
            GetLocalTime(&mut now);
            SelectObject(dc, f_small);
            text(dc, weekday_names()[(now.wDayOfWeek as usize + 6) % 7], r(20, 12, w - 20, 32), pal().dim, DT_LEFT);
            SelectObject(dc, f_date);
            text(dc, &day_month(now.wDay as i32, now.wMonth as i32), r(19, 26, w - 20, 66), pal().text, DT_LEFT);
            // the month on its own raised card
            let card_rc = cal_card(w);
            surface(dc, card_rc, card, sc(16));
            SelectObject(dc, f_semi);
            text(dc, &month_title(y, m), r(18, CAL_TOP + 10, w - 88, CAL_TOP + 38), pal().text, DT_CENTER);
            g(Act::CalPrev, cal_prev(w), card, mix(card, pal().text, 0.08), sc(28));
            g(Act::CalNext, cal_next(w), card, mix(card, pal().text, 0.08), sc(28));
            // thin text chevrons (the bundled icon font has no left/right chevron on Windows 7)
            SelectObject(dc, f_txt);
            text(dc, "\u{2039}", cal_prev(w), mix(pal().dim, pal().text, 0.6), DT_CENTER);
            text(dc, "\u{203A}", cal_next(w), mix(pal().dim, pal().text, 0.6), DT_CENTER);
            // weekday initials, then the days: 40 x 30 cells, today in the accent
            let (gl, gt) = cal_grid(w);
            SelectObject(dc, f_small);
            for (i, d) in weekday_initials().iter().enumerate() {
                let i = i as i32;
                text(dc, d, r(gl + 40 * i, CAL_TOP + 40, gl + 40 * (i + 1), CAL_TOP + 56), pal().dim, DT_CENTER);
            }
            let t = [0, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4];
            let yy = if m < 3 { y - 1 } else { y };
            let first = ((yy + yy / 4 - yy / 100 + yy / 400 + t[m as usize - 1] + 1) % 7 + 6) % 7; // Monday = 0
            let dim = match m {
                2 => if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 { 29 } else { 28 },
                4 | 6 | 9 | 11 => 30,
                _ => 31,
            };
            SelectObject(dc, f_txt);
            for d in 1..=dim {
                let (col, row) = ((first + d - 1) % 7, (first + d - 1) / 7);
                let cell = r(gl + 40 * col, gt + 30 * row, gl + 40 * col + 40, gt + 30 * row + 30);
                let today = now.wYear as i32 == y && now.wMonth as i32 == m && now.wDay as i32 == d;
                if today {
                    fill(dc, r(cell.left + 7, cell.top + 2, cell.right - 7, cell.bottom - 2), pal().accent, sc(26));
                }
                text(dc, &d.to_string(), cell, if today { pal().bg } else { pal().text }, DT_CENTER);
            }
            // notifications: one quiet card each, the app's first letter on a tinted tile
            let list = crate::notif::LIST.lock().unwrap().clone();
            let carded = matches!(list.as_deref(), Some([_, ..]));
            if carded {
                // the heading only earns its line when cards follow it
                SelectObject(dc, f_label);
                text(dc, t!("Уведомления", "Notifications", ja: "通知", pt: "Notificações", zh: "通知"), r(20, CAL_H + 2, w - 120, CAL_H + 28), pal().text, DT_LEFT);
            }
            match list.as_deref() {
                Some([_, ..]) => {
                    let clear = r(w - 116, CAL_H + 2, w - 14, CAL_H + 28);
                    g(Act::NoteClear, clear, pal().bg, pal().hover, sc(8));
                    SelectObject(dc, f_small);
                    text(dc, t!("Очистить", "Clear all", ja: "すべて消去", pt: "Limpar tudo", zh: "全部清除"), clear, pal().dim, DT_RIGHT);
                    for (i, n) in list.iter().flatten().take(crate::notif::ROWS).enumerate() {
                        let top = CAL_H + 32 + NOTE_H * i as i32;
                        let rc = r(12, top, w - 12, top + 58);
                        g(Act::NoteOpen(n.id), rc, card, mix(card, pal().text, 0.06), sc(14));
                        let tile = r(rc.left + 10, top + 15, rc.left + 38, top + 43);
                        fill(dc, tile, mix(card, pal().accent, 0.16), sc(8));
                        SelectObject(dc, f_label);
                        let initial = n.app.chars().next().map(|c| c.to_uppercase().to_string()).unwrap_or_default();
                        text(dc, &initial, tile, pal().accent, DT_CENTER);
                        text(dc, &n.app, r(tile.right + 10, top + 9, w - 46, top + 27), pal().text, DT_LEFT);
                        SelectObject(dc, f_small);
                        text(dc, &n.text, r(tile.right + 10, top + 28, w - 46, top + 50), pal().dim, DT_LEFT);
                        if hot(Act::Note(n.id)) {
                            let x = note_x(w, i as i32);
                            fill(dc, x, mix(card, pal().text, 0.12), sc(13));
                            SelectObject(dc, f_gs);
                            text(dc, "\u{E711}", x, pal().text, DT_CENTER);
                        }
                    }
                }
                other => {
                    SelectObject(dc, f_small);
                    let msg = if other.is_some() { t!("Новых уведомлений нет", "No new notifications", ja: "新しい通知はありません", pt: "Nenhuma notificação nova", zh: "没有新通知") } else { t!("Windows не отдаёт уведомления", "Windows does not share notifications", ja: "Windows が通知を共有していません", pt: "O Windows não compartilha as notificações", zh: "Windows 未提供通知") };
                    text(dc, msg, r(16, CAL_H + 4, w - 16, CAL_H + 30), pal().dim, DT_LEFT);
                }
            }
        }

        Kind::Wifi => {
            let on = NETS.with_borrow(|n| !n.is_empty()) || WIFI.get() >= 0;
            let state = net();
            // header: the title, and a status line only when it says something the list does not
            let note = NOTE.with_borrow(|n| n.clone());
            let sub = if !note.is_empty() {
                Some((note, pal().dim))
            } else if NO_ACCESS.load(Relaxed) {
                Some((t!("Список сетей: включите геолокацию в Windows", "Turn on Windows location to see networks", ja: "一覧には Windows の位置情報が必要です", pt: "Ative a localização para ver as redes", zh: "请开启 Windows 定位以查看网络").into(), pal().dim))
            } else {
                match state {
                    Link::Wifi(_) => None,
                    Link::NoInternet(_) => Some((t!("Подключено, но интернета нет", "Connected, no internet", ja: "接続済み、インターネットなし", pt: "Conectado, sem internet", zh: "已连接，无 Internet").to_string(), WARN)),
                    Link::Cable => Some((t!("Интернет по кабелю", "Online over a cable", ja: "有線でオンライン", pt: "Online por cabo", zh: "有线联网").into(), pal().dim)),
                    Link::Offline if on => Some((t!("Не подключено", "Not connected", ja: "未接続", pt: "Não conectado", zh: "未连接").into(), pal().dim)),
                    Link::Offline => Some((t!("Выключен", "Turned off", ja: "オフ", pt: "Desligado", zh: "已关闭").into(), pal().dim)),
                }
            };
            SelectObject(dc, f_title);
            match &sub {
                Some((s, c)) => {
                    text(dc, "Wi‑Fi", r(18, 13, w - 76, 33), pal().text, DT_LEFT);
                    SelectObject(dc, f_small);
                    text(dc, s, r(18, 33, w - 76, 51), *c, DT_LEFT);
                }
                None => text(dc, "Wi‑Fi", r(18, 18, w - 76, 42), pal().text, DT_LEFT),
            }
            // switch: the track fades to the accent, a white knob glides across
            let sw = r(w - 58, 18, w - 16, 42);
            let ts = ease(hv(1_500_000, on));
            let swh = sw.bottom - sw.top;
            fill(dc, sw, mix(mix(card, pal().text, 0.18), pal().accent, ts), swh);
            let kr = swh / 2 - sc(2);
            let kx = sw.left + swh / 2 + ((sw.right - sw.left - swh) as f32 * ts) as i32;
            let ky = (sw.top + sw.bottom) / 2;
            fill(dc, RECT { left: kx - kr, top: ky - kr, right: kx + kr, bottom: ky + kr }, rgb(255, 255, 255), 2 * kr);
            let rs = rects(k);
            let pass = PASS.with_borrow(|p| p.clone());
            if let Some((i, p)) = pass {
                let name = NETS.with_borrow(|n| n.get(i).map(|n| n.ssid.clone()).unwrap_or_default());
                SelectObject(dc, f_txt);
                text(dc, &tf!("Пароль для «{name}»", "Password for “{name}”", ja: "「{name}」のパスワード", pt: "Senha de “{name}”", zh: "“{name}”的密码"), r(18, 62, w - 18, 84), pal().text, DT_LEFT);
                fill(dc, r(16, 90, w - 16, 128), pal().accent, sc(10));
                fill(dc, r(18, 92, w - 18, 126), card, sc(8));
                let dots = "•".repeat(p.chars().count());
                text(dc, &dots, r(30, 90, w - 30, 128), pal().text, DT_LEFT);
                // a blinking caret after the dots
                if now_ms() / 530 % 2 == 0 {
                    let mut tr = RECT { left: 0, top: 0, right: 0, bottom: 0 };
                    let wd = wide(&dots);
                    DrawTextW(dc, wd.as_ptr(), -1, &mut tr, DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX);
                    let cx = sc(30) + tr.right - tr.left + sc(2);
                    fill(dc, RECT { left: cx, top: sc(100), right: cx + sc(2), bottom: sc(118) }, pal().accent, 0);
                }
                BUSY.set(true);
                SelectObject(dc, f_small);
                text(dc, t!("Enter — подключиться · Esc — отмена", "Enter — connect · Esc — cancel", ja: "Enter — 接続 · Esc — キャンセル", pt: "Enter — conectar · Esc — cancelar", zh: "Enter — 连接 · Esc — 取消"), r(18, 136, w - 18, 156), pal().dim, DT_LEFT);
            } else {
                let (rows, label, _) = wifi_rows();
                let conn = CONN.with_borrow(|c| c.as_ref().map(|c| (c.q, c.phy, c.rx, c.tx)));
                let joining = CONNECTING.with_borrow(|c| c.as_ref().map(|c| c.0.clone()));
                let age = now_ms().saturating_sub(T0.get()) as f32;
                let now = now_ms();
                NETS.with_borrow(|nets| {
                    if nets.is_empty() {
                        SelectObject(dc, f_txt);
                        text(dc, if on { t!("Рядом нет сетей", "No networks nearby", ja: "近くにネットワークがありません", pt: "Nenhuma rede por perto", zh: "附近没有网络") } else { t!("Включите Wi‑Fi, чтобы увидеть сети", "Turn Wi‑Fi on to see networks", ja: "ネットワークを表示するには Wi‑Fi をオンにしてください", pt: "Ative o Wi‑Fi para ver as redes", zh: "开启 Wi‑Fi 以查看网络") }, r(18, 70, w - 18, 110), pal().dim, DT_LEFT);
                    }
                    if let Some(ly) = label {
                        SelectObject(dc, f_small);
                        text(dc, t!("Другие сети", "Other networks", ja: "その他のネットワーク", pt: "Outras redes", zh: "其他网络"), r(20, ly + 2, w - 16, ly + 22), pal().dim, DT_LEFT);
                    }
                    // the connected network on its own card, the others together on one, split by hairlines
                    let others: Vec<usize> = (0..nets.len()).filter(|&i| !nets[i].connected).collect();
                    if let (Some(&a), Some(&b)) = (others.first(), others.last()) {
                        surface(dc, r(12, rows[a].0, w - 12, rows[b].1), card, sc(14));
                    }
                    for (i, n) in nets.iter().enumerate() {
                        let rc = rs[i].0;
                        // rows fade in one after another when the panel opens
                        let t = ease(((age - 40.0 * i as f32) / 220.0).clamp(0.0, 1.0));
                        if t < 1.0 {
                            BUSY.set(true);
                        }
                        let ink = |c: u32| mix(card, c, t);
                        let busy = joining.as_deref() == Some(n.ssid.as_str());
                        if n.connected {
                            surface(dc, rc, card, sc(14));
                        } else if others.last() != Some(&i) {
                            fill(dc, RECT { left: rc.left + sc(48), top: rc.bottom - 1, right: rc.right - sc(14), bottom: rc.bottom }, mix(card, pal().text, 0.08), 0);
                        }
                        let open = hot(Act::Net(i)) || (n.connected && hot(Act::NetOff));
                        g(Act::Net(i), RECT { left: rc.left + sc(4), top: rc.top + sc(4), right: rc.right - sc(4), bottom: rc.bottom - sc(4) }, card, mix(card, pal().text, 0.045), sc(10));
                        // signal arcs; while joining they sweep up one after another
                        let lit = if busy { BUSY.set(true); (now / 230 % 4) as i32 } else { arcs_lit(n.q) };
                        let online = !matches!(state, Link::NoInternet(_));
                        let cy = (rc.top + rc.bottom) / 2;
                        let arc = if n.connected || busy { pal().accent } else { pal().text };
                        wifi_glyph(dc, rc.left + sc(26), cy - sc(1), sc(16), lit, ink(arc), ink(mix(pal().dim, card, 0.55)), if n.connected && !online { 2 } else { 0 });
                        let saved = n.profile.is_some();
                        let (sub, sub_c) = if busy {
                            (format!("{}{}", t!("Подключение", "Connecting", ja: "接続中", pt: "Conectando", zh: "正在连接"), &"...."[..(now / 400 % 4) as usize]), pal().accent)
                        } else if n.connected {
                            let q = conn.map(|c| c.0).unwrap_or(n.q);
                            match conn {
                                _ if !online => (t!("Подключено, без интернета", "Connected, no internet", ja: "接続済み、インターネットなし", pt: "Conectado, sem internet", zh: "已连接，无 Internet").into(), WARN),
                                // under the pointer the line shows the link details instead
                                Some((_, _, rx, tx)) if open => (format!("↓{rx} ↑{tx} {} · {}", t!("Мбит/с", "Mbps", ja: "Mbps", pt: "Mbps", zh: "Mbps"), auth_name(n.auth)), pal().dim),
                                Some((_, phy, ..)) => (format!("{} · {phy} · {q}%", t!("Подключено", "Connected", ja: "接続済み", pt: "Conectado", zh: "已连接")), pal().dim),
                                None => (format!("{} · {q}%", t!("Подключено", "Connected", ja: "接続済み", pt: "Conectado", zh: "已连接")), pal().dim),
                            }
                        } else if !n.secure {
                            (t!("Открытая сеть", "Open network", ja: "オープン ネットワーク", pt: "Rede aberta", zh: "开放网络").into(), WARN)
                        } else if saved {
                            (t!("Сохранена", "Saved", ja: "保存済み", pt: "Salva", zh: "已保存").into(), pal().dim)
                        } else {
                            (String::new(), pal().dim)
                        };
                        let right = rc.right - sc(118);
                        SelectObject(dc, if n.connected { f_semi } else { f_txt });
                        if sub.is_empty() {
                            text(dc, &n.ssid, RECT { left: rc.left + sc(48), right, ..rc }, ink(pal().text), DT_LEFT);
                        } else {
                            text(dc, &n.ssid, RECT { left: rc.left + sc(48), top: cy - sc(19), right, bottom: cy + sc(1) }, ink(pal().text), DT_LEFT);
                            SelectObject(dc, f_small);
                            text(dc, &sub, RECT { left: rc.left + sc(48), top: cy, right, bottom: cy + sc(18) }, ink(sub_c), DT_LEFT);
                        }
                        if busy {
                            // an indeterminate bar sliding along the row's bottom edge
                            let (l, rr) = (rc.left + sc(48), rc.right - sc(16));
                            let span = rr - l;
                            let p = (now % 1300) as f32 / 1300.0;
                            let a = l + ((span as f32) * (ease(p) * 1.3 - 0.3)) as i32;
                            let b = a + span * 3 / 10;
                            fill(dc, RECT { left: l, top: rc.bottom - sc(5), right: rr, bottom: rc.bottom - sc(3) }, mix(card, pal().accent, 0.18), sc(2));
                            fill(dc, RECT { left: a.max(l), top: rc.bottom - sc(5), right: b.min(rr), bottom: rc.bottom - sc(3) }, pal().accent, sc(2));
                        }
                        if n.connected {
                            if open {
                                if let Some(&(ob, _)) = rs.iter().find(|(_, a)| *a == Act::NetOff) {
                                    g(Act::NetOff, ob, card, mix(card, BAD, 0.14), ob.bottom - ob.top);
                                    SelectObject(dc, f_semi);
                                    text(dc, t!("Отключиться", "Disconnect", ja: "切断", pt: "Desconectar", zh: "断开连接"), ob, if hot(Act::NetOff) { BAD } else { pal().dim }, DT_CENTER);
                                }
                            } else {
                                SelectObject(dc, f_glyph);
                                text(dc, "\u{E73E}", RECT { left: rc.right - sc(44), right: rc.right - sc(14), ..rc }, ink(pal().accent), DT_CENTER); // check mark
                            }
                        } else if open && !busy {
                            SelectObject(dc, f_semi);
                            let action = if saved || !n.secure { t!("Подключить", "Connect", ja: "接続", pt: "Conectar", zh: "连接") } else { t!("Ввести пароль", "Enter password", ja: "パスワードを入力", pt: "Digite a senha", zh: "输入密码") };
                            text(dc, action, RECT { left: rc.right - sc(130), right: rc.right - sc(16), ..rc }, pal().accent, DT_RIGHT);
                        } else if n.secure && !busy {
                            SelectObject(dc, f_gs);
                            text(dc, "\u{E72E}", RECT { left: rc.right - sc(42), right: rc.right - sc(14), ..rc }, ink(mix(pal().dim, card, 0.35)), DT_CENTER); // lock
                        }
                    }
                });
            }
            if let Some(&(lr, la)) = rs.iter().find(|(_, a)| matches!(a, Act::Settings(_))) {
                g(la, lr, pal().bg, mix(pal().bg, pal().text, 0.05), sc(10));
                SelectObject(dc, f_txt);
                text(dc, t!("Параметры сети", "Network settings", ja: "ネットワーク設定", pt: "Configurações de rede", zh: "网络设置"), RECT { left: lr.left + sc(8), ..lr }, pal().accent, DT_LEFT);
                SelectObject(dc, f_gs);
                text(dc, "\u{E76C}", RECT { left: lr.right - sc(34), ..lr }, pal().dim, DT_CENTER); // chevron right
            }
            if let Some(&(vr, va)) = rs.iter().find(|(_, a)| matches!(a, Act::Settings("ms-settings:network-vpn"))) {
                g(va, vr, pal().bg, mix(pal().bg, pal().text, 0.05), sc(10));
                SelectObject(dc, f_txt);
                text(dc, "VPN", vr, pal().accent, DT_CENTER);
            }
            // the right-click menu unfolds downward from where it was opened
            if let Some((ssid, mx, my, t0)) = CTX.with_borrow(|c| c.clone()) {
                let items = ctx_items(&ssid);
                let t = ease((now_ms().saturating_sub(t0) as f32 / 150.0).min(1.0));
                if t < 1.0 {
                    BUSY.set(true);
                }
                let full = sc(12 + CTX_ROW * items.len() as i32);
                let mr = RECT { left: mx, top: my, right: mx + sc(CTX_W), bottom: my + (full as f32 * (0.4 + 0.6 * t)) as i32 };
                fill(dc, RECT { left: mr.left - 1, top: mr.top + sc(2), right: mr.right + 1, bottom: mr.bottom + sc(4) }, mix(pal().bg, 0, if style().light() { 0.12 } else { 0.5 }), sc(14));
                surface(dc, mr, card, sc(12));
                for ((ir, a), (label, what)) in ctx_rects().iter().zip(&items) {
                    if ir.bottom > mr.bottom - sc(4) {
                        break; // still unfolding
                    }
                    g(*a, *ir, card, if *what == 2 { mix(card, BAD, 0.12) } else { mix(card, pal().text, 0.06) }, sc(8));
                    SelectObject(dc, f_txt);
                    text(dc, label, RECT { left: ir.left + sc(12), ..*ir }, if *what == 2 { BAD } else { pal().text }, DT_LEFT);
                }
            }
        }
        Kind::Menu => {
            // header: the app's icon on an accent-tinted tile, its name, and what is open
            MHEAD.with_borrow(|hd| {
                if let Some((ic, glyph, title, sub)) = hd {
                    let tile = r(14, 12, 48, 46);
                    fill(dc, tile, mix(pal().bg, pal().accent, 0.16), sc(10));
                    if !ic.is_null() {
                        DrawIconEx(dc, tile.left + sc(5), tile.top + sc(5), *ic, sc(24), sc(24), 0, null_mut(), DI_NORMAL);
                    } else {
                        SelectObject(dc, f_glyph); // no app icon (Style, Language): the menu's own symbol
                        text(dc, glyph, tile, pal().accent, DT_CENTER);
                    }
                    SelectObject(dc, f_title);
                    text(dc, title, r(60, 10, w - 14, 32), pal().text, DT_LEFT);
                    SelectObject(dc, f_small);
                    text(dc, sub, r(60, 30, w - 14, 48), pal().dim, DT_LEFT);
                    fill(dc, r(12, MHEAD_H + 4, w - 12, MHEAD_H + 5), pal().line, 0);
                }
            });
            let rs = rects(k);
            MITEMS.with_borrow(|items| {
                for (rc, a) in rs.iter() {
                    let Act::Menu(i) = *a else { continue };
                    let it = &items[i as usize];
                    if it.sep {
                        fill(dc, RECT { left: rc.left + sc(6), top: rc.top - sc(5), right: rc.right - sc(6), bottom: rc.top - sc(5) + 1 }, pal().line, 0);
                    }
                    let col = if it.danger { BAD } else { pal().text };
                    g(*a, *rc, pal().bg, if it.danger { mix(pal().bg, BAD, 0.22) } else { pal().hover }, sc(8));
                    // plain text rows: a window's own icon is the only picture; the current choice gets an accent dot
                    let mut lx = rc.left + sc(14);
                    if !it.icon.is_null() {
                        DrawIconEx(dc, lx, (rc.top + rc.bottom) / 2 - sc(8), it.icon, sc(16), sc(16), 0, null_mut(), DI_NORMAL);
                        lx += sc(26);
                    }
                    let mut rx = rc.right - sc(14);
                    if it.on {
                        let (cy, d) = ((rc.top + rc.bottom) / 2, sc(4));
                        fill(dc, RECT { left: rx - 2 * d, top: cy - d, right: rx, bottom: cy + d }, pal().accent, 2 * d);
                        rx -= sc(18);
                    }
                    SelectObject(dc, f_small);
                    if !it.hint.is_empty() {
                        text(dc, &it.hint, RECT { left: lx, right: rx, ..*rc }, mix(pal().dim, pal().bg, 0.25), DT_RIGHT);
                    }
                    SelectObject(dc, f_txt);
                    text(dc, &it.label, RECT { left: lx, right: rx - match it.hint.chars().count() { 0 => 0, 1..=2 => sc(20), _ => sc(96) }, ..*rc }, if it.on { pal().accent } else { col }, DT_LEFT);
                }
            });
        }
        Kind::Start => {
            // the launchpad: a dim canvas, a search field at the top, the apps in a 7 × 5 grid, page dots at the foot
            let ink = rgb(240, 240, 245);
            let dim = mix(ink, rgb(0, 0, 0), 0.45);
            let rows = h.max(1) as f32;
            for y in 0..h {
                fill(dc, RECT { left: 0, top: y, right: w, bottom: y + 1 }, mix(rgb(40, 40, 45), rgb(15, 15, 18), y as f32 / rows), 0);
            }
            let sr = lp_search(w);
            fill(dc, sr, mix(rgb(40, 40, 45), rgb(255, 255, 255), 0.16), sc(18));
            fill(dc, inset(sr, 1), mix(rgb(30, 30, 34), rgb(255, 255, 255), 0.08), sc(18));
            SelectObject(dc, f_glyph);
            text(dc, "\u{E721}", RECT { left: sr.left + sc(10), right: sr.left + sc(42), ..sr }, dim, DT_CENTER);
            SelectObject(dc, f_txt);
            let q = QUERY.with_borrow(|q| q.clone());
            let text_rc = RECT { left: sr.left + sc(46), right: sr.right - sc(14), ..sr };
            if q.is_empty() {
                text(dc, t!("Поиск приложений", "Search apps", ja: "アプリを検索", pt: "Pesquisar apps", zh: "搜索应用"), text_rc, dim, DT_LEFT);
            } else {
                text(dc, &q, text_rc, ink, DT_LEFT);
            }
            // a still caret where the typing goes (#235); the placeholder does without one
            if !q.is_empty() {
                let mut tr = RECT { left: 0, top: 0, right: 0, bottom: 0 };
                DrawTextW(dc, wide(&q).as_ptr(), -1, &mut tr, DT_SINGLELINE | DT_NOPREFIX | DT_CALCRECT);
                let cx = (text_rc.left + tr.right).min(text_rc.right) + sc(1);
                fill(dc, RECT { left: cx, top: sr.top + sc(9), right: cx + 1, bottom: sr.bottom - sc(9) }, ink, 0);
            }
            // the grid
            let f = filtered();
            let cells = rects(k); // before APPS is locked: rects() reads it through filtered()
            let apps = APPS.lock().unwrap();
            let icon = sc(LP_ICON);
            for (rc, a) in &cells {
                let Act::App(i) = *a else { continue };
                let Some(app) = f.get(i).and_then(|&ai| apps.get(ai)) else { continue };
                let sel = i == SEL.get();
                if hot(*a) || sel {
                    fill(dc, *rc, if sel { mix(rgb(0, 0, 0), rgb(255, 255, 255), 0.15) } else { mix(rgb(0, 0, 0), rgb(255, 255, 255), 0.09) }, sc(16));
                }
                let top = rc.top + sc(8);
                // an app's own icon; a folder row shows the icons of the apps inside, as Windows 11's folder tiles do
                let icon_of = |p: &Vec<u16>| {
                    ICONS.with_borrow_mut(|m| {
                        *m.entry(p.clone()).or_insert_with(|| {
                            let t = lnk_target(p);
                            lnk_icon(p, &t)
                        })
                    })
                };
                if let Some(g) = wstr(&app.1).strip_prefix(GROUP) {
                    SelectObject(dc, f_glyph);
                    text(dc, "\u{E8B7}", RECT { left: rc.left, top, right: rc.right, bottom: top + icon }, mix(rgb(0, 0, 0), ink, 0.45), DT_CENTER);
                    // up to four of them, in the folder's body: 1 centered, 2 side by side, 3 + 1, else 2 × 2
                    let kids: Vec<&Vec<u16>> = apps.iter().map(|k| &k.1).filter(|p| group_of(&wstr(p)) == Some(g)).take(4).collect();
                    let m = (icon - sc(4)) / 2;
                    let x0 = rc.left + (rc.right - rc.left - icon) / 2;
                    for (n, p) in kids.iter().enumerate() {
                        let ic = icon_of(p);
                        if ic.is_null() {
                            continue;
                        }
                        let (x, y) = match kids.len() {
                            1 => (x0 + (icon - m) / 2, top + (icon - m) / 2),
                            2 => (x0 + n as i32 * (m + sc(4)), top + (icon - m) / 2),
                            3 if n < 2 => (x0 + n as i32 * (m + sc(4)), top),
                            3 => (x0 + (icon - m) / 2, top + m + sc(4)),
                            _ => (x0 + (n as i32 % 2) * (m + sc(4)), top + (n as i32 / 2) * (m + sc(4))),
                        };
                        DrawIconEx(dc, x, y, ic, m, m, 0, null_mut(), DI_NORMAL);
                    }
                } else {
                    let ic = icon_of(&app.1);
                    if !ic.is_null() {
                        DrawIconEx(dc, (rc.left + rc.right - icon) / 2, top, ic, icon, icon, 0, null_mut(), DI_NORMAL);
                    }
                }
                SelectObject(dc, f_small);
                text(dc, &app.0, RECT { left: rc.left + sc(4), top: top + icon + sc(6), right: rc.right - sc(4), bottom: top + icon + sc(26) }, ink, DT_CENTER | DT_END_ELLIPSIS | DT_NOPREFIX);
                SelectObject(dc, f_txt);
            }
            // page dots
            let pages = lp_pages(f.len());
            if pages > 1 {
                let page = SCROLL.get() / lp_per_page();
                let y = h - sc(42);
                let total = pages as i32 * sc(16) - sc(9);
                for p in 0..pages as i32 {
                    let x = w / 2 - total / 2 + p * sc(16);
                    fill(dc, RECT { left: x, top: y, right: x + sc(7), bottom: y + sc(7) }, if p as usize == page { ink } else { mix(ink, rgb(0, 0, 0), 0.55) }, sc(7));
                }
            }
        }
    }

    BitBlt(wdc, 0, 0, cr.right, cr.bottom, dc, 0, 0, SRCCOPY);
    SelectObject(dc, of);
    for f in [f_txt, f_small, f_glyph, f_title, f_big, f_semi, f_head, f_gs, f_label, f_date] {
        DeleteObject(f);
    }
    SelectObject(dc, old);
    DeleteObject(bmp);
    DeleteDC(dc);
    if BUSY.get() {
        SetTimer(hw, 2, 16, None); // next animation frame
    } else {
        KillTimer(hw, 2);
    }
    EndPaint(hw, &ps);
}

// ---------- window proc ----------

unsafe extern "system" fn proc(hw: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_TIMER && wp == 3 {
        anim_step(hw); // also for the fading-out ghost window
        return 0;
    }
    if hw != FH.get() {
        return DefWindowProcW(hw, msg, wp, lp); // ghost or a window still being created
    }
    let Some(k) = FLY.get() else { return DefWindowProcW(hw, msg, wp, lp) };
    let (x, y) = ((lp & 0xffff) as i16 as i32, (lp >> 16 & 0xffff) as i16 as i32);
    match msg {
        WM_PAINT => paint(hw, k),
        WM_ERASEBKGND => return 1,
        // The launchpad covers the screen and has its own ways out (Esc, a click on the empty canvas, launching an app):
        // it must not vanish the moment Windows hands activation back for one reason or another.
        WM_ACTIVATE if wp & 0xffff == 0 && !PREVIEW.load(Relaxed) && k != Kind::Start => {
            // A file drag that began elsewhere (desktop icon, folder window) deactivates this panel with the button still
            // down: keep Start open so the drop can land on it, and close once the button is up (timer 6).
            if k == Kind::Start && GetAsyncKeyState(VK_LBUTTON as i32) < 0 {
                SetTimer(hw, 6, 150, None);
            } else {
                DEACT.set((Some(k), now_ms()));
                close();
            }
        }
        WM_TIMER if wp == 6 => {
            if GetAsyncKeyState(VK_LBUTTON as i32) >= 0 {
                KillTimer(hw, 6);
                if GetForegroundWindow() != hw {
                    close();
                }
            }
        }
        WM_DROPFILES => on_files(hw, wp as HDROP),
        WM_TIMER if wp == 2 => {
            InvalidateRect(hw, null(), 0);
        }
        WM_TIMER => {
            if k == Kind::Cal {
                crate::notif::refresh();
            }
            if k == Kind::Wifi && PASS.with_borrow(|p| p.is_none()) {
                read_nets();
                let (w, h) = (sc(size(k).0), sc(size(k).1));
                // the panel hangs above the bar: keep its bottom edge where it is and grow / shrink upward
                let (x, _) = FIN.get();
                let y = pop_y(h);
                FIN.set((x, y));
                SetWindowPos(hw, null_mut(), x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
                SetWindowRgn(hw, CreateRoundRectRgn(0, 0, w + 1, h + 1, rr(16), rr(16)), 1);
            }
            InvalidateRect(hw, null(), 0);
        }
        WM_MOUSEMOVE => {
            if let Some((t, down, _)) = TILE_GRAB.get() {
                TILE_GRAB.set(Some((t, down, (x, y))));
                InvalidateRect(hw, null(), 0);
            }
            if DRAG.get() != 0 {
                let want = if DRAG.get() == 1 { Act::VolSlide } else { Act::BrightSlide };
                if let Some((rc, a)) = rects(k).into_iter().find(|(_, a)| *a == want) {
                    slide(a, x, rc);
                }
            }
            let o = act_at(k, x, y).map(|a| a.1);
            if OVER.replace(o) != o || DRAG.get() != 0 {
                InvalidateRect(hw, null(), 0);
            }
        }
        WM_LBUTTONDOWN => {
            let hit = act_at(k, x, y);
            if k == Kind::Start && hit.is_none() && !PREVIEW.load(Relaxed) {
                close(); // a click on the empty canvas leaves the launchpad
                return 0;
            }
            if CTX.with_borrow(|c| c.is_some()) && !matches!(hit, Some((_, Act::Ctx(_)))) {
                CTX.set(None); // a click beside the open menu only closes it
            } else if let Some((rc, a)) = hit {
                // a tile acts when the button comes up: until then it may be a drag
                if let Act::Tile(i) = a {
                    TILE_GRAB.set(Some((i, (x, y), (x, y))));
                    SetCapture(hw);
                } else {
                    run_act(a, rc, x);
                }
            }
            if FLY.get().is_some() {
                InvalidateRect(hw, null(), 0);
            }
        }
        WM_RBUTTONUP => {
            match (k, act_at(k, x, y)) {
                (Kind::Start, Some((_, Act::App(i)))) => app_menu(hw, i, x, y),
                (Kind::Wifi, Some((_, Act::Net(_) | Act::NetOff))) if PASS.with_borrow(|p| p.is_none()) => {
                    let i = if let Some((_, Act::Net(i))) = act_at(k, x, y) { i } else { NETS.with_borrow(|n| n.iter().position(|n| n.connected)).unwrap_or(0) };
                    if let Some(ssid) = NETS.with_borrow(|n| n.get(i).map(|n| n.ssid.clone())) {
                        // keep the menu inside the panel
                        let (pw, ph) = (sc(size(k).0), sc(size(k).1));
                        let mh = sc(12 + CTX_ROW * ctx_items(&ssid).len() as i32);
                        CTX.set(Some((ssid, x.min(pw - sc(CTX_W) - sc(8)).max(sc(8)), y.min(ph - mh - sc(8)).max(sc(8)), now_ms())));
                    }
                }
                _ => {}
            }
            InvalidateRect(hw, null(), 0);
        }
        WM_LBUTTONUP => {
            if let Some(g) = TILE_GRAB.take() {
                ReleaseCapture();
                match tile_under(x, y) {
                    // not moved: a click (a drag that came back to its own place does nothing)
                    Some(i) if i == g.0 && !dragging((g.0, g.1, (x, y))) => {
                        let (l, t) = tile_at(i);
                        run_act(Act::Tile(i), r(l, t, l + 104, t + 76), x);
                    }
                    Some(i) if i != g.0 => set_order(moved(order(), g.0, i)),
                    _ => {}
                }
                if FLY.get().is_some() {
                    InvalidateRect(hw, null(), 0);
                }
            }
            let d = DRAG.replace(0);
            if d != 0 {
                ReleaseCapture();
                if d == 2 {
                    set_brightness(BRIGHT.load(Relaxed));
                }
            }
        }
        WM_MOUSEWHEEL => {
            let up = (wp >> 16) as i16 > 0;
            match k {
                Kind::Quick => add_volume(if up { 2 } else { -2 }),
                Kind::Start => {
                    let n = filtered().len();
                    let per = lp_per_page();
                    let page = SCROLL.get() / per;
                    let last = n.saturating_sub(1) / per;
                    let next = if up { page.saturating_sub(1) } else { (page + 1).min(last) };
                    SCROLL.set(next * per);
                }
                _ => {}
            }
            InvalidateRect(hw, null(), 0);
        }
        WM_KEYDOWN if k == Kind::Start && [VK_DOWN, VK_UP, VK_LEFT, VK_RIGHT].iter().any(|v| wp == *v as usize) => {
            // arrows walk the grid; the page follows the selection
            let n = filtered().len();
            if n > 0 {
                let step = LP_COLS as usize;
                let s = match wp {
                    w if w == VK_LEFT as usize => SEL.get().saturating_sub(1),
                    w if w == VK_RIGHT as usize => (SEL.get() + 1).min(n - 1),
                    w if w == VK_UP as usize => SEL.get().saturating_sub(step),
                    _ => (SEL.get() + step).min(n - 1),
                };
                SEL.set(s);
                SCROLL.set(s / lp_per_page() * lp_per_page());
                InvalidateRect(hw, null(), 0);
            }
        }
        WM_CHAR => {
            let c = wp as u32;
            if c == 27 {
                if CTX.with_borrow(|c| c.is_some()) {
                    CTX.set(None);
                } else if PASS.with_borrow(|p| p.is_some()) {
                    PASS.set(None);
                } else if k == Kind::Start && QUERY.with_borrow(|q| !q.is_empty()) {
                    QUERY.set(String::new()); // Esc clears the search first, the next one closes
                    SCROLL.set(0);
                    SEL.set(0);
                } else {
                    close();
                    return 0;
                }
            } else if k == Kind::Wifi && PASS.with_borrow(|p| p.is_some()) {
                if c == 13 {
                    if let Some((i, p)) = PASS.take() {
                        NETS.with_borrow(|n| wifi_join(&n[i], &p));
                    }
                } else if let Some(p) = PASS.with_borrow_mut(|p| p.as_mut().map(|p| &mut p.1 as *mut String)) {
                    let p = &mut *p;
                    if c == 8 {
                        p.pop();
                    } else if let Some(ch) = char::from_u32(c).filter(|_| c >= 32) {
                        p.push(ch);
                    }
                }
            } else if k == Kind::Menu {
                let ch: String = char::from_u32(c).into_iter().flat_map(char::to_lowercase).collect();
                let hit = MKEYS.with_borrow_mut(|(typed, keys)| {
                    typed.push_str(&if ch.is_ascii() { ch } else { flip_layout(&ch) });
                    let hit = keys.iter().position(|k| *k == typed.as_str());
                    if !keys.iter().any(|k| k.starts_with(typed.as_str())) {
                        typed.clear();
                    }
                    hit
                });
                if let Some(i) = hit {
                    close();
                    if let Some(pick) = MPICK.take() {
                        pick(i);
                    }
                    return 0;
                }
            } else if k == Kind::Start {
                if c == 13 {
                    if launch(SEL.get()) {
                        close();
                        return 0;
                    }
                } else {
                    QUERY.with_borrow_mut(|q| {
                        let all = SELALL.replace(false);
                        if c == 1 {
                            SELALL.set(!q.is_empty()); // Ctrl+A
                        } else if c == 127 {
                            // Ctrl+Backspace: the last word
                            if all { q.clear() } else { let t = q.trim_end().len(); q.truncate(q[..t].rfind(' ').map_or(0, |i| i + 1)); }
                        } else if c == 8 {
                            if all { q.clear() } else { q.pop(); }
                        } else if let Some(ch) = char::from_u32(c).filter(|_| c >= 32) {
                            if all { q.clear() }
                            q.push(ch);
                        }
                    });
                    SCROLL.set(0);
                    SEL.set(0);
                    find_loose_exes(hw);
                }
            }
            InvalidateRect(hw, null(), 0);
            repaint_bar();
        }
        _ => return DefWindowProcW(hw, msg, wp, lp),
    }
    0
}

#[cfg(test)]
mod tile_glide_tests {
    #[test]
    fn glides_reach_their_place() {
        let mut x = 0.0;
        for _ in 0..10 {
            x = super::glide(x, 100.0, 16.0);
        }
        assert!(x > 85.0 && x < 100.0, "{x}");
        assert_eq!(super::glide(0.0, 100.0, 500.0), 100.0); // the panel just opened: no glide
    }
}

#[cfg(test)]
mod group_tests {
    #[test]
    fn folders_keep_their_apps_until_opened() {
        let p = |s: &str| format!(r"C:\ProgramData\Microsoft\Windows\Start Menu\Programs\{s}");
        assert_eq!(super::group_of(&p(r"Git\Git Bash.lnk")), Some("Git"));
        assert_eq!(super::group_of(&p("Paint.lnk")), None);
        let paths = vec!["group:Git".to_string(), p(r"Git\Git Bash.lnk"), p(r"Git\Git GUI.lnk"), p("Paint.lnk"), p(r"Solo\Solo.lnk")];
        assert_eq!(super::grouped(&paths, vec![], ""), [0, 3, 4]); // a folder with one app has no row: the app is listed
        assert_eq!(super::grouped(&paths, vec![], "Git"), [0, 1, 2, 3, 4]);
        assert_eq!(super::grouped(&paths, vec![3], ""), [3, 0, 4]);
    }
}

#[cfg(test)]
mod tests {
    use super::{flip_layout, score, init, is_open, toggle, close_now, Kind, FLY, FH, GetModuleHandleW, SetProcessDPIAware, null, null_mut, DestroyWindow, IsWindow};

    #[test]
    fn layout_flip_both_ways() {
        assert_eq!(flip_layout("сркщьу"), "chrome");
        assert_eq!(flip_layout("ntktuhfv"), "телеграм");
        assert_eq!(flip_layout("vs code"), "мы сщву");
    }

    /// The Win button always opens Start: a press right after a close is not dropped, and a state left saying "open" with no
    /// window behind it (CreateWindowExW failed) does not turn the button into a close-only no-op.
    #[test]
    fn win_button_always_opens_start() {
        unsafe {
            SetProcessDPIAware();
            init(GetModuleHandleW(null()));
            toggle(Kind::Start);
            assert!(is_open(Kind::Start), "the first press opens Start");
            toggle(Kind::Start);
            assert!(!is_open(Kind::Start), "the second press closes it");
            toggle(Kind::Start);
            assert!(is_open(Kind::Start), "a press right after the close opens it again");
            let live = FH.get();
            assert!(!live.is_null() && IsWindow(live) != 0);
            DestroyWindow(live);
            close_now();
            // the window is gone but the state still says "open" (what a failed creation or a kill behind our back leaves)
            FLY.set(Some(Kind::Start));
            FH.set(null_mut());
            toggle(Kind::Start);
            assert!(is_open(Kind::Start) && IsWindow(FH.get()) != 0, "the press opens a real panel");
            close_now();
        }
    }

    #[test]
    fn ranking() {
        assert_eq!(score("visual studio code", "vis"), Some(0));
        assert_eq!(score("visual studio code", "cod"), Some(1));
        assert_eq!(score("visual studio code", "vsc"), Some(2));
        assert_eq!(score("calculator", "cul"), Some(3));
        assert_eq!(score("calculator", "xyz"), None);
        assert_eq!(score("calculator", ""), None);
        assert_eq!(score("v", "v"), Some(0)); // one-letter initials do not count, the prefix does
    }
}

#[cfg(test)]
mod tile_tests {
    use super::*;

    #[test]
    fn saved_order_survives_junk_and_moves() {
        assert_eq!(parse_order(""), [0, 1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(parse_order("2 2 99 x 0"), [2, 0, 1, 3, 4, 5, 6, 7, 8]);
        let o = parse_order("");
        assert_eq!(moved(o, 0, 2), [1, 2, 0, 3, 4, 5, 6, 7, 8]);
        assert_eq!(moved(o, 8, 0), [8, 0, 1, 2, 3, 4, 5, 6, 7]);
        assert_eq!(moved(o, 4, 4), o);
    }
}
