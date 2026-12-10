//! topbar: the bar's settings window (the gear, "Bar settings" in the bar's right-click menu): sections on the left, the
//! rows of the chosen one on the right, drawn like rust-settings in the WinRust style. Every change applies at once.
//! Keys: Up/Down move, Left/Right pick in a row of choices, Enter/Space switch, Tab goes between the two sides, Esc closes.
use super::*;
use std::rc::Rc;

const CLASS: &str = "WinRustBarSettings"; // fg_covers() never takes it for a fullscreen app
const SIDE_W: i32 = 220; // the section list, logical px
const NAV_TOP: i32 = 12;
const NAV_H: i32 = 40;
const TOP: i32 = 76; // the first row under the section title
const ROW: i32 = 44;

#[derive(Clone, Copy, PartialEq)]
enum Hit {
    Side(usize),
    Row(usize),
    Chip(usize, usize),
}

enum Kind {
    Head,
    Radio(bool),
    Toggle(bool),
    Choice(Vec<String>, Option<usize>), // chips at the right end, the current one lit
    Action,
    Danger,
}

struct Row {
    label: String,
    hint: String,
    kind: Kind,
    swatch: Option<u32>,
    confirm: bool, // a second click does it ("click again")
    act: Rc<dyn Fn(usize)>, // the chip's index for a Choice, 0 otherwise
}

impl Row {
    fn new(label: impl Into<String>, kind: Kind, act: impl Fn(usize) + 'static) -> Row {
        Row { label: label.into(), hint: String::new(), kind, swatch: None, confirm: false, act: Rc::new(act) }
    }
    fn hint(mut self, h: impl Into<String>) -> Row {
        self.hint = h.into();
        self
    }
    fn swatch(mut self, c: u32) -> Row {
        self.swatch = Some(c);
        self
    }
    fn live(&self) -> bool {
        !matches!(self.kind, Kind::Head)
    }
}

fn head(label: &str) -> Row {
    Row::new(label, Kind::Head, |_| {})
}
fn radio(label: impl Into<String>, on: bool, f: impl Fn() + 'static) -> Row {
    Row::new(label, Kind::Radio(on), move |_| f())
}
fn toggle(label: &str, on: bool, f: impl Fn() + 'static) -> Row {
    Row::new(label, Kind::Toggle(on), move |_| f())
}
fn choice<T: Copy + PartialEq + 'static>(label: &str, opts: &[(T, String)], cur: T, f: impl Fn(T) + 'static) -> Row {
    let vals: Vec<T> = opts.iter().map(|o| o.0).collect();
    Row::new(label, Kind::Choice(opts.iter().map(|o| o.1.clone()).collect(), vals.iter().position(|&v| v == cur)), move |i| {
        if let Some(&v) = vals.get(i) {
            f(v)
        }
    })
}
fn flip(o: Opt) {
    crate::set_opt(o, (crate::opt(o) == 0) as u32);
}

thread_local! {
    static WIN: Cell<HWND> = const { Cell::new(null_mut()) };
    static SEC: Cell<usize> = const { Cell::new(0) };
    static FOCUS: Cell<Option<usize>> = const { Cell::new(None) }; // the keyboard's row in the content
    static IN_SIDE: Cell<bool> = const { Cell::new(true) }; // the keyboard is in the section list
    static KEYS: Cell<bool> = const { Cell::new(false) }; // the last input was a key: the focus ring shows
    static HOVER: Cell<Option<Hit>> = const { Cell::new(None) };
    static SCROLL: Cell<i32> = const { Cell::new(0) }; // logical px
    static ARMED: Cell<bool> = const { Cell::new(false) }; // a confirm row was clicked once
    static HITS: RefCell<Vec<(RECT, Hit)>> = const { RefCell::new(Vec::new()) }; // what the last paint drew where
}

fn title() -> &'static str {
    t!("Настройки панели", "Bar settings", ja: "バーの設定", pt: "Configurações da barra", zh: "任务栏设置")
}

/// (glyph, name, what it holds) of each section, in order.
fn sections() -> [(&'static str, &'static str, &'static str); 7] {
    [
        ("\u{E790}", t!("Тема и цвета", "Theme and colors", ja: "テーマと色", pt: "Tema e cores", zh: "主题与颜色"), t!("Готовый вид панели и окон и ваши цвета поверх него", "A ready-made look for the bar and windows, and your colors on top", ja: "バーとウィンドウのできあいの外観と、その上に適用する色", pt: "Uma aparência pronta para a barra e as janelas, e suas cores por cima", zh: "任务栏和窗口的现成外观，以及在其上的自定义颜色")),
        ("\u{E8F1}", t!("Сохранённые виды", "Saved looks", ja: "保存した外観", pt: "Aparências salvas", zh: "已保存的外观"), t!("Свои наборы на любое настроение", "Your own looks for any mood", ja: "気分に合わせたオリジナルの外観", pt: "Suas próprias aparências para qualquer humor", zh: "随心保存自己的外观")),
        ("\u{E740}", t!("Положение и размер", "Position and size", ja: "位置とサイズ", pt: "Posição e tamanho", zh: "位置与大小"), t!("У какого края экрана и насколько крупно", "Which edge of the screen, and how big", ja: "画面のどの端に置くか、どのくらいの大きさか", pt: "Em qual borda da tela e de que tamanho", zh: "位于屏幕哪一边，以及大小")),
        ("\u{E8A9}", t!("Кнопки на панели", "Buttons on the bar", ja: "バーのボタン", pt: "Botões na barra", zh: "任务栏按钮"), t!("Где они стоят и какие видны", "Where they sit and which are shown", ja: "ボタンの位置と表示するもの", pt: "Onde ficam e quais aparecem", zh: "按钮的位置以及显示哪些")),
        ("\u{E7F4}", t!("Окна и уведомления", "Windows and notifications", ja: "ウィンドウと通知", pt: "Janelas e notificações", zh: "窗口与通知"), t!("Как ведут себя окна, мониторы и уведомления", "How windows, monitors and notifications behave", ja: "ウィンドウ、モニター、通知の動作", pt: "Como janelas, monitores e notificações se comportam", zh: "窗口、显示器和通知的行为")),
        ("\u{E774}", t!("Язык", "Language", ja: "言語", pt: "Idioma", zh: "语言"), t!("Язык всех программ WinRust", "The language of every WinRust program", ja: "すべての WinRust プログラムの言語", pt: "O idioma de todos os programas da WinRust", zh: "所有 WinRust 程序的语言")),
        ("\u{E777}", t!("Сброс", "Reset", ja: "リセット", pt: "Restaurar", zh: "重置"), t!("Тема, цвета, панель. Сохранённые виды останутся", "Theme, colors, bar. Saved looks stay", ja: "テーマ、色、バー。保存した外観は残ります", pt: "Tema, cores, barra. As aparências salvas permanecem", zh: "主题、颜色、任务栏。已保存的外观保留")),
    ]
}

pub(crate) fn style_name(s: i18n::style::Style) -> &'static str {
    use i18n::style::Style::*;
    match s {
        Normal => t!("Обычный", "Normal", ja: "通常", pt: "Normal", zh: "正常"),
        Terminal => t!("Терминал", "Terminal", ja: "ターミナル", pt: "Terminal", zh: "终端"),
        Dock => t!("Плавающий док", "Floating dock", ja: "フローティング ドック", pt: "Dock flutuante", zh: "悬浮停靠"),
        Tiling => t!("Тайлинг", "Tiling", ja: "タイル表示", pt: "Lado a lado", zh: "平铺"),
        Road => t!("Белая дорога", "White road", ja: "白い道", pt: "Estrada branca", zh: "白色道路"),
        Ruby => t!("Рубин", "Ruby", ja: "ルビー", pt: "Rubi", zh: "红宝石"),
        Win98 => "Windows 98",
        Win7 => "Windows 7",
    }
}

pub(crate) fn side_name(s: i18n::style::Side) -> &'static str {
    use i18n::style::Side::*;
    match s {
        Bottom => t!("Снизу", "Bottom", ja: "下", pt: "Embaixo", zh: "底部"),
        Top => t!("Сверху", "Top", ja: "上", pt: "Em cima", zh: "顶部"),
        Left => t!("Слева", "Left", ja: "左", pt: "Esquerda", zh: "左侧"),
        Right => t!("Справа", "Right", ja: "右", pt: "Direita", zh: "右侧"),
    }
}

pub(crate) fn size_name(n: u8) -> &'static str {
    match n {
        0 => t!("Маленькая", "Small", ja: "小", pt: "Pequena", zh: "小"),
        2 => t!("Большая", "Large", ja: "大", pt: "Grande", zh: "大"),
        _ => t!("Обычная", "Normal", ja: "通常", pt: "Normal", zh: "正常"),
    }
}

/// Repaints the bar in the new look; `moved` = its place or size may have changed too.
pub(crate) unsafe fn relook(moved: bool) {
    let bar = BAR.load(Relaxed) as HWND;
    place(bar);
    if moved {
        bar_anim(bar);
    }
    apply_opacity(bar);
    InvalidateRect(bar, null(), 0);
}

/// Bar transparency (the window is layered; 100 % = opaque).
pub(crate) unsafe fn apply_opacity(hwnd: HWND) {
    SetLayeredWindowAttributes(hwnd, 0, (255 * i18n::style::bar_opacity() as u32 / 100) as u8, LWA_ALPHA);
}

fn pct(v: impl std::fmt::Display) -> String {
    format!("{v} %")
}

/// The rows of section `s`, with what each one does.
unsafe fn rows(s: usize) -> Vec<Row> {
    use i18n::style::{self as st, ALL, PALS, Side, Theme};
    match s {
        0 => {
            let mut v = vec![head(t!("Тема", "Theme", ja: "テーマ", pt: "Tema", zh: "主题"))];
            for (k, &s) in ALL.iter().enumerate() {
                v.push(radio(style_name(s), s == style(), move || {
                    st::set_style(s);
                    relook(false);
                }).swatch(PALS[k].accent).hint(if s.beta() { "BETA" } else { "" }));
            }
            v.push(head(t!("Цвета поверх темы", "Colors on top of the theme", ja: "テーマの上に適用する色", pt: "Cores sobre o tema", zh: "在主题之上的颜色")));
            let names = [
                t!("Фон", "Background", ja: "背景", pt: "Fundo", zh: "背景"),
                t!("Линии и рамки", "Lines and borders", ja: "線と枠", pt: "Linhas e bordas", zh: "线条与边框"),
                t!("Наведение", "Hover", ja: "ホバー", pt: "Passar o mouse", zh: "悬停"),
                t!("Нажатие и выбранное", "Pressed and selected", ja: "押下中と選択中", pt: "Pressionado e selecionado", zh: "按下和选中"),
                t!("Акцент", "Accent", ja: "アクセント", pt: "Destaque", zh: "强调色"),
                t!("Текст", "Text", ja: "テキスト", pt: "Texto", zh: "文本"),
                t!("Второстепенный текст", "Secondary text", ja: "補助テキスト", pt: "Texto secundário", zh: "次要文本"),
            ];
            let cur = st::custom_colors().unwrap_or([u32::MAX; 7]);
            let p = st::pal();
            let now = [p.bg, p.line, p.hover, p.active, p.accent, p.text, p.dim]; // what is shown now: the dialog starts there
            for (i, n) in names.into_iter().enumerate() {
                let mine = if cur[i] != u32::MAX { t!("свой", "custom", ja: "カスタム", pt: "personalizada", zh: "自定义") } else { "" };
                v.push(Row::new(n, Kind::Action, move |_| pick_color(i, now[i])).swatch(now[i]).hint(mine));
            }
            v.push(Row::new(t!("Вернуть цвета темы", "Back to the theme's colors", ja: "テーマの色に戻す", pt: "Voltar às cores do tema", zh: "恢复主题颜色"), Kind::Danger, |_| {
                st::reset_custom();
                relook(false);
            }));
            v.push(head(t!("Прозрачность", "Transparency", ja: "透明度", pt: "Transparência", zh: "透明度")));
            let opts: Vec<_> = [100u8, 85, 70, 55, 40].into_iter().map(|v| (v, pct(v))).collect();
            v.push(choice(t!("Непрозрачность панели", "Bar opacity", ja: "バーの不透明度", pt: "Opacidade da barra", zh: "任务栏不透明度"), &opts, st::bar_opacity(), |v| {
                st::set_bar_opacity(v);
                relook(false);
            }));
            v
        }
        1 => {
            let list = st::themes();
            let now = Theme::current("");
            let mut v = vec![head(if list.is_empty() { t!("Пока пусто: настройте вид и сохраните", "None yet: set up a look and save it", ja: "まだありません: 外観を設定して保存してください", pt: "Nenhum ainda: monte uma aparência e salve", zh: "暂无：设置好外观后保存") } else { t!("Мои виды", "My looks", ja: "マイ外観", pt: "Minhas aparências", zh: "我的外观") })];
            for (k, th) in list.iter().enumerate() {
                let accent = if th.colors[4] != u32::MAX { th.colors[4] } else { PALS[ALL.iter().position(|&s| s == th.style).unwrap_or(0)].accent };
                let same = (th.style, th.colors, th.opacity) == (now.style, now.colors, now.opacity);
                v.push(radio(th.name.clone(), same, move || {
                    if let Some(t) = st::themes().get(k) {
                        t.apply();
                        relook(false);
                    }
                }).swatch(accent).hint(style_name(th.style)));
            }
            if !list.is_empty() {
                v.push(head("")); // the button on a card of its own
            }
            v.push(Row::new(t!("Запомнить то, что сейчас на экране", "Save what is on screen now", ja: "今の外観を保存", pt: "Salvar o que está na tela agora", zh: "保存当前外观"), Kind::Action, |_| {
                let mut list = st::themes();
                let name = |n: usize| tf!("Шаблон {}", "Template {}", ja: "テンプレート {}", pt: "Modelo {}", zh: "模板 {}", n);
                let n = (1..).find(|&n| !list.iter().any(|t| t.name == name(n))).unwrap_or(1);
                list.push(Theme::current(&name(n)));
                st::save_themes(&list);
            }));
            if !list.is_empty() {
                v.push(head(t!("Удалить шаблон", "Delete a template", ja: "テンプレートを削除", pt: "Excluir um modelo", zh: "删除模板")));
                for (k, th) in list.iter().enumerate() {
                    v.push(Row::new(th.name.clone(), Kind::Danger, move |_| {
                        let mut list = st::themes();
                        if k < list.len() {
                            list.remove(k);
                            st::save_themes(&list);
                        }
                    }).hint(style_name(th.style)));
                }
            }
            v
        }
        2 => {
            let sides: Vec<_> = [Side::Bottom, Side::Top, Side::Left, Side::Right].into_iter().map(|s| (s, side_name(s).to_string())).collect();
            let delays: Vec<_> = [500u32, 1000, 2000, 5000].into_iter().map(|ms| (ms, tf!("{} с", "{} s", ja: "{} 秒", pt: "{} s", zh: "{} 秒", ms as f32 / 1000.0))).collect();
            let sizes: Vec<_> = (0..3u8).map(|n| (n, size_name(n).to_string())).collect();
            let icons: Vec<_> = [50u8, 60, 70, 80, 90, 100].into_iter().map(|v| (v, pct(v))).collect();
            let texts: Vec<_> = [85u32, 100, 110, 125].into_iter().map(|v| (v, pct(v))).collect();
            vec![
                head(t!("Положение", "Position", ja: "位置", pt: "Posição", zh: "位置")),
                choice(t!("Где панель", "Where the bar is", ja: "バーの位置", pt: "Onde fica a barra", zh: "任务栏位置"), &sides, st::side(), |s| {
                    st::set_side(s);
                    relook(true);
                }),
                toggle(t!("Прятать панель, пока она не нужна", "Hide the bar until needed", ja: "必要なときだけバーを表示", pt: "Esconder a barra até ser necessária", zh: "不用时隐藏任务栏"), st::autohide(), || {
                    st::set_autohide(!st::autohide()); // the reserved strip comes or goes with it
                    relook(true);
                }),
                choice(t!("Прятать, если включено, через", "When hiding is on, hide after", ja: "自動的に隠すまでの時間", pt: "Com ocultação ativa, esconder após", zh: "启用隐藏时，延迟"), &delays, match crate::opt(Opt::HideDelay) { 0 => 2000, v => v }, |ms| {
                    crate::set_opt(Opt::HideDelay, if ms == 2000 { 0 } else { ms })
                }),
                head(t!("Размер", "Size", ja: "サイズ", pt: "Tamanho", zh: "大小")),
                choice(t!("Панель", "Bar", ja: "バー", pt: "Barra", zh: "任务栏"), &sizes, st::bar_size(), |n| {
                    st::set_bar_size(n);
                    relook(true);
                }),
                choice(t!("Значки", "Icons", ja: "アイコン", pt: "Ícones", zh: "图标"), &icons, st::icon_size(), |v| {
                    st::set_icon_size(v);
                    reload_icons();
                    relook(false);
                }),
                choice(t!("Текст", "Text", ja: "文字", pt: "Texto", zh: "文字"), &texts, match crate::opt(Opt::FontPct) { 0 => 100, p => p }, |v| {
                    crate::set_opt(Opt::FontPct, if v == 100 { 0 } else { v });
                    relook(false);
                }),
            ]
        }
        3 => {
            let tb = |f: fn()| move || {
                f();
                relook(true);
            };
            let align = [(false, t!("По центру, как в Windows 11", "Centered, like Windows 11", ja: "中央 (Windows 11 風)", pt: "No centro, como no Windows 11", zh: "居中，如同 Windows 11").to_string()), (true, t!("Слева, как в Windows 10", "On the left, like Windows 10", ja: "左 (Windows 10 風)", pt: "À esquerda, como no Windows 10", zh: "靠左，如同 Windows 10").to_string())];
            let start = [(false, t!("Вместе с кнопками программ", "With the app buttons", ja: "アプリのボタンと一緒", pt: "Junto com os botões dos aplicativos", zh: "与应用按钮在一起").to_string()), (true, t!("Отдельно, в самом углу", "On its own, in the corner", ja: "単独で隅に配置", pt: "Sozinho, no canto", zh: "单独放在角落").to_string())];
            vec![
                head(t!("Где стоят", "Where they sit", ja: "配置", pt: "Onde ficam", zh: "位置")),
                choice(t!("Кнопки программ", "App buttons", ja: "アプリのボタン", pt: "Botões dos aplicativos", zh: "应用按钮"), &align, st::align_left(), |on| {
                    st::set_align_left(on);
                    relook(true);
                }),
                choice(t!("Кнопка Пуск", "Start button", ja: "スタート ボタン", pt: "Botão Iniciar", zh: "开始按钮"), &start, st::start_left(), |on| {
                    st::set_start_left(on);
                    relook(true);
                }),
                toggle(t!("Пуск перед поиском и задачами", "Start before Search and Task View", ja: "スタートを検索とタスク ビューの前に", pt: "Iniciar antes da Pesquisa e da Visão de Tarefas", zh: "开始按钮在搜索和任务视图之前"), crate::opt(Opt::StartFirst) != 0, tb(|| flip(Opt::StartFirst))),
                head(t!("Какие видны", "Which are shown", ja: "表示するボタン", pt: "Quais aparecem", zh: "显示哪些")),
                toggle(t!("Поиск", "Search", ja: "検索", pt: "Pesquisa", zh: "搜索"), crate::opt(Opt::NoSearch) == 0, tb(|| flip(Opt::NoSearch))),
                toggle(t!("Широкое поле поиска", "Wide search field", ja: "幅の広い検索ボックス", pt: "Campo de pesquisa largo", zh: "宽搜索框"), crate::opt(Opt::SearchPill) != 0, tb(|| flip(Opt::SearchPill))),
                toggle(t!("Представление задач", "Task View", ja: "タスク ビュー", pt: "Visão de Tarefas", zh: "任务视图"), crate::opt(Opt::NoTaskView) == 0, tb(|| flip(Opt::NoTaskView))),
                toggle(t!("Кнопки перезагрузки и выключения", "Restart and shut down buttons", ja: "再起動とシャットダウンのボタン", pt: "Botões de reiniciar e desligar", zh: "重启和关机按钮"), crate::power_shown(), tb(|| crate::set_power_shown(!crate::power_shown()))),
                toggle(t!("Баннер магазина модов в Пуске", "Mod store banner in Start", ja: "スタートの MOD ストア バナー", pt: "Faixa da loja de mods no Iniciar", zh: "开始菜单里的模组商店横幅"), crate::opt(Opt::NoStore) == 0, tb(|| flip(Opt::NoStore))),
                toggle(t!("Сенсорная клавиатура", "Touch keyboard", ja: "タッチ キーボード", pt: "Teclado virtual", zh: "触摸键盘"), crate::opt(Opt::Keyboard) != 0, tb(|| flip(Opt::Keyboard))),
                // this window stays one right click on the bar away
                toggle(t!("Шестерёнка", "Settings gear", ja: "設定の歯車", pt: "Engrenagem", zh: "设置齿轮"), crate::opt(Opt::NoGear) == 0, tb(|| flip(Opt::NoGear))).hint(t!("эти настройки есть и по ПКМ на панели", "also on right-click on the bar", ja: "バーの右クリックでも開けます", pt: "também no botão direito da barra", zh: "右键任务栏也可打开")),
                head(t!("Виджеты", "Widgets", ja: "ウィジェット", pt: "Widgets", zh: "小组件")),
                toggle(t!("Загрузка процессора", "Processor load", ja: "CPU 使用率", pt: "Uso do processador", zh: "处理器占用"), crate::opt(Opt::CpuWidget) != 0, tb(|| {
                    flip(Opt::CpuWidget);
                    crate::widgets::poll();
                })),
                toggle(t!("Занятая память", "Memory in use", ja: "メモリ使用率", pt: "Memória em uso", zh: "内存占用"), crate::opt(Opt::MemWidget) != 0, tb(|| {
                    flip(Opt::MemWidget);
                    crate::widgets::poll();
                })),
            ]
        }
        4 => vec![
            head(t!("Окна", "Windows", ja: "ウィンドウ", pt: "Janelas", zh: "窗口")),
            toggle(t!("Прилипают к краям экрана и друг к другу", "Snap to screen edges and to each other", ja: "画面の端やほかのウィンドウに吸着", pt: "Grudam nas bordas da tela e umas nas outras", zh: "吸附到屏幕边缘和其他窗口"), crate::stick(), || crate::set_stick(!crate::stick())),
            Row::new(t!("Разложить открытые окна плиткой", "Tile the open windows", ja: "開いているウィンドウを並べて表示", pt: "Organizar as janelas abertas lado a lado", zh: "平铺打开的窗口"), Kind::Action, |_| {
                DestroyWindow(WIN.get()); // an action on the windows: this one gets out of the way, as the menu did
                tile_windows();
            })
            .hint("Ctrl+Alt+Shift+T"),
            head(t!("Несколько мониторов", "Several monitors", ja: "複数のモニター", pt: "Vários monitores", zh: "多显示器")),
            toggle(t!("Панель на каждом мониторе", "A bar on every monitor", ja: "すべてのモニターにバー", pt: "Uma barra em cada monitor", zh: "每个显示器都有任务栏"), second::enabled(), || {
                second::set_enabled(!second::enabled());
                relook(true);
            }),
            toggle(t!("Панель каждого монитора: только его окна", "Each bar shows only its monitor's windows", ja: "各モニターのバーはそのモニターのウィンドウだけ", pt: "Cada barra mostra só as janelas do seu monitor", zh: "每个任务栏只显示本显示器的窗口"), crate::opt(Opt::OwnMonitor) != 0, || flip(Opt::OwnMonitor)),
            toggle(t!("Alt+Tab показывает окна только своего монитора", "Alt+Tab shows only the windows of its monitor", ja: "Alt+Tab はそのモニターのウィンドウだけを表示", pt: "Alt+Tab mostra só as janelas do próprio monitor", zh: "Alt+Tab 只显示本显示器上的窗口"), st::alttab_per_monitor(), || st::set_alttab_per_monitor(!st::alttab_per_monitor())),
            toggle(t!("Клик по кнопке с несколькими окнами показывает превью", "Clicking a button with several windows shows previews", ja: "複数ウィンドウのボタンをクリックするとプレビュー", pt: "Clicar num botão com várias janelas mostra miniaturas", zh: "点击多窗口按钮时显示预览"), crate::opt(Opt::ClickPreview) != 0, || flip(Opt::ClickPreview)),
            toggle(t!("PrtSc снимает выбранную область", "PrtSc captures a region", ja: "PrtSc で範囲を切り取る", pt: "PrtSc captura uma região", zh: "PrtSc 截取所选区域"), crate::opt(Opt::PrtScRegion) != 0, || flip(Opt::PrtScRegion)),
            toggle(t!("Крупные карточки Alt+Tab", "Large Alt+Tab cards", ja: "Alt+Tab のカードを大きく", pt: "Cartões grandes no Alt+Tab", zh: "Alt+Tab 大卡片"), crate::opt(Opt::BigAltTab) != 0, || flip(Opt::BigAltTab)),
            toggle(t!("Alt+Tab: выбор окна мышью при наведении", "Alt+Tab: hovering picks a window", ja: "Alt+Tab: ポインターを重ねて選択", pt: "Alt+Tab: passar o mouse seleciona", zh: "Alt+Tab：鼠标悬停即选中"), crate::opt(Opt::NoAltHover) == 0, || flip(Opt::NoAltHover)),
            head(t!("Уведомления", "Notifications", ja: "通知", pt: "Notificações", zh: "通知")),
            toggle(t!("Всплывают у часов (без Проводника)", "Pop up by the clock (without Explorer)", ja: "時計のそばに表示 (エクスプローラーなし)", pt: "Aparecem perto do relógio (sem o Explorer)", zh: "在时钟旁弹出（无资源管理器时）"), crate::opt(Opt::NoToasts) == 0, || flip(Opt::NoToasts)),
        ],
        5 => {
            use i18n::Lang::*;
            let mut v = vec![head(t!("Язык всех программ WinRust", "The language of every WinRust program", ja: "すべての WinRust プログラムの言語", pt: "O idioma de todos os programas da WinRust", zh: "所有 WinRust 程序的语言"))];
            v.extend([En, Ru, Ja, Pt, Zh, Cs].into_iter().map(|l| {
                radio(l.name(), l == lang!(), move || {
                    i18n::set_lang(l);
                    InvalidateRect(BAR.load(Relaxed) as HWND, null(), 0);
                })
            }));
            v
        }
        _ => vec![
            head(t!("По умолчанию", "Defaults", ja: "既定値", pt: "Padrões", zh: "默认值")),
            Row {
                confirm: true,
                ..Row::new(t!("Сбросить всё по умолчанию", "Reset everything to defaults", ja: "すべて初期設定に戻す", pt: "Restaurar tudo ao padrão", zh: "将所有设置恢复默认"), Kind::Danger, |_| {
                    i18n::style::reset_all();
                    crate::OPTS.iter().for_each(|o| crate::set_opt(o.0, 0));
                    relook(true);
                })
            },
        ],
    }
}

/// One colour of the look, from the Windows colour dialog.
unsafe fn pick_color(i: usize, now: u32) {
    use windows_sys::Win32::UI::Controls::Dialogs::{CC_FULLOPEN, CC_RGBINIT, CHOOSECOLORW, ChooseColorW};
    static CUST: std::sync::Mutex<[u32; 16]> = std::sync::Mutex::new([0xFFFFFF; 16]);
    let mut cust = CUST.lock().unwrap();
    let mut cc: CHOOSECOLORW = zeroed();
    cc.lStructSize = size_of::<CHOOSECOLORW>() as u32;
    cc.hwndOwner = WIN.get();
    cc.rgbResult = now;
    cc.lpCustColors = cust.as_mut_ptr();
    cc.Flags = CC_RGBINIT | CC_FULLOPEN;
    if ChooseColorW(&mut cc) != 0 {
        i18n::style::set_custom_color(i, Some(cc.rgbResult));
        relook(false);
    }
}

/// The next row the keyboard can stand on after `from`, downwards or upwards; stays put at the ends.
fn step(live: &[bool], from: Option<usize>, down: bool) -> Option<usize> {
    let mut i = from;
    loop {
        i = match (i, down) {
            (None, true) => Some(0),
            (None, false) => live.len().checked_sub(1),
            (Some(k), true) => (k + 1 < live.len()).then_some(k + 1),
            (Some(k), false) => k.checked_sub(1),
        };
        match i {
            None => return from.or_else(|| live.iter().position(|&l| l)),
            Some(k) if live[k] => return Some(k),
            _ => {}
        }
    }
}

/// How far `n` rows can scroll in a content area `h` logical px high.
fn max_scroll(n: usize, h: i32) -> i32 {
    (TOP + ROW * n as i32 + 24 - h).max(0)
}

/// The scroll that shows row `i` whole, moving as little as possible from `now`.
fn keep_visible(now: i32, i: usize, h: i32) -> i32 {
    let (t, b) = (ROW * i as i32, TOP + ROW * (i as i32 + 1) + 12);
    now.min(t).max(b - h)
}

/// Opens the window, or brings the open one to the front.
pub(crate) unsafe fn bar_settings() {
    let w = WIN.get();
    if !w.is_null() && IsWindow(w) != 0 {
        if IsIconic(w) != 0 {
            ShowWindow(w, SW_RESTORE);
        }
        SetForegroundWindow(w);
        return;
    }
    fly::close(); // a flyout still open (the clock's, a menu) fades out
    let (hi, class) = (GetModuleHandleW(null()), wide(CLASS));
    let wc = WNDCLASSW { lpfnWndProc: Some(proc), hInstance: hi, hIcon: LoadIconW(hi, 1 as _), hCursor: LoadCursorW(null_mut(), IDC_ARROW), lpszClassName: class.as_ptr(), ..zeroed() };
    RegisterClassW(&wc); // 0 the second time: the class is there already
    // in the middle of the monitor the bar is on
    let mut mi: MONITORINFO = zeroed();
    mi.cbSize = size_of::<MONITORINFO>() as u32;
    GetMonitorInfoW(MonitorFromWindow(BAR.load(Relaxed) as HWND, MONITOR_DEFAULTTOPRIMARY), &mut mi);
    let a = mi.rcWork;
    let (ww, wh) = (sc(840).min(a.right - a.left), sc(600).min(a.bottom - a.top));
    (SEC.set(0), FOCUS.set(None), IN_SIDE.set(true), SCROLL.set(0), ARMED.set(false), HOVER.set(None));
    let h = CreateWindowExW(0, class.as_ptr(), wide(title()).as_ptr(), WS_OVERLAPPEDWINDOW & !WS_MAXIMIZEBOX, a.left + (a.right - a.left - ww) / 2, a.top + (a.bottom - a.top - wh) / 2, ww, wh, null_mut(), null_mut(), hi, null());
    if h.is_null() {
        return;
    }
    WIN.set(h);
    frame(h);
    ShowWindow(h, SW_SHOW);
    SetForegroundWindow(h);
}

/// Title bar and border in the style's colours (Windows 11; older Windows keeps its own), as in rust-settings.
unsafe fn frame(h: HWND) {
    let p = pal();
    let set = |attr: u32, v: u32| windows_sys::Win32::Graphics::Dwm::DwmSetWindowAttribute(h, attr, &v as *const u32 as _, 4);
    set(20, !style().light() as u32); // dark caption buttons, except on the light styles
    set(35, mix(p.bg, p.text, 0.03)); // caption: one surface with the section list
    set(36, p.text);
    set(34, mix(p.bg, p.text, 0.1));
    set(33, if style().square() { 1 } else { 2 });
}

/// The content height in logical px.
unsafe fn content_h(h: HWND) -> i32 {
    let mut rc: RECT = zeroed();
    GetClientRect(h, &mut rc);
    (rc.bottom as f32 / SCALE.get()) as i32
}

unsafe fn goto(h: HWND, s: usize) {
    if s != SEC.get() {
        (SEC.set(s), FOCUS.set(None), SCROLL.set(0), ARMED.set(false));
    }
    InvalidateRect(h, null(), 0);
}

/// Runs row `i` (chip `opt` of a row of choices; a click beside the chips only puts the focus there) and shows the result.
unsafe fn activate(h: HWND, i: usize, opt: Option<usize>) {
    let Some(r) = rows(SEC.get()).into_iter().nth(i).filter(Row::live) else { return };
    let armed = ARMED.replace(false);
    if r.confirm && !armed {
        ARMED.set(true);
    } else if opt.is_some() || !matches!(r.kind, Kind::Choice(..)) {
        (r.act)(opt.unwrap_or(0));
    }
    if IsWindow(h) == 0 {
        return; // the action closed the window
    }
    SetWindowTextW(h, wide(title()).as_ptr()); // the language may have changed
    frame(h);
    InvalidateRect(h, null(), 0);
}

unsafe fn key(h: HWND, vk: u16) {
    let rs = rows(SEC.get());
    let live: Vec<bool> = rs.iter().map(Row::live).collect();
    let n = sections().len();
    FOCUS.set(FOCUS.get().filter(|&i| i < live.len())); // a deleted template took its row away
    KEYS.set(true);
    match vk {
        VK_ESCAPE => {
            DestroyWindow(h);
            return;
        }
        VK_TAB => IN_SIDE.set(!IN_SIDE.get()),
        VK_UP | VK_DOWN if IN_SIDE.get() => goto(h, if vk == VK_UP { SEC.get().saturating_sub(1) } else { (SEC.get() + 1).min(n - 1) }),
        VK_RIGHT | VK_RETURN if IN_SIDE.get() => IN_SIDE.set(false),
        VK_UP | VK_DOWN | VK_HOME | VK_END if !IN_SIDE.get() => {
            let to = match vk {
                VK_HOME => step(&live, None, true),
                VK_END => step(&live, None, false),
                _ => step(&live, FOCUS.get(), vk == VK_DOWN),
            };
            FOCUS.set(to);
        }
        VK_LEFT | VK_RIGHT if !IN_SIDE.get() => match FOCUS.get().and_then(|i| rs.get(i).map(|r| (i, &r.kind))) {
            Some((i, Kind::Choice(o, cur))) => {
                let c = cur.unwrap_or(0);
                let to = if vk == VK_LEFT { c.saturating_sub(1) } else { (c + 1).min(o.len() - 1) };
                if Some(to) != *cur {
                    activate(h, i, Some(to));
                }
            }
            _ if vk == VK_LEFT => IN_SIDE.set(true),
            _ => {}
        },
        VK_RETURN | VK_SPACE if !IN_SIDE.get() => {
            if let Some(i) = FOCUS.get() {
                activate(h, i, None);
            }
        }
        _ => return,
    }
    if !IN_SIDE.get() {
        FOCUS.set(FOCUS.get().or_else(|| step(&live, None, true)));
        if let Some(i) = FOCUS.get() {
            SCROLL.set(keep_visible(SCROLL.get(), i, content_h(h)));
        }
    }
    InvalidateRect(h, null(), 0);
}

unsafe fn hit(x: i32, y: i32) -> Option<Hit> {
    HITS.with_borrow(|v| v.iter().rev().find(|(r, _)| x >= r.left && x < r.right && y >= r.top && y < r.bottom).map(|&(_, h)| h))
}

unsafe fn paint(h: HWND) {
    let mut ps: PAINTSTRUCT = zeroed();
    let wdc = BeginPaint(h, &mut ps);
    let mut cr: RECT = zeroed();
    GetClientRect(h, &mut cr);
    let (cw, ch) = (cr.right, cr.bottom);
    let (dc, bmp) = (CreateCompatibleDC(wdc), CreateCompatibleBitmap(wdc, cw, ch));
    let old = SelectObject(dc, bmp);
    SetBkMode(dc, TRANSPARENT as i32);
    let p = pal();
    let (card, side, line) = (card(), mix(p.bg, p.text, 0.03), mix(p.bg, p.text, 0.1));
    let hover_c = mix(card, p.text, 0.06);
    let (face, gface) = (wide(ui_face()), wide(winrust_common::style::icon_face()));
    let font = |f: &[u16], px: i32, wt: i32| CreateFontW(-sc(px), 0, 0, 0, wt, 0, 0, 0, 1, 0, 0, 5, 0, f.as_ptr());
    let (f_body, f_title, f_small, f_head, f_glyph) = (font(&face, 14, 400), font(&face, 24, 600), font(&face, 12, 400), font(&face, 13, 600), font(&gface, 15, 400));
    let of = SelectObject(dc, f_body);
    let hov = HOVER.get();
    let keys = KEYS.get();
    let ring = |r: RECT, rad: i32| {
        fill(dc, r, p.accent, rad);
        fill(dc, RECT { left: r.left + sc(2), top: r.top + sc(2), right: r.right - sc(2), bottom: r.bottom - sc(2) }, card, rad - sc(4));
    };
    let mut hits = Vec::new();
    fill(dc, cr, p.bg, 0);
    winrust_common::style::backdrop(dc, RECT { left: sc(SIDE_W), ..cr }, SCALE.get());
    fill(dc, RECT { right: sc(SIDE_W), ..cr }, side, 0);
    fill(dc, RECT { left: sc(SIDE_W), right: sc(SIDE_W) + 1, ..cr }, line, 0);

    // the section list
    let secs = sections();
    for (i, (glyph, name, _)) in secs.iter().enumerate() {
        let r = RECT { left: sc(10), top: sc(NAV_TOP + NAV_H * i as i32), right: sc(SIDE_W - 10), bottom: sc(NAV_TOP + NAV_H * (i as i32 + 1) - 2) };
        let sel = i == SEC.get();
        if sel || hov == Some(Hit::Side(i)) {
            fill(dc, r, if sel { line } else { mix(side, p.text, 0.05) }, rr(16));
        }
        if sel {
            fill(dc, RECT { left: r.left, top: r.top + sc(10), right: r.left + sc(3), bottom: r.bottom - sc(10) }, p.accent, sc(3));
        }
        if sel && keys && IN_SIDE.get() {
            fill(dc, RECT { top: r.bottom - sc(2), ..r }, p.accent, 0);
        }
        SelectObject(dc, f_glyph);
        text(dc, glyph, RECT { left: r.left + sc(12), right: r.left + sc(36), ..r }, if sel { p.accent } else { p.dim }, DT_CENTER);
        SelectObject(dc, f_body);
        text(dc, name, RECT { left: r.left + sc(46), ..r }, if sel { p.text } else { mix(p.dim, p.text, 0.5) }, DT_LEFT);
        hits.push((r, Hit::Side(i)));
    }

    // the chosen section
    let (cl, crt) = (sc(SIDE_W + 28), cw - sc(28));
    let (_, name, sub) = secs[SEC.get().min(secs.len() - 1)];
    SelectObject(dc, f_title);
    text(dc, name, RECT { left: cl, top: sc(14), right: crt, bottom: sc(48) }, p.text, DT_LEFT);
    SelectObject(dc, f_small);
    text(dc, sub, RECT { left: cl, top: sc(46), right: crt, bottom: sc(66) }, p.dim, DT_LEFT);
    let rs = rows(SEC.get());
    let scroll = SCROLL.get().min(max_scroll(rs.len(), (ch as f32 / SCALE.get()) as i32));
    SCROLL.set(scroll);
    let saved = SaveDC(dc);
    IntersectClipRect(dc, sc(SIDE_W) + 1, sc(TOP - 8), cw, ch);
    let y_of = |i: usize| sc(TOP + ROW * i as i32 - scroll);
    // one card behind each run of rows between captions
    let mut i = 0;
    while i < rs.len() {
        if !rs[i].live() {
            i += 1;
            continue;
        }
        let s = i;
        while i < rs.len() && rs[i].live() {
            i += 1;
        }
        fill(dc, RECT { left: cl, top: y_of(s), right: crt, bottom: y_of(i) }, card, rr(16));
    }
    for (i, r) in rs.iter().enumerate() {
        let rc = RECT { left: cl, top: y_of(i), right: crt, bottom: y_of(i + 1) };
        if rc.bottom < 0 || rc.top > ch {
            continue;
        }
        if let Kind::Head = r.kind {
            SelectObject(dc, f_head);
            text(dc, &r.label, RECT { left: cl + sc(4), top: rc.bottom - sc(30), right: crt, bottom: rc.bottom - sc(6) }, p.dim, DT_LEFT);
            continue;
        }
        if i > 0 && rs[i - 1].live() {
            fill(dc, RECT { left: cl + sc(16), top: rc.top, right: crt - sc(16), bottom: rc.top + 1 }, line, 0);
        }
        let focused = keys && !IN_SIDE.get() && FOCUS.get() == Some(i);
        let inner = RECT { left: rc.left + sc(4), top: rc.top + sc(3), right: rc.right - sc(4), bottom: rc.bottom - sc(3) };
        if focused {
            ring(inner, rr(12));
        }
        if hov == Some(Hit::Row(i)) && !matches!(r.kind, Kind::Choice(..)) {
            fill(dc, if focused { RECT { left: inner.left + sc(2), top: inner.top + sc(2), right: inner.right - sc(2), bottom: inner.bottom - sc(2) } } else { inner }, hover_c, rr(10));
        }
        let (mut lx, mut rx) = (rc.left + sc(16), rc.right - sc(16));
        let cy = (rc.top + rc.bottom) / 2;
        if let Some(c) = r.swatch {
            let d = sc(9);
            fill(dc, RECT { left: lx, top: cy - d, right: lx + 2 * d, bottom: cy + d }, line, 2 * d); // ring: the dot shows on any background
            fill(dc, RECT { left: lx + 1, top: cy - d + 1, right: lx + 2 * d - 1, bottom: cy + d - 1 }, c, 2 * d);
            lx += sc(30);
        }
        let mut label_c = p.text;
        match &r.kind {
            Kind::Radio(on) => {
                let d = sc(9);
                fill(dc, RECT { left: rx - 2 * d, top: cy - d, right: rx, bottom: cy + d }, if *on { p.accent } else { mix(card, p.text, 0.35) }, 2 * d);
                fill(dc, RECT { left: rx - 2 * d + sc(2), top: cy - d + sc(2), right: rx - sc(2), bottom: cy + d - sc(2) }, card, 2 * d);
                if *on {
                    fill(dc, RECT { left: rx - d - sc(4), top: cy - sc(4), right: rx - d + sc(4), bottom: cy + sc(4) }, p.accent, sc(8));
                    label_c = p.accent;
                }
                rx -= sc(30);
            }
            Kind::Toggle(on) => {
                let (w, th) = (sc(40), sc(22));
                let tr = RECT { left: rx - w, top: cy - th / 2, right: rx, bottom: cy - th / 2 + th };
                fill(dc, tr, if *on { p.accent } else { mix(card, p.text, 0.2) }, th);
                let k = th - sc(6);
                let kx = if *on { tr.right - k - sc(3) } else { tr.left + sc(3) };
                fill(dc, RECT { left: kx, top: tr.top + sc(3), right: kx + k, bottom: tr.top + sc(3) + k }, if *on { on_accent() } else { p.text }, k);
                rx -= w + sc(14);
            }
            Kind::Choice(opts, cur) => {
                SelectObject(dc, f_small);
                let ws: Vec<i32> = opts.iter().map(|o| (text_size(dc, f_small, o).0 + sc(22)).max(sc(48))).collect();
                let mut x = rx - ws.iter().sum::<i32>() - sc(4) * (ws.len() as i32 - 1).max(0);
                let pill = sc(28);
                for (k, o) in opts.iter().enumerate() {
                    let pr = RECT { left: x, top: cy - pill / 2, right: x + ws[k], bottom: cy - pill / 2 + pill };
                    let on = *cur == Some(k);
                    let bg = if on { p.accent } else if hov == Some(Hit::Chip(i, k)) { mix(card, p.text, 0.12) } else { mix(card, p.text, 0.06) };
                    fill(dc, pr, bg, rr(14));
                    text(dc, o, pr, if on { on_accent() } else { p.text }, DT_CENTER);
                    hits.push((pr, Hit::Chip(i, k)));
                    x += ws[k] + sc(4);
                }
                rx -= ws.iter().sum::<i32>() + sc(4) * opts.len() as i32 + sc(12);
            }
            Kind::Action => {
                SelectObject(dc, f_glyph);
                text(dc, "\u{E76C}", RECT { left: rx - sc(16), right: rx, ..rc }, p.dim, DT_RIGHT);
                rx -= sc(26);
            }
            Kind::Danger => label_c = i18n::style::BAD,
            Kind::Head => {}
        }
        let hint = if r.confirm && ARMED.get() { t!("Нажмите ещё раз, чтобы подтвердить", "Click again to confirm", ja: "もう一度クリックして確定", pt: "Clique de novo para confirmar", zh: "再次点击以确认") } else { r.hint.as_str() };
        let mut hint_w = 0;
        if !hint.is_empty() {
            SelectObject(dc, f_small);
            hint_w = text_size(dc, f_small, hint).0.min((rx - lx) / 2);
            text(dc, hint, RECT { left: rx - hint_w, right: rx, ..rc }, if hint == "BETA" { rgb(255, 59, 48) } else if r.confirm { i18n::style::BAD } else { p.dim }, DT_RIGHT);
            hint_w += sc(12);
        }
        SelectObject(dc, f_body);
        text(dc, &r.label, RECT { left: lx, right: rx - hint_w, ..rc }, label_c, DT_LEFT);
        hits.push((rc, Hit::Row(i)));
    }
    RestoreDC(dc, saved);
    let top = sc(TOP - 8); // rows scrolled under the title take no clicks
    hits.retain(|(r, h)| matches!(h, Hit::Side(_)) || r.bottom > top);
    HITS.set(hits);
    BitBlt(wdc, 0, 0, cw, ch, dc, 0, 0, SRCCOPY);
    SelectObject(dc, of);
    for f in [f_body, f_title, f_small, f_head, f_glyph] {
        DeleteObject(f);
    }
    SelectObject(dc, old);
    DeleteObject(bmp);
    DeleteDC(dc);
    EndPaint(h, &ps);
}

unsafe extern "system" fn proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let (x, y) = ((lp & 0xFFFF) as i16 as i32, (lp >> 16 & 0xFFFF) as i16 as i32);
    match msg {
        WM_PAINT => paint(h),
        WM_ERASEBKGND => return 1,
        WM_SIZE => {
            InvalidateRect(h, null(), 0);
        }
        WM_GETMINMAXINFO => {
            let mm = &mut *(lp as *mut MINMAXINFO);
            mm.ptMinTrackSize = POINT { x: sc(620), y: sc(420) };
        }
        WM_MOUSEMOVE => {
            let mut te = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: h, dwHoverTime: 0 };
            TrackMouseEvent(&mut te);
            let now = hit(x, y);
            if HOVER.replace(now) != now {
                InvalidateRect(h, null(), 0);
            }
        }
        WM_MOUSELEAVE => {
            if HOVER.replace(None).is_some() {
                InvalidateRect(h, null(), 0);
            }
        }
        WM_LBUTTONDOWN => {
            KEYS.set(false);
            match hit(x, y) {
                Some(Hit::Side(s)) => {
                    IN_SIDE.set(true);
                    goto(h, s);
                }
                Some(Hit::Row(i)) => {
                    (IN_SIDE.set(false), FOCUS.set(Some(i)));
                    activate(h, i, None);
                }
                Some(Hit::Chip(i, k)) => {
                    (IN_SIDE.set(false), FOCUS.set(Some(i)));
                    activate(h, i, Some(k));
                }
                None => {}
            }
        }
        WM_MOUSEWHEEL => {
            let d = (wp >> 16) as i16 as i32;
            SCROLL.set((SCROLL.get() - d * ROW / 120 * 2).max(0)); // paint clamps the bottom end
            HOVER.set(None);
            InvalidateRect(h, null(), 0);
        }
        WM_KEYDOWN => key(h, wp as u16),
        WM_DESTROY => {
            WIN.set(null_mut());
            HITS.set(Vec::new());
        }
        m if m == i18n::style::msg() => {
            i18n::style::reload(); // the bar's own window procedure may not have run yet
            SetWindowTextW(h, wide(title()).as_ptr());
            frame(h);
            InvalidateRect(h, null(), 0);
        }
        _ => return DefWindowProcW(h, msg, wp, lp),
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_skip_captions_and_stop_at_the_ends() {
        let live = [false, true, true, false, true];
        assert_eq!(step(&live, None, true), Some(1)); // the caption on top is skipped
        assert_eq!(step(&live, Some(2), true), Some(4));
        assert_eq!(step(&live, Some(4), true), Some(4)); // the last row stays
        assert_eq!(step(&live, Some(1), false), Some(1)); // so does the first
        assert_eq!(step(&live, None, false), Some(4));
        assert_eq!(step(&[false], None, true), None);
    }

    #[test]
    fn scrolling_keeps_the_focused_row_in_view() {
        assert_eq!(max_scroll(3, 600), 0);
        assert_eq!(max_scroll(20, 600), TOP + ROW * 20 + 24 - 600);
        assert_eq!(keep_visible(0, 2, 600), 0); // already in view
        let s = keep_visible(0, 19, 600);
        assert!(TOP + ROW * 20 - s <= 600 && s > 0); // scrolled down just enough
        assert_eq!(keep_visible(s, 0, 600), 0); // and back up for the first row
    }

    #[test]
    fn every_section_has_a_title_and_rows() {
        assert_eq!(title(), "Настройки панели");
        for s in 0..sections().len() {
            assert!(unsafe { rows(s) }.iter().any(Row::live), "section {s} has nothing to change");
        }
    }
}
