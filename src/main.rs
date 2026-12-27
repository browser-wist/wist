#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
use serde_json::json;
use std::path::PathBuf;
use std::time::{Duration, Instant};
#[cfg(windows)]
use tao::platform::windows::{IconExtWindows, WindowBuilderExtWindows, WindowExtWindows};
use tao::{
    event::{Event, WindowEvent},
    event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy, EventLoopWindowTarget},
    window::{Fullscreen, Window, WindowBuilder},
};
use wry::{
    dpi::{LogicalPosition, LogicalSize},
    http::Request,
    PageLoadEvent, Rect, WebContext, WebView, WebViewBuilder,
};

mod overlay;
use overlay::{
    begin_close_overlay, clamp_overlay_h, create_overlay, hide_overlay, open_overlay, overlay_rect,
    panel_metrics, Overlay,
};
mod settings;
mod storage;
use settings::{
    load_settings, main_bg, overlay_bg, save_settings, set_look, settings_bg, start_html, theme_js,
    themed, valid_hex, valid_icon_layout, wallpaper_path, wallpaper_server, win_theme, Settings,
};

mod url_utils;
use url_utils::{is_start_url, is_web, to_url, HOME};
mod tab;
use tab::Tab;
mod webview;
mod progress;
mod fonts;
use webview::{new_tab, restore_tab};
mod passwords;
mod vault;
use passwords::{pw_handle, pw_overlay_json, pw_push, Pw, PwHandleContext, PwWin};
use storage::{
    data_dir, data_file, downloads_dir, downloads_json, load, save, save_downloads, Download, Mark,
};

// Лог в %TEMP%\wist.log: при windows_subsystem = "windows" eprintln! никто не видит.
pub(crate) fn log_line(msg: &str) {
    if !cfg!(debug_assertions) && std::env::var_os("WIST_LOG").is_none() {
        return;
    }
    use std::io::Write;
    // в debug-сборке есть консоль: сообщения видны прямо в терминале при cargo run
    eprintln!("[wist] {msg}");
    let p = std::env::temp_dir().join("wist.log");
    match std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&p)
    {
        Ok(mut f) => {
            let _ = writeln!(f, "{msg}");
        }
        Err(e) => eprintln!(
            "[wist] не открыть лог {:?}: {e} (код {:?})",
            p,
            e.raw_os_error()
        ),
    }
}
#[macro_export]
macro_rules! elog {
    ($($a:tt)*) => { $crate::log_line(&format!($($a)*)) };
}

pub(crate) const LEFT_W: f64 = 48.0;
pub(crate) const RIGHT_W: f64 = 48.0;
pub(crate) const TOP_H: f64 = 52.0;
const GAP: f64 = 0.0;
const CLOSED_LIMIT: usize = 20;
const DOWNLOAD_HISTORY_LIMIT: usize = 100;

pub(crate) const TAB_HOTKEYS: &[&str] = &[
    "reopen",
    "new",
    "close-active",
    "reload",
    "focus-url",
    "next-tab",
    "prev-tab",
    "back",
    "forward",
    "close-overlay",
];

// --- экономия ОЗУ ---
const OVERLAY_IDLE: Duration = Duration::from_secs(300); // оверлей без дела живёт столько, потом убивается
const SWEEP_EVERY: Duration = Duration::from_secs(60); // чаще освобождаем память от давно неактивных вкладок
const PROBE_TIMEOUT: Duration = Duration::from_secs(15); // если страница не ответила на проверку — не ждём вечно
const HIST_SAVE_DELAY: Duration = Duration::from_millis(2000);
// --- менеджер паролей ---
const VAULT_IDLE: Duration = Duration::from_secs(5 * 60); // столько хранилище остаётся открытым без обращений
pub(crate) const PW_W: f64 = 330.0;
// true, если на странице что-то играет (video/audio без паузы или mediaSession=playing)
const MEDIA_PROBE_JS: &str = "(()=>{try{if([...document.querySelectorAll('video,audio')].some(m=>!m.paused&&!m.ended))return true;return !!(navigator.mediaSession&&navigator.mediaSession.playbackState==='playing')}catch(e){return false}})()";

const UI: &str = include_str!("pages/ui.html");
const SETTINGS: &str = include_str!("pages/settings.html");
const DOWNLOADS: &str = include_str!("pages/downloads.html");

pub(crate) enum Cmd {
    Ui(String),
    Loaded(u32, String),
    Title(u32, String),
    NewTab(String),
    Download(String, PathBuf),
    Downloaded(String, bool),
}

fn download_file_is_ready(path: &PathBuf) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if meta.len() == 0 {
        return false;
    }
    if meta
        .modified()
        .ok()
        .and_then(|t| t.elapsed().ok())
        .is_none_or(|age| age < Duration::from_secs(5))
    {
        return false;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(path)
            .is_ok()
    }
    #[cfg(not(windows))]
    {
        true
    }
}

// ---------- мини-приложения (Spotify, Яндекс Музыка) ----------
const MINI_H: f64 = 620.0;
pub(crate) const MU_W: f64 = 280.0;

struct MiniDef {
    id: &'static str,
    name: &'static str,
    url: &'static str,
    w: f64,    // ширина окна, px
    zoom: f64, // масштаб страницы: у сайтов десктопная вёрстка с минимальной шириной, её надо уменьшать
}

const MINIS: &[MiniDef] = &[
    MiniDef {
        id: "spotify",
        name: "Spotify",
        url: "https://open.spotify.com",
        w: 560.0,
        zoom: 0.7,
    },
    MiniDef {
        id: "yandex",
        name: "Яндекс Музыка",
        url: "https://music.yandex.ru",
        w: 480.0,
        zoom: 0.8,
    },
];

// Скрипт, который живёт внутри страницы мини-приложения: читает трек из Media Session,
// перехватывает её обработчики (play/pause/next/prev) и умеет менять громкость.
const MINI_JS: &str = include_str!("scripts/mini-app.js");

#[derive(Default, Clone, PartialEq)]
struct MiniState {
    playing: bool,
    title: String,
    artist: String,
}

// webview объявлен раньше окна, чтобы уничтожаться первым
struct MiniWin {
    view: WebView,
    window: Window,
}

struct Mini {
    def: &'static MiniDef,
    win: Option<MiniWin>, // None = ещё не открывали (или выгрузили): ничего не стоит по памяти
    st: MiniState,
    visible: bool,
}

fn earlier(a: Option<Instant>, b: Instant) -> Option<Instant> {
    Some(a.map_or(b, |x| x.min(b)))
}

// ---------- настройки ----------
struct ThemeContext<'a> {
    settings: &'a Settings,
    window: &'a Window,
    ui: &'a WebView,
    overlay: Option<&'a Overlay>,
    settings_win: Option<&'a SettingsWin>,
    pw_win: Option<&'a PwWin>,
    downloads_win: Option<&'a DownloadsWin>,
    tabs: &'a [Tab],
}

fn apply_theme(context: ThemeContext<'_>) {
    let ThemeContext {
        settings: s,
        window,
        ui,
        overlay,
        settings_win,
        pw_win,
        downloads_win,
        tabs,
    } = context;
    let js = theme_js(s);
    window.set_theme(Some(win_theme(s)));
    window.set_background_color(Some(main_bg(s)));
    let _ = ui.set_background_color(main_bg(s));
    let _ = ui.evaluate_script(&js);
    if let Some(o) = overlay {
        let _ = o.view.set_background_color(overlay_bg(s));
        let _ = o.view.evaluate_script(&js);
    }
    if let Some(w) = settings_win {
        w.window.set_theme(Some(win_theme(s)));
        w.window.set_background_color(Some(settings_bg(s)));
        let _ = w.view.set_background_color(settings_bg(s));
        let _ = w.view.evaluate_script(&js);
    }
    if let Some(w) = pw_win {
        w.window.set_theme(Some(win_theme(s)));
        w.window.set_background_color(Some(settings_bg(s)));
        let _ = w.view.set_background_color(settings_bg(s));
        let _ = w.view.evaluate_script(&js);
    }
    if let Some(w) = downloads_win {
        w.window.set_theme(Some(win_theme(s)));
        w.window.set_background_color(Some(settings_bg(s)));
        let _ = w.view.set_background_color(settings_bg(s));
        let _ = w.view.evaluate_script(&js);
    }
    // только стартовые страницы — в чужие сайты ничего не инжектим
    for t in tabs {
        if t.url == HOME || t.url.starts_with("about:") || t.url.is_empty() {
            t.eval(&js);
        }
    }
}

struct Layout {
    page: Rect,
}

// Всплывашка (история / меню закладок) — ЛЕНИВЫЙ webview. Создаётся, когда мышь наводится
// на кнопку меню/закладок/журнала (до клика успевает подняться), создаётся после вкладок
// (значит рисуется поверх них), а после OVERLAY_IDLE простоя уничтожается.
// Новая/восстановленная вкладка тоже просто сбрасывает его (None): иначе он остался бы под ней.
fn close_music_overlay_if_idle(
    minis: &[Mini],
    overlay: &mut Option<Overlay>,
    music_out_at: &mut Option<Instant>,
    proxy: &EventLoopProxy<Cmd>,
) {
    if minis.iter().any(|mini| mini.win.is_some() && !mini.st.title.is_empty()) {
        return;
    }
    *music_out_at = None;
    if let Some(current) = overlay.as_mut() {
        if current.kind == "music" && !current.closing {
            begin_close_overlay(current, proxy);
        }
    }
}

fn pick_source<'a>(minis: &'a [Mini], pref: Option<&str>) -> Option<&'a Mini> {
    let has = |m: &&Mini| m.win.is_some() && !m.st.title.is_empty();
    minis
        .iter()
        .filter(has)
        .find(|m| Some(m.def.id) == pref)
        .or_else(|| minis.iter().filter(has).find(|m| m.st.playing))
        .or_else(|| minis.iter().find(has))
}

// Прячет все окна мини-приложений (сами страницы живут дальше — музыка не прерывается)
fn hide_minis(minis: &mut [Mini]) -> bool {
    let mut any = false;
    for m in minis.iter_mut() {
        if m.visible {
            m.visible = false;
            any = true;
            if let Some(w) = &m.win {
                w.window.set_visible(false);
            }
        }
    }
    any
}

// Ставит окно мини-приложения под верхнюю панель, у правого края
fn place_mini(main: &Window, mini: &Window, w: f64, s: &Settings) {
    let k = main.scale_factor();
    let sz = main.inner_size();
    let wh = sz.height as f64 / k;
    let (_, right_w, top_h) = panel_metrics(s);
    let h = (wh - top_h - 20.0).clamp(240.0, MINI_H);
    mini.set_inner_size(tao::dpi::LogicalSize::new(w, h));
    if let Ok(p) = main.inner_position() {
        let x = p.x as f64 + sz.width as f64 - (right_w + 8.0 + w) * k;
        let y = p.y as f64 + (top_h + 6.0) * k;
        mini.set_outer_position(tao::dpi::PhysicalPosition::new(
            x.round() as i32,
            y.round() as i32,
        ));
    }
}

// Окно мини-приложения: безрамочное, «принадлежит» главному окну (всегда поверх него, без кнопки в панели задач).
// Отдельное окно, а не вложенный webview: вкладки, созданные позже, не перекроют его, а сам плеер не пересоздаётся.
fn create_mini(
    target: &EventLoopWindowTarget<Cmd>,
    owner: &Window,
    proxy: &EventLoopProxy<Cmd>,
    def: &'static MiniDef,
    s: &Settings,
    ctx: &mut WebContext,
) -> MiniWin {
    let builder = WindowBuilder::new()
        .with_title(def.name)
        .with_inner_size(tao::dpi::LogicalSize::new(def.w, MINI_H))
        .with_resizable(false)
        .with_decorations(false)
        .with_visible(false)
        .with_theme(Some(win_theme(s)))
        .with_background_color(overlay_bg(s));
    #[cfg(windows)]
    let builder = builder
        .with_owner_window(owner.hwnd())
        .with_skip_taskbar(true)
        .with_undecorated_shadow(true);
    #[cfg(not(windows))]
    let builder = {
        let _ = owner;
        builder.with_always_on_top(true)
    };
    let window = builder
        .build(target)
        .expect("не создалось окно мини-приложения");

    let id = def.id;
    let (p_ipc, p_new) = (proxy.clone(), proxy.clone());
    let view = WebViewBuilder::with_web_context(ctx)
        .with_background_color(overlay_bg(s))
        .with_url(def.url)
        .with_initialization_script(MINI_JS)
        // чужой сайт: пропускаем только два известных сообщения, всё остальное выбрасываем
        .with_ipc_handler(move |req: Request<String>| {
            let m = req.into_body();
            if let Some(rest) = m.strip_prefix("mini-state:") {
                let _ = p_ipc.send_event(Cmd::Ui(format!("mini-state:{id}:{rest}")));
            } else if m == "mini-hide" {
                let _ = p_ipc.send_event(Cmd::Ui(m));
            }
        })
        .with_new_window_req_handler(move |url| {
            let _ = p_new.send_event(Cmd::NewTab(url));
            false
        })
        .build(&window)
        .expect("не создался webview мини-приложения");
    let _ = view.zoom(def.zoom);
    MiniWin { view, window }
}

fn layout(window: &Window, extra_left: f64, extra_right: f64, settings: &Settings) -> Layout {
    let sz = window.inner_size();
    let k = window.scale_factor();
    let (w, h) = (sz.width as f64 / k, sz.height as f64 / k);
    let (left_w, right_w, top_h) = panel_metrics(settings);

    let page_x = left_w + extra_left + GAP;
    let page_y = top_h + GAP;
    let page_w = (w - left_w - right_w - extra_left - extra_right - GAP * 2.0).max(0.0);
    let page_h = (h - top_h - GAP * 2.0).max(0.0);

    Layout {
        page: Rect {
            position: LogicalPosition::new(page_x, page_y).into(),
            size: LogicalSize::new(page_w.max(1.0), page_h.max(1.0)).into(),
        },
    }
}

// Через сколько неактивную вкладку можно выгружать. None — никогда.
// Пока идёт «освободить память сейчас» (free_until), порог нулевой.
fn idle_limit(s: &Settings, free_until: Option<Instant>) -> Option<Duration> {
    if free_until.is_some_and(|t| Instant::now() < t) {
        return Some(Duration::ZERO);
    }
    (s.tab_idle > 0).then(|| Duration::from_secs(s.tab_idle as u64 * 60))
}

// Все данные (закладки, история, настройки, загрузки) лежат в %APPDATA%\Wist, рядом с vault.bin.
// Раньше они лежали в «Документы\Wist»: туда не пускает «Контролируемый доступ к папкам»,
// и всё молча уходило во временную папку.

fn open_path(path: &std::path::Path) {
    #[cfg(target_os = "windows")]
    {
        let windir = std::env::var_os("WINDIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
        let explorer = windir.join("explorer.exe");
        if let Err(e) = std::process::Command::new(&explorer).arg(path).spawn() {
            elog!(
                "open_path: failed to launch {:?} for {:?}: {e}",
                explorer,
                path
            );
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Err(e) = std::process::Command::new("open").arg(path).spawn() {
            elog!("open_path: failed for {:?}: {e}", path);
        }
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if let Err(e) = std::process::Command::new("xdg-open").arg(path).spawn() {
            elog!("open_path: failed for {:?}: {e}", path);
        }
    }
}

fn full_window_rect(window: &Window) -> Rect {
    let s = window.inner_size();
    let k = window.scale_factor();
    Rect {
        position: LogicalPosition::new(0.0, 0.0).into(),
        size: LogicalSize::new(
            (s.width as f64 / k).max(1.0),
            (s.height as f64 / k).max(1.0),
        )
        .into(),
    }
}

fn apply_bounds(
    window: &Window,
    ui: &WebView,
    tabs: &[Tab],
    extra_left: f64,
    extra_right: f64,
    settings: &Settings,
) {
    let l = layout(window, extra_left, extra_right, settings);
    let _ = ui.set_bounds(Rect {
        position: LogicalPosition::new(0.0, 0.0).into(),
        size: LogicalSize::new(
            window.inner_size().width as f64 / window.scale_factor(),
            window.inner_size().height as f64 / window.scale_factor(),
        )
        .into(),
    });
    for t in tabs {
        if let Some(v) = &t.view {
            let _ = v.set_bounds(l.page);
        }
    }
}

struct RenderContext<'a> {
    ui: &'a WebView,
    overlay: Option<&'a Overlay>,
    settings_view: Option<&'a WebView>,
    downloads_view: Option<&'a WebView>,
    tabs: &'a [Tab],
    active: u32,
    marks: &'a [Mark],
    history: &'a [Mark],
    downloads: &'a [Download],
    minis: &'a [Mini],
    music_src: Option<&'a str>,
    settings: &'a Settings,
    pw_json: &'a serde_json::Value,
}

fn render(context: RenderContext<'_>) {
    let RenderContext {
        ui,
        overlay,
        settings_view,
        downloads_view,
        tabs,
        active,
        marks,
        history,
        downloads,
        minis,
        music_src,
        settings,
        pw_json,
    } = context;
    let music = match pick_source(minis, music_src) {
        Some(m) => json!({
            "on": true, "playing": m.st.playing, "title": m.st.title, "artist": m.st.artist,
            "src": m.def.name, "vol": settings.music_vol,
        }),
        None => json!({ "on": false, "vol": settings.music_vol }),
    };
    let state = json!({
        "active": active,
        "pw": pw_json,
        "music": music,
        "minis": minis.iter().map(|m| json!({
            "id": m.def.id, "open": m.visible, "alive": m.win.is_some(), "playing": m.st.playing,
        })).collect::<Vec<_>>(),
        "overlay": overlay.filter(|o| !o.closing).map_or("", |o| o.kind),
        "settings": {
            "search": settings.search,
            "dl_dir": downloads_dir().display().to_string(),
            "history_limit": settings.history_limit,
            "font": crate::fonts::current(),
            "autohide": crate::overlay::autohide(),
            "presets": crate::settings::presets(settings),
            "theme": settings.theme,
            "accent": settings.accent,
            "ui_color": settings.ui_color,
            "grad_on": settings.grad_on,
            "grad_a": settings.grad_a,
            "grad_b": settings.grad_b,
            "grad_angle": settings.grad_angle,
            "grad_str": settings.grad_str,
            "tabs_pos": settings.tabs_pos,
            "marks_pos": settings.marks_pos,
            "icon_layout": settings.icon_layout,
            "icon_scale": settings.icon_scale,
            "icon_editing": settings.icon_editing,
            "show_logo": settings.show_logo,
            "show_clock": settings.show_clock,
            "show_date": settings.show_date,
            "show_search": settings.show_search,
            "wallpaper": settings.wallpaper,
            "data_dir": settings.data_dir,
            "tab_idle": settings.tab_idle,
            "mem_saver": settings.mem_saver,
            "tabs_loaded": tabs.iter().filter(|t| t.view.is_some()).count(),
            "tabs_total": tabs.len(),
        },
        "zoom": (tabs.iter().find(|t| t.id == active).map_or(1.0, |t| t.zoom) * 100.0).round(),
        "url": tabs.iter().find(|t| t.id == active && is_web(&t.url)).map_or("", |t| t.url.as_str()),
        "tabs": tabs.iter().map(|t| json!({
            "id": t.id,
            "title": t.title,
            "url": t.url,
            "sleep": t.view.is_none(),
        })).collect::<Vec<_>>(),
        "marks": marks.iter().map(|m| json!({"title": m.title, "url": m.url})).collect::<Vec<_>>(),
        "history": if overlay.is_some_and(|o| o.kind == "history" && !o.closing) {
            history.iter().rev().take(40).map(|m| json!({"url": m.url, "title": m.title})).collect::<Vec<_>>()
        } else {
            Vec::new()
        },
        "downloads": downloads_json(downloads, 30),
    });
    let _ = ui.evaluate_script(&format!("render({state})"));
    if let Some(o) = overlay.filter(|o| !o.kind.is_empty()) {
        let _ = o.view.evaluate_script(&format!("render({state})"));
    }
    if let Some(v) = settings_view {
        let _ = v.evaluate_script(&format!("render({state})"));
    }
    if let Some(v) = downloads_view {
        let mut st = state.clone();
        st["downloads"] = downloads_json(downloads, 100);
        let _ = v.evaluate_script(&format!("render({st})"));
    }
}

// ================= менеджер паролей =================

// Отдельное окно настроек (как страница настроек в Zen)
struct SettingsWin {
    view: WebView, // объявлен раньше окна, чтобы уничтожаться первым
    window: Window,
}

fn open_settings_window(
    target: &EventLoopWindowTarget<Cmd>,
    proxy: &EventLoopProxy<Cmd>,
    s: &Settings,
    ctx: &mut WebContext,
) -> SettingsWin {
    let builder = WindowBuilder::new()
        .with_title("Настройки — Wist")
        .with_inner_size(tao::dpi::LogicalSize::new(880.0, 620.0))
        .with_min_inner_size(tao::dpi::LogicalSize::new(660.0, 420.0))
        .with_theme(Some(win_theme(s)))
        .with_decorations(false) // рамку рисует сама страница, как в главном окне
        .with_background_color(settings_bg(s));
    #[cfg(windows)]
    let builder = builder
        .with_window_icon(app_icon())
        .with_taskbar_icon(app_icon())
        .with_undecorated_shadow(true);
    let window = builder.build(target).expect("не создалось окно настроек");
    let p = proxy.clone();
    let view = WebViewBuilder::with_web_context(ctx)
        .with_background_color(settings_bg(s))
        .with_html(themed(SETTINGS, s).replace("__VERSION__", env!("CARGO_PKG_VERSION")))
        .with_ipc_handler(move |req: Request<String>| {
            let _ = p.send_event(Cmd::Ui(req.into_body()));
        })
        .build(&window)
        .expect("не создался webview настроек");
    SettingsWin { view, window }
}

// Отдельное окно «Недавние загрузки» (как окно загрузок в Firefox)
struct DownloadsWin {
    view: WebView, // объявлен раньше окна, чтобы уничтожаться первым
    window: Window,
}

fn open_downloads_window(
    target: &EventLoopWindowTarget<Cmd>,
    proxy: &EventLoopProxy<Cmd>,
    s: &Settings,
    ctx: &mut WebContext,
) -> DownloadsWin {
    let builder = WindowBuilder::new()
        .with_title("Загрузки — Wist")
        .with_inner_size(tao::dpi::LogicalSize::new(760.0, 560.0))
        .with_min_inner_size(tao::dpi::LogicalSize::new(480.0, 320.0))
        .with_theme(Some(win_theme(s)))
        .with_decorations(false) // рамку рисует сама страница, как в настройках и паролях
        .with_background_color(settings_bg(s));
    #[cfg(windows)]
    let builder = builder
        .with_window_icon(app_icon())
        .with_taskbar_icon(app_icon())
        .with_undecorated_shadow(true);
    let window = builder.build(target).expect("не создалось окно загрузок");
    let p = proxy.clone();
    let view = WebViewBuilder::with_web_context(ctx)
        .with_background_color(settings_bg(s))
        .with_html(themed(DOWNLOADS, s))
        .with_ipc_handler(move |req: Request<String>| {
            let _ = p.send_event(Cmd::Ui(req.into_body()));
        })
        .build(&window)
        .expect("не создался webview загрузок");
    DownloadsWin { view, window }
}

// Иконка берётся из ресурсов exe (их вшивает build.rs, ресурс №1)
#[cfg(windows)]
pub(crate) fn app_icon() -> Option<tao::window::Icon> {
    tao::window::Icon::from_resource(1, None).ok()
}

fn main() {
    // Один контекст на все webview: общий профиль/окружение WebView2 — меньше процессов и памяти.
    // None = стандартная папка профиля (куки и логины сохраняются как раньше).
    elog!(
        "main: старт, exe={:?}, temp={:?}",
        std::env::current_exe().ok(),
        std::env::temp_dir()
    );
    let wv_profile = dirs::data_local_dir().map(|d| d.join("Wist").join("WebView2"));
    let mut web_ctx = WebContext::new(wv_profile);
    let event_loop = EventLoopBuilder::<Cmd>::with_user_event().build();
    let proxy = event_loop.create_proxy();

    let mut settings = load_settings();
    elog!(
        "=== старт (сборка: data-appdata-v3) ===\nexe: {:?}\nданные: {:?}\nзагрузки: {:?}",
        std::env::current_exe().ok(),
        data_dir(),
        downloads_dir()
    );
    // Папка загрузок зашита в аргументы WebView2 (--download-default-directory),
    // поэтому файл не зависит ни от старых настроек, ни от выбранной вкладки.
    // %USERPROFILE% в аргументах никто не раскрывает, поэтому подставляем настоящий путь.
    // Аргументы Chromium разделяются пробелом: запятая склеивала их в один мусорный ключ.
    let mut args = format!(
        "--download-default-directory=\"{}\" \
         --renderer-process-limit=4 \
         --js-flags=--max-old-space-size=256 \
         --disk-cache-size=104857600 \
         --disable-background-networking \
         --disable-component-update \
         --disable-sync \
         --process-per-site \
         --disable-gpu-shader-disk-cache",
        downloads_dir().display()
    );
    if settings.mem_saver {
        // Дописывается WebView2 к аргументам из wry. Список --disable-features повторяет умолчания wry,
        // потому что при повторе ключа Chromium берёт только последнее значение.
        args.push_str(" --disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection,SpareRendererForSitePerProcess");
    }
    std::env::set_var("WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS", args);

    let builder = WindowBuilder::new()
        .with_title("Wist")
        .with_inner_size(tao::dpi::LogicalSize::new(1280.0, 820.0))
        .with_theme(Some(win_theme(&settings)))
        .with_decorations(false)
        .with_background_color(main_bg(&settings));
    #[cfg(windows)]
    let builder = builder
        .with_window_icon(app_icon())
        .with_taskbar_icon(app_icon())
        .with_undecorated_shadow(true);
    let window = builder.build(&event_loop).expect("не создалось окно");

    let l = layout(&window, 0.0, 0.0, &settings);

    let ui_proxy = proxy.clone();
    let ui_ready_proxy = proxy.clone();
    let ui = WebViewBuilder::with_web_context(&mut web_ctx)
        .with_bounds(Rect {
            position: LogicalPosition::new(0.0, 0.0).into(),
            size: LogicalSize::new(
                window.inner_size().width as f64 / window.scale_factor(),
                window.inner_size().height as f64 / window.scale_factor(),
            )
            .into(),
        })
        .with_background_color(main_bg(&settings))
        .with_html(
            themed(UI, &settings)
                .replace("__WIST_VERSION__", env!("CARGO_PKG_VERSION"))
                .replace(
                    "__WIST_UPDATE_DEMO__",
                    if std::env::var_os("WIST_UPDATE_DEMO").is_some() {
                        "true"
                    } else {
                        "false"
                    },
                ),
        )
        .with_on_page_load_handler(move |event, _| {
            if matches!(event, PageLoadEvent::Finished) {
                let _ = ui_ready_proxy.send_event(Cmd::Ui("ready".into()));
            }
        })
        .with_ipc_handler(move |req: Request<String>| {
            let _ = ui_proxy.send_event(Cmd::Ui(req.into_body()));
        })
        .build_as_child(&window)
        .expect("не создался интерфейс");

    let mut tabs = vec![new_tab(
        &window,
        &proxy,
        0,
        HOME,
        l.page,
        &start_html(&settings),
        &mut web_ctx,
    )];
    let mut active = 0u32;
    let mut next_id = 1u32;
    let mut marks = load("bookmarks.txt");
    let mut history = load("history.txt");
    let _ = std::fs::remove_file(data_file("downloads.json"));
    let mut downloads: Vec<Download> = Vec::new();
    let mut closed: Vec<Mark> = Vec::new();
    let mut ui_loaded = false;
    let mut extra_left: f64 = 0.0;
    let mut extra_right: f64 = 0.0;
    let mut overlay: Option<Overlay> = None;
    let mut overlay_seq: u32 = 0;
    let mut settings_win: Option<SettingsWin> = None;
    let mut downloads_win: Option<DownloadsWin> = None;
    let mut hist_dirty: Option<Instant> = None;
    let mut dl_dirty: Option<Instant> = None; // история пишется на диск не чаще раза в 2 с
    let mut vis_key: (u32, usize) = (u32::MAX, 0);
    let mut fullscreen_tab: Option<u32> = None;
    let mut last_active_id: u32 = 0;
    let mut pw = Pw::new();
    let mut minis: Vec<Mini> = MINIS
        .iter()
        .map(|d| Mini {
            def: d,
            win: None,
            st: MiniState::default(),
            visible: false,
        })
        .collect();
    let mut music_src: Option<&'static str> = None; // какое мини-приложение играло последним
    let mut music_out_at: Option<Instant> = None; // когда закрыть всплывашку музыки, если мышь ушла
    let mut next_sweep: Instant = Instant::now() + SWEEP_EVERY;
    let mut next_download_poll: Instant = Instant::now() + Duration::from_secs(2);
    let mut free_until: Option<Instant> = None; // «освободить память сейчас»: до этого момента порог простоя = 0

    event_loop.run(move |event, target, control_flow| {
        *control_flow = ControlFlow::Wait;

        match event {
            Event::UserEvent(cmd) => {
                let mut open_tab: Option<String> = None;
                let mut skip_render = false;
                let mut theme_changed = false;

                match cmd {
                    Cmd::Loaded(id, url) => {
                        if let Some(t) = tabs.iter_mut().find(|t| t.id == id && t.view.is_some()) {
                            t.url = url.clone();
                            // после восстановления из выгрузки страницу в историю второй раз не пишем
                            let restoring = std::mem::take(&mut t.restoring);
                            if is_web(&url) && !restoring {
                                let clean_title = if t.title.is_empty() || t.title == "Новая вкладка" {
                                    url.clone()
                                } else {
                                    t.title.clone()
                                };
                                if history.last().is_none_or(|m| m.url != url) {
                                    history.push(Mark {
                                        url: url.clone(),
                                        title: clean_title,
                                    });
                                } else if let Some(last) = history.last_mut() {
                                    last.title = clean_title;
                                }
                                if history.len() > settings.history_limit {
                                    let excess = history.len() - settings.history_limit;
                                    history.drain(0..excess);
                                }
                                hist_dirty.get_or_insert_with(Instant::now);
                            }
                        }
                    }
                    Cmd::Title(id, title) => {
                        if let Some(t) = tabs.iter_mut().find(|t| t.id == id && t.view.is_some()) {
                            let new_title = title.replace(['\t', '\n', '\r'], " ");
                            if t.title == new_title {
                                // сайты любят дёргать title — зря не перерисовываем
                                skip_render = true;
                            } else {
                                t.title = new_title;
                                if is_web(&t.url) {
                                    if let Some(m) = history.iter_mut().rev().find(|m| m.url == t.url) {
                                        m.title = t.title.clone();
                                        hist_dirty.get_or_insert_with(Instant::now);
                                    }
                                }
                            }
                        }
                    }
                    Cmd::NewTab(url) => {
                        if !url.is_empty() && url != "about:blank" {
                            open_tab = Some(url);
                        }
                    }
                    Cmd::Download(url, path) => {
                        // Путь уже выбран в обработчике старта загрузки (download_target): берём его как есть.
                        // Повторный вызов download_target мог выдать «имя (1)», если файл уже появился на диске.
                        downloads.push(Download {
                            url,
                            path,
                            status: "качается".into(),
                        });
                        while downloads.len() > DOWNLOAD_HISTORY_LIMIT {
                            downloads.remove(0);
                        }
                        dl_dirty.get_or_insert_with(Instant::now);
                    }
                    Cmd::Downloaded(url, ok) => {
                        if let Some(d) = downloads.iter_mut().rev().find(|d| d.url == url) {
                            d.status = if ok { "готово".into() } else { "ошибка".into() };
                        }
                        dl_dirty.get_or_insert_with(Instant::now);
                    }
                    Cmd::Ui(msg) => {
                        let msg = msg.strip_prefix("hotkey:").unwrap_or(&msg).to_string();
                        let (name, arg) = msg.split_once(':').unwrap_or((msg.as_str(), ""));
                        let num: Option<usize> = arg.parse().ok();
                        let current = tabs.iter().position(|t| t.id == active).unwrap_or(0);

                        match name {
                            "ready" => {
                                ui_loaded = true;
                            }
                            "icon-edit-done" => {
                                settings.icon_editing = false;
                                save_settings(&settings);
                                for tab in tabs.iter() { if is_start_url(&tab.url) { tab.eval(r#"document.body.classList.remove('icon-editing')"#); } }
                            }
                            "icon-edit-cancel" => {
                                if valid_icon_layout(arg) { settings.icon_layout = arg.to_string(); }
                                settings.icon_editing = false;
                                save_settings(&settings);
                                for tab in tabs.iter() { if is_start_url(&tab.url) { tab.eval(r#"document.body.classList.remove('icon-editing')"#); } }
                            }
                            "update-available" => {
                                let _ = ui.evaluate_script("bmMoreBtn.classList.add('update-available')");
                                skip_render = true;
                            }
                            "check-updates" => {
                                let _ = ui.evaluate_script("checkWistUpdate(true)");
                                skip_render = true;
                            }
                            "fs" => {
                                if let Some((tab_id, state)) = arg.split_once(':') {
                                    if let Ok(tab_id) = tab_id.parse::<u32>() {
                                        if tab_id == active && state == "1" {
                                            fullscreen_tab = Some(tab_id);
                                            window.set_fullscreen(Some(Fullscreen::Borderless(window.current_monitor())));
                                            hide_overlay(&mut overlay);
                                            hide_minis(&mut minis);
                                            let _ = ui.set_visible(false);
                                            if let Some(t) = tabs.iter().find(|t| t.id == tab_id) {
                                                if let Some(v) = &t.view { let _ = v.set_bounds(full_window_rect(&window)); }
                                            }
                                        } else if state == "0" && fullscreen_tab == Some(tab_id) {
                                            fullscreen_tab = None;
                                            window.set_fullscreen(None);
                                            let _ = ui.set_visible(true);
                                            apply_bounds(&window, &ui, &tabs, extra_left, extra_right, &settings);
                                            if let Some(o) = overlay.as_ref().filter(|o| !o.kind.is_empty()) { let _ = o.view.set_bounds(overlay_rect(&window, o.kind, o.h, &settings)); }
                                            for m in minis.iter().filter(|m| m.visible) { if let Some(w) = &m.win { place_mini(&window, &w.window, m.def.w, &settings); } }
                                        }
                                    }
                                }
                                skip_render = true;
                            }
                            "overlay-ready" => {
                                if let Some(o) = overlay.as_ref() {
                                    if o.kind.is_empty() {
                                        skip_render = true;
                                    } else {
                                        // открыли, пока страница ещё грузилась — повторяем настройку вида
                                        let _ = o.view.evaluate_script(&format!("setKind('{}')", o.kind));
                                    }
                                }
                            }
                            "inset-left" => {
                                extra_left = arg.parse::<f64>().unwrap_or(0.0).max(0.0);
                                apply_bounds(&window, &ui, &tabs, extra_left, extra_right, &settings);
                            }
                            "inset-right" => {
                                extra_right = arg.parse::<f64>().unwrap_or(0.0).max(0.0);
                                apply_bounds(&window, &ui, &tabs, extra_left, extra_right, &settings);
                            }

                            "overlay" => {
                                let kind: &'static str = match arg {
                                    "history" => "history",
                                    "bookmark" => "bookmark",
                                    "pw" => {
                                        pw.mode = "fill";
                                        pw.err = false;
                                        pw.used = Instant::now();
                                        "pw"
                                    }
                                    "pwsave" => {
                                        pw.mode = "save";
                                        pw.err = false;
                                        "pw"
                                    }
                                    _ => "bookmarks",
                                };
                                hide_minis(&mut minis);
                                music_out_at = None;
                                let same = overlay.as_ref().is_some_and(|o| o.kind == kind && !o.closing);
                                if same {
                                    if let Some(o) = overlay.as_mut() {
                                        begin_close_overlay(o, &proxy);
                                    }
                                } else {
                                    if overlay.is_none() {
                                        overlay = Some(create_overlay(&window, &proxy, &settings, &mut web_ctx));
                                    }
                                    overlay_seq += 1;
                                    if let Some(o) = overlay.as_mut() {
                                        o.id = overlay_seq;
                                        o.last_used = Instant::now();
                                        o.kind = kind;
                                        o.closing = false;
                                        o.shown = false;
                                        let _ = o.view.set_visible(false);
                                        o.h = clamp_overlay_h(&window, kind, if kind == "history" { 420.0 } else { 480.0 }, &settings);
                                        let _ = o.view.set_bounds(overlay_rect(&window, kind, o.h, &settings));
                                        let _ = o.view.evaluate_script(&format!("setKind('{kind}')"));
                                    }
                                }
                            }
                            // ---- мини-приложения ----
                            "mini" => {
                                hide_overlay(&mut overlay);
                                music_out_at = None;
                                if let Some(i) = minis.iter().position(|m| m.def.id == arg) {
                                    let was_open = minis[i].visible;
                                    hide_minis(&mut minis);
                                    if !was_open {
                                        if minis[i].win.is_none() {
                                            let def = minis[i].def;
                                            minis[i].win = Some(create_mini(target, &window, &proxy, def, &settings, &mut web_ctx));
                                        }
                                        if let Some(w) = &minis[i].win {
                                            place_mini(&window, &w.window, minis[i].def.w, &settings);
                                            w.window.set_visible(true);
                                            w.window.set_focus();
                                        }
                                        minis[i].visible = true;
                                    }
                                }
                            }
                            "mini-kill" => {
                                if let Some(m) = minis.iter_mut().find(|m| m.def.id == arg) {
                                    m.visible = false;
                                    m.win = None; // страница уничтожается — музыка останавливается
                                    m.st = MiniState::default();
                                }
                                if music_src == Some(arg) {
                                    music_src = None;
                                }
                                close_music_overlay_if_idle(&minis, &mut overlay, &mut music_out_at, &proxy);
                            }
                            "mini-state" => {
                                // arg = "<id>:<json>"; id подставил Rust, а не страница
                                let mut changed = false;
                                if let Some((mid, js)) = arg.split_once(':') {
                                    let parsed = serde_json::from_str::<serde_json::Value>(js).ok();
                                    if let (Some(m), Some(v)) = (minis.iter_mut().find(|m| m.def.id == mid), parsed) {
                                        let clip = |k: &str| v[k].as_str().unwrap_or("").chars().take(200).collect::<String>();
                                        let new = MiniState {
                                            playing: v["p"].as_bool().unwrap_or(false),
                                            title: clip("t"),
                                            artist: clip("a"),
                                        };
                                        // страница ещё не знает нашу громкость (только что загрузилась) — отдаём
                                        if !v["vs"].as_bool().unwrap_or(false) {
                                            if let Some(w) = &m.win {
                                                let _ = w.view.evaluate_script(&format!(
                                                    "window.__wist&&__wist.vol({})",
                                                    settings.music_vol as f64 / 100.0
                                                ));
                                            }
                                        }
                                        if new.playing && !m.st.playing {
                                            music_src = Some(m.def.id);
                                        }
                                        changed = m.st != new;
                                        m.st = new;
                                    }
                                }
                                close_music_overlay_if_idle(&minis, &mut overlay, &mut music_out_at, &proxy);
                                skip_render = !changed;
                            }
                            "dl-progress" => { dl_dirty.get_or_insert_with(Instant::now); }
                            "music-anchor" => crate::overlay::set_music_anchor(arg),
                            "music-toggle" | "music-next" | "music-prev" => {
                                skip_render = true;
                                let cmd = match name {
                                    "music-toggle" => "toggle",
                                    "music-next" => "next",
                                    _ => "prev",
                                };
                                if let Some(w) = pick_source(&minis, music_src).and_then(|m| m.win.as_ref()) {
                                    let _ = w.view.evaluate_script(&format!("window.__wist&&__wist.cmd('{cmd}')"));
                                }
                            }
                            // громкость: "music-vol-live" — пока тянут ползунок (без записи на диск), "music-vol" — итог
                            "music-vol" | "music-vol-live" => {
                                skip_render = true;
                                if let Ok(n) = arg.parse::<u8>() {
                                    settings.music_vol = n.min(100);
                                    for m in minis.iter() {
                                        if let Some(w) = &m.win {
                                            let _ = w.view.evaluate_script(&format!(
                                                "window.__wist&&__wist.vol({})",
                                                settings.music_vol as f64 / 100.0
                                            ));
                                        }
                                    }
                                    if name == "music-vol" {
                                        save_settings(&settings);
                                    }
                                }
                            }
                            // наведение на значок музыки (из панели) или на саму всплывашку
                            "music-in" => {
                                skip_render = true;
                                music_out_at = None;
                                let free = overlay.as_ref().is_none_or(|o| o.kind.is_empty() && !o.closing);
                                if free
                                    && pick_source(&minis, music_src).is_some()
                                    && !minis.iter().any(|m| m.visible)
                                {
                                    open_overlay("music", &mut overlay, &mut overlay_seq, &window, &proxy, &settings, &mut web_ctx);
                                    skip_render = false;
                                }
                            }
                            "music-out" => {
                                skip_render = true;
                                music_out_at = Some(Instant::now() + Duration::from_millis(350));
                            }
                            "overlay-warm" => {
                                // мышь над кнопкой меню/закладок/журнала: поднимаем окно заранее
                                skip_render = true;
                                if overlay.is_none() {
                                    overlay = Some(create_overlay(&window, &proxy, &settings, &mut web_ctx));
                                }
                                if let Some(o) = overlay.as_mut() {
                                    o.last_used = Instant::now();
                                }
                            }
                            "close-overlay" | "mini-hide" => {
                                let hid = hide_minis(&mut minis);
                                match overlay.as_mut() {
                                    Some(o) if !o.closing && !o.kind.is_empty() => begin_close_overlay(o, &proxy),
                                    // клики по страницам шлют это постоянно — не перерисовываем зря
                                    _ => skip_render = !hid,
                                }
                            }
                            "overlay-drop" => {
                                let stale = overlay.as_ref().is_none_or(|o| Some(o.id as usize) != num || !o.closing);
                                if !stale {
                                    // закрыли подсказку «сохранить пароль» крестиком/кликом мимо — забываем введённое
                                    let was_pw_save = pw.mode == "save" && overlay.as_ref().is_some_and(|o| o.kind == "pw");
                                    if was_pw_save && pw.pending.as_ref().is_some_and(|p| !p.confirmed) {
                                        pw.pending = None;
                                    }
                                    pw.err = false;
                                    hide_overlay(&mut overlay);
                                }
                            }
                            "overlay-h" => {
                                skip_render = true;
                                if let (Some(o), Some(h)) = (overlay.as_mut().filter(|o| !o.kind.is_empty()), arg.parse::<f64>().ok()) {
                                    o.h = clamp_overlay_h(&window, o.kind, h, &settings);
                                    let _ = o.view.set_bounds(overlay_rect(&window, o.kind, o.h, &settings));
                                }
                            }
                            "overlay-show" => {
                                skip_render = true;
                                if let Some(o) = overlay.as_mut() {
                                    if !o.shown && !o.closing && !o.kind.is_empty() {
                                        o.shown = true;
                                        let _ = o.view.set_visible(true);
                                        let _ = o.view.focus();
                                        let _ = o.view.evaluate_script(
                                            "document.body.classList.add('go');window.onShown&&window.onShown()",
                                        );
                                    }
                                }
                            }
                            // "живой" предпросмотр при перетаскивании ползунков: применяем, но не пишем на диск
                            "live" => {
                                if let Some((key, val)) = arg.split_once(':') {
                                    if set_look(&mut settings, key, val) {
                                        let js = theme_js(&settings);
                                        window.set_background_color(Some(main_bg(&settings)));
                                        let _ = ui.set_background_color(main_bg(&settings));
                                        let _ = ui.evaluate_script(&js);
                                        if let Some(sw) = &settings_win {
                                            let _ = sw.view.evaluate_script(&js);
                                        }
                                        if let Some(pw_win) = &pw.win {
                                            let _ = pw_win.view.evaluate_script(&js);
                                        }
                                        if let Some(dw) = &downloads_win {
                                            let _ = dw.view.evaluate_script(&js);
                                        }
                                    }
                                }
                            }
                            "wallpaper-save" => {
                                let mut parts = arg.splitn(5, ':');
                                let ext = parts.next().unwrap_or("");
                                let duration_ms = parts.next().and_then(|v| v.parse::<u32>().ok()).unwrap_or(u32::MAX);
                                let width = parts.next().and_then(|v| v.parse::<u32>().ok()).unwrap_or(0);
                                let height = parts.next().and_then(|v| v.parse::<u32>().ok()).unwrap_or(0);
                                let encoded = parts.next().unwrap_or("");
                                let is_still = ["png", "jpg", "jpeg", "webp"].contains(&ext);
                                let metadata_ok = duration_ms <= 30_000 && width > 0 && width <= if is_still { 8192 } else { 1920 } && height > 0 && height <= if is_still { 8192 } else { 1080 } && (is_still || width <= 1920 && height <= 1080);
                                if metadata_ok && ["gif", "mp4", "webm", "png", "jpg", "jpeg", "webp"].contains(&ext) {
                                    use base64::Engine as _;
                                    if let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(encoded) {
                                        let signature_ok = match ext {
                                            "gif" => bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a"),
                                            "mp4" => bytes.get(4..8).map(|x| x == b"ftyp").unwrap_or(false),
                                            "webm" => bytes.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]),
                                            "png" => bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]),
                                            "jpg" | "jpeg" => bytes.starts_with(&[0xFF, 0xD8, 0xFF]),
                                            "webp" => bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP",
                                            _ => false,
                                        };
                                        let gif_meta_ok = if is_still { true } else if ext == "gif" && bytes.len() >= 10 {
                                            let actual_w = u16::from_le_bytes([bytes[6], bytes[7]]) as u32;
                                            let actual_h = u16::from_le_bytes([bytes[8], bytes[9]]) as u32;
                                            let duration: u32 = bytes.windows(8).filter(|w| w[0] == 0x21 && w[1] == 0xF9 && w[2] == 4).map(|w| u16::from_le_bytes([w[4], w[5]]) as u32 * 10).sum();
                                            actual_w == width && actual_h == height && duration <= 30_000
                                        } else { true };
                                        if signature_ok && gif_meta_ok && !bytes.is_empty() && bytes.len() <= 25 * 1024 * 1024 {
                                            if let Some(dir) = data_dir().map(|d| d.join("wallpapers")) {
                                                if std::fs::create_dir_all(&dir).is_ok() {
                                                    let filename = format!("background.{ext}");
                                                    let path = dir.join(&filename);
                                                    if std::fs::write(&path, bytes).is_ok() {
                                                        if let Some(old) = wallpaper_path(&settings) {
                                                            if old != path { let _ = std::fs::remove_file(old); }
                                                        }
                                                        settings.wallpaper = filename;
                                                        save_settings(&settings);
                                                        let _ = wallpaper_server(Some(path));
                                                        for tab in tabs.iter() {
                                                            if tab.url == HOME { tab.load_html(&start_html(&settings)); }
                                                        }
                                                    }
                                                }
                                            }
                                        } else {
                                            elog!("wallpaper-save: rejected file signature or size");
                                        }
                                    }
                                } else {
                                    elog!("wallpaper-save: rejected metadata");
                                }
                            }
                            "wallpaper-clear" => {
                                if let Some(path) = wallpaper_path(&settings) { let _ = std::fs::remove_file(path); }
                                settings.wallpaper.clear();
                                let _ = wallpaper_server(None);
                                save_settings(&settings);
                                for tab in tabs.iter() {
                                    if tab.url == HOME { tab.load_html(&start_html(&settings)); }
                                }
                                skip_render = false;
                            }
                            "set" => {
                                if let Some((key, val)) = arg.split_once(':') {
                                    match key {
"autohide" => {
    crate::overlay::set_autohide(val == "1");
    apply_bounds(&window, &ui, &tabs, extra_left, extra_right, &settings);
}
"preset_new" => crate::settings::preset_new(&settings, val),
"preset_del" => crate::settings::preset_delete(val),
"preset_ren" => { if let Some((id, name)) = val.split_once(':') { crate::settings::preset_rename(id, name); } }
"preset_load" => {
    if let Ok(n @ 1..=5) = val.parse::<u8>() {
        if crate::settings::load_preset(&mut settings, n) {
            theme_changed = true;
            apply_bounds(&window, &ui, &tabs, extra_left, extra_right, &settings);
        }
    }
}
                                        k if set_look(&mut settings, k, val) => {
                                            theme_changed = true;
                                        }
                                        "search" if ["google", "ddg", "brave"].contains(&val) => {
                                            settings.search = val.to_string();
                                            for tab in tabs.iter() {
                                                if tab.url == HOME {
                                                    tab.load_html(&start_html(&settings));
                                                }
                                            }
                                        }
                                        "theme" if val == "dark" || val == "light" => {
                                            settings.theme = val.to_string();
                                            theme_changed = true;
                                        }
                                        "accent" if valid_hex(val) => {
                                            settings.accent = val.to_lowercase();
                                            theme_changed = true;
                                        }
                                        "tab_idle" => {
                                            if let Ok(n) = val.parse::<u32>() {
                                                settings.tab_idle = n.min(240);
                                            }
                                        }
                                        "mem_saver" if val == "0" || val == "1" => {
                                            settings.mem_saver = val == "1";
                                        }
                                        "tabs_pos" if val == "left" || val == "top" => {
                                            settings.tabs_pos = val.to_string();
                                            apply_bounds(&window, &ui, &tabs, extra_left, extra_right, &settings);
                                            if let Some(o) = overlay.as_ref().filter(|o| !o.kind.is_empty()) { let _ = o.view.set_bounds(overlay_rect(&window, o.kind, o.h, &settings)); }
                                            for m in minis.iter().filter(|m| m.visible) { if let Some(w) = &m.win { place_mini(&window, &w.window, m.def.w, &settings); } }
                                        }
                                        "icon_layout" if valid_icon_layout(val) => { settings.icon_layout = val.to_string(); }
                                        "icon_scale" => { if let Ok(n) = val.parse::<u8>() { settings.icon_scale = n.clamp(24, 42); } }
                                        "icon_editing" => {
                                            let enable = val == "1";
                                            if enable && !settings.icon_editing {
                                                let snapshot = settings.icon_layout.clone();
                                                for tab in tabs.iter() { if is_start_url(&tab.url) { tab.eval(&format!(r#"window.__wistLayoutOriginal = '{}'; document.body.classList.add('icon-editing')"#, snapshot)); } }
                                            } else if !enable {
                                                for tab in tabs.iter() { if is_start_url(&tab.url) { tab.eval(r#"document.body.classList.remove('icon-editing')"#); } }
                                            }
                                            settings.icon_editing = enable;
                                        }
                                        "marks_pos" if val == "right" || val == "top" => {
                                            settings.marks_pos = val.to_string();
                                            apply_bounds(&window, &ui, &tabs, extra_left, extra_right, &settings);
                                            if let Some(o) = overlay.as_ref().filter(|o| !o.kind.is_empty()) { let _ = o.view.set_bounds(overlay_rect(&window, o.kind, o.h, &settings)); }
                                            for m in minis.iter().filter(|m| m.visible) { if let Some(w) = &m.win { place_mini(&window, &w.window, m.def.w, &settings); } }
                                        }
                                        "show_logo" => {
                                            settings.show_logo = val == "1";
                                            theme_changed = true;
                                        }
                                        "font" => { crate::fonts::set(val); theme_changed = true; }
                                        "show_clock" => {
                                            settings.show_clock = val == "1";
                                            theme_changed = true;
                                        }
                                        "show_date" => {
                                            settings.show_date = val == "1";
                                            theme_changed = true;
                                        }
                                        "show_search" => {
                                            settings.show_search = val == "1";
                                            theme_changed = true;
                                        }
                                        "history_limit" => {
                                            if let Ok(n) = val.parse::<usize>() {
                                                settings.history_limit = n.clamp(1, 10_000);
                                                while history.len() > settings.history_limit {
                                                    history.remove(0);
                                                }
                                                save("history.txt", &history);
                                            }
                                        }
                                        // Папка загрузок удалена: файлы всегда идут в «Загрузки».
                                        // Старое значение из настроек («download_dir») игнорируется.
                                        _ => {}
                                    }
                                    save_settings(&settings);
                                }
                            }
                            "zoom" => {
                                let t = &mut tabs[current];
                                let z = match arg {
                                    "in" => t.zoom + 0.1,
                                    "out" => t.zoom - 0.1,
                                    _ => 1.0,
                                };
                                t.zoom = (z.clamp(0.3, 3.0) * 10.0).round() / 10.0;
                                if let Some(v) = &t.view {
                                    let _ = v.zoom(t.zoom);
                                }
                            }
                            "print" => {
                                hide_overlay(&mut overlay);
                                if let Some(v) = &tabs[current].view {
                                    let _ = v.print();
                                }
                            }
                            // кнопка/пункт «Загрузки»: отдельное окно недавних загрузок
                            "downloads" | "show-downloads" => {
                                hide_overlay(&mut overlay);
                                if downloads_win.is_some() {
                                    if let Some(dw) = downloads_win.as_ref() {
                                        dw.window.set_minimized(false);
                                        dw.window.set_focus();
                                    }
                                } else {
                                    downloads_win = Some(open_downloads_window(target, &proxy, &settings, &mut web_ctx));
                                }
                            }

                            "back" => {
                                tabs[current].eval("history.back()");
                            }
                            "forward" => {
                                tabs[current].eval("history.forward()");
                            }
                            "reload" => {
                                let t = &mut tabs[current];
                                if t.url == HOME || t.url.starts_with("about:") || t.url.is_empty() {
                                    t.url = HOME.into();
                                    t.title = "Новая вкладка".into();
                                    t.load_html(&start_html(&settings));
                                } else {
                                    t.eval("location.reload()");
                                }
                            }
                            "go" if !arg.trim().is_empty() => {
                                tabs[current].load_url(&to_url(arg, &settings.search));
                            }
                            "home" => {
                                let t = &mut tabs[current];
                                t.url = HOME.into();
                                t.title = "Новая вкладка".into();
                                t.load_html(&start_html(&settings));
                            }
                            "drag" => {
                                skip_render = true;
                                let _ = window.drag_window();
                            }
                            "toggle-max" => {
                                skip_render = true;
                                window.set_maximized(!window.is_maximized());
                            }
                            "min" => {
                                skip_render = true;
                                window.set_minimized(true);
                            }
                            // кнопки собственной рамки окна настроек
                            "s-drag" => {
                                skip_render = true;
                                if let Some(sw) = &settings_win {
                                    let _ = sw.window.drag_window();
                                }
                            }
                            "s-toggle-max" => {
                                skip_render = true;
                                if let Some(sw) = &settings_win {
                                    sw.window.set_maximized(!sw.window.is_maximized());
                                }
                            }
                            "s-min" => {
                                skip_render = true;
                                if let Some(sw) = &settings_win {
                                    sw.window.set_minimized(true);
                                }
                            }
                            "s-close" => {
                                settings_win = None;
                            }
                            // кнопки собственной рамки окна загрузок
                            "dw-drag" => {
                                skip_render = true;
                                if let Some(dw) = &downloads_win {
                                    let _ = dw.window.drag_window();
                                }
                            }
                            "dw-toggle-max" => {
                                skip_render = true;
                                if let Some(dw) = &downloads_win {
                                    dw.window.set_maximized(!dw.window.is_maximized());
                                }
                            }
                            "dw-min" => {
                                skip_render = true;
                                if let Some(dw) = &downloads_win {
                                    dw.window.set_minimized(true);
                                }
                            }
                            "dw-close" => {
                                downloads_win = None;
                            }
                            "dw-clear" => {
                                downloads.clear();
                                save_downloads(&downloads);
                            }
                            "open-download-folder" => {
                                let dir = downloads_dir();
                                let _ = std::fs::create_dir_all(&dir);
                                open_path(&dir);
                            }
                            "open-data" => {
                                skip_render = true;
                                #[cfg(windows)]
                                if let Some(d) = data_dir() {
                                    let _ = std::process::Command::new("explorer").arg(d).spawn();
                                }
                            }
                            "quit" => {
                                if hist_dirty.take().is_some() {
                                    save("history.txt", &history);
                                }
                                *control_flow = ControlFlow::Exit;
                            }
                            "wipe" => {
                                history.clear();
                                hist_dirty = None;
                                save("history.txt", &history);
                            }
                            "open-file" => {
                                if let Some(d) = num.and_then(|i| downloads.iter().rev().nth(i)) {
                                    open_path(&d.path);
                                }
                            }
                            "folder" => {
                                if let Some(dir) = num
                                    .and_then(|i| downloads.iter().rev().nth(i))
                                    .and_then(|d| d.path.parent())
                                {
                                    open_path(dir);
                                }
                            }
                            "new" => open_tab = Some(HOME.to_string()),
                            "reopen" => {
                                if let Some(m) = closed.pop() {
                                    open_tab = Some(m.url);
                                }
                            }
                            "tab" => {
                                if let Some(t) = tabs.iter().find(|t| Some(t.id as usize) == num) {
                                    active = t.id;
                                }
                            }
                            "close" | "close-active" => {
                                let idx = if name == "close-active" {
                                    Some(current)
                                } else {
                                    tabs.iter().position(|t| Some(t.id as usize) == num)
                                };

                                if let Some(i) = idx {
                                    let closed_tab = tabs.remove(i);
                                    if is_web(&closed_tab.url) || closed_tab.url == HOME {
                                        closed.push(Mark {
                                            url: closed_tab.url.clone(),
                                            title: closed_tab.title.clone(),
                                        });
                                        if closed.len() > CLOSED_LIMIT {
                                            closed.remove(0);
                                        }
                                    }
                                    if tabs.is_empty() {
                                        open_tab = Some(HOME.to_string());
                                    } else if closed_tab.id == active {
                                        active = tabs[i.min(tabs.len() - 1)].id;
                                    }
                                }
                            }
                            "open-settings" => {
                                hide_overlay(&mut overlay);
                                if settings_win.is_some() {
                                    if let Some(s) = &settings_win {
                                        s.window.set_minimized(false);
                                        s.window.set_focus();
                                    }
                                } else {
                                    settings_win = Some(open_settings_window(target, &proxy, &settings, &mut web_ctx));
                                }
                            }
                            "bm-add" => {
                                if let Some((u, title)) = arg.split_once('\t') {
                                    let mut u = u.trim().to_string();
                                    if !u.contains("://") {
                                        u = format!("https://{u}");
                                    }
                                    let title = title.trim().replace('\t', " ");
                                    let title = if title.is_empty() { u.clone() } else { title };
                                    if let Some(mk) = marks.iter_mut().find(|mk| mk.url == u) {
                                        mk.title = title;
                                    } else {
                                        marks.push(Mark { url: u, title });
                                    }
                                    save("bookmarks.txt", &marks);
                                }
                            }
                            "mark" => {
                                let t = &tabs[current];
                                if is_web(&t.url) && !marks.iter().any(|m| m.url == t.url) {
                                    marks.push(Mark {
                                        url: t.url.clone(),
                                        title: t.title.clone(),
                                    });
                                    save("bookmarks.txt", &marks);
                                }
                            }
                            "open" => {
                                if let Some(m) = num.and_then(|i| marks.get(i)) {
                                    tabs[current].load_url(&m.url);
                                }
                            }
                            "del" => {
                                if let Some(i) = num.filter(|&i| i < marks.len()) {
                                    marks.remove(i);
                                    save("bookmarks.txt", &marks);
                                }
                            }
                            "unload" => {
                                // страница ответила «ничего не играет» — гасим webview, остаётся url+title
                                if let Some(t) = tabs.iter_mut().find(|t| Some(t.id as usize) == num) {
                                    t.probe = None;
                                    // пока шла проверка, вкладку могли открыть
                                    let idle = idle_limit(&settings, free_until);
                                    if t.id != active
                                        && idle.is_some_and(|d| Instant::now().saturating_duration_since(t.last_active) >= d)
                                    {
                                        t.view = None;
                                    }
                                }
                            }
                            "free-memory" => {
                                skip_render = true;
                                free_until = Some(Instant::now() + PROBE_TIMEOUT + Duration::from_secs(5));
                                next_sweep = Instant::now();
                            }
                            "keep" => {
                                // что-то играет (или ответа нет) — не трогаем, проверим в следующий проход
                                skip_render = true;
                                if let Some(t) = tabs.iter_mut().find(|t| Some(t.id as usize) == num) {
                                    t.probe = None;
                                }
                            }
                            "next-tab" => {
                                if let Some(i) = tabs.iter().position(|t| t.id == active) {
                                    active = tabs[(i + 1) % tabs.len()].id;
                                }
                            }
                            "prev-tab" => {
                                if let Some(i) = tabs.iter().position(|t| t.id == active) {
                                    active = tabs[(i + tabs.len() - 1) % tabs.len()].id;
                                }
                            }
                            "tab-index" => {
                                if let Some(i) = num {
                                    if i < tabs.len() {
                                        active = tabs[i].id;
                                    }
                                }
                            }
                            "focus-url" => {
                                let _ = ui.evaluate_script("focusUrl()");
                            }
                            "reorder" => {
                                if let Some((from_s, to_s)) = arg.split_once(':') {
                                    if let (Ok(from_id), Ok(to_id)) =
                                        (from_s.parse::<u32>(), to_s.parse::<u32>())
                                    {
                                        if let (Some(from_idx), Some(to_idx)) = (
                                            tabs.iter().position(|t| t.id == from_id),
                                            tabs.iter().position(|t| t.id == to_id),
                                        ) {
                                            let tab = tabs.remove(from_idx);
                                            tabs.insert(to_idx, tab);
                                        }
                                    }
                                }
                            }
                            n if n == "open-passwords" || n.starts_with("pw-") => {
                                if matches!(
                                    n,
                                    "pw-capture" | "pw-ready" | "pw-folder" | "pw-show" | "pw-drag" | "pw-toggle-max" | "pw-min"
                                ) {
                                    skip_render = true;
                                }
                                pw_handle(PwHandleContext {
                                    pw: &mut pw,
                                    name: n,
                                    arg,
                                    tabs: &tabs,
                                    active,
                                    overlay: &mut overlay,
                                    target,
                                    proxy: &proxy,
                                    settings: &settings,
                                    ctx: &mut web_ctx,
                                });
                            }
                            _ => {}
                        }
                    }
                }

                if let Some(url) = open_tab {
                    hide_overlay(&mut overlay);
                    hide_minis(&mut minis);
                    let page_rect = layout(&window, extra_left, extra_right, &settings).page;
                    tabs.push(new_tab(&window, &proxy, next_id, &url, page_rect, &start_html(&settings), &mut web_ctx));
                    // новый webview лёг поверх оверлея — просто сбрасываем его, при следующем наведении он создастся сверху
                    overlay = None;
                    active = next_id;
                    next_id += 1;
                }

                // активная вкладка могла быть выгружена — поднимаем её заново
                if tabs.iter().any(|t| t.id == active && t.view.is_none()) {
                    hide_overlay(&mut overlay);
                    let page_rect = layout(&window, extra_left, extra_right, &settings).page;
                    let start = start_html(&settings);
                    if let Some(t) = tabs.iter_mut().find(|t| t.id == active) {
                        restore_tab(t, &window, &proxy, page_rect, &start, &mut web_ctx);
                    }
                    overlay = None;
                }


                if theme_changed {
                    apply_theme(ThemeContext {
                        settings: &settings,
                        window: &window,
                        ui: &ui,
                        overlay: overlay.as_ref(),
                        settings_win: settings_win.as_ref(),
                        pw_win: pw.win.as_ref(),
                        downloads_win: downloads_win.as_ref(),
                        tabs: &tabs,
                    });
                }

                if fullscreen_tab.is_some_and(|id| id != active) {
                    fullscreen_tab = None;
                    window.set_fullscreen(None);
                    let _ = ui.set_visible(true);
                    apply_bounds(&window, &ui, &tabs, extra_left, extra_right, &settings);
                }
                if vis_key != (active, tabs.len()) {
                    vis_key = (active, tabs.len());
                    for t in &tabs {
                        if let Some(v) = &t.view {
                            let _ = v.set_visible(t.id == active);
                        }
                    }
                }
                if ui_loaded && !skip_render {
                    let pw_json = pw_overlay_json(&pw, &tabs, active);
                    render(RenderContext {
                        ui: &ui,
                        overlay: overlay.as_ref(),
                        settings_view: settings_win.as_ref().map(|s| &s.view),
                        downloads_view: downloads_win.as_ref().map(|d| &d.view),
                        tabs: &tabs,
                        active,
                        marks: &marks,
                        history: &history,
                        downloads: &downloads,
                        minis: &minis,
                        music_src,
                        settings: &settings,
                        pw_json: &pw_json,
                    });
                }
            }
            Event::WindowEvent {
                event: WindowEvent::Resized(_),
                window_id,
                ..
            } if window_id == window.id() => {
                if let Some(id) = fullscreen_tab {
                    if let Some(t) = tabs.iter().find(|t| t.id == id) {
                        if let Some(v) = &t.view { let _ = v.set_bounds(full_window_rect(&window)); }
                    }
                } else {
                    apply_bounds(&window, &ui, &tabs, extra_left, extra_right, &settings);
                }
                if hide_minis(&mut minis) {
                    let _ = proxy.send_event(Cmd::Ui("sync".into()));
                }
                if let Some(o) = overlay.as_ref().filter(|o| !o.kind.is_empty()) {
                    let _ = o.view.set_bounds(overlay_rect(&window, o.kind, o.h, &settings));
                }
            }
            Event::WindowEvent {
                event: WindowEvent::Moved(_),
                window_id,
                ..
            } if window_id == window.id() => {
                if hide_minis(&mut minis) {
                    let _ = proxy.send_event(Cmd::Ui("sync".into()));
                }
            }
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                window_id,
                ..
            } => {
                if window_id == window.id() {
                    if hist_dirty.take().is_some() {
                        save("history.txt", &history);
                    }
                    *control_flow = ControlFlow::Exit;
                } else if settings_win.as_ref().is_some_and(|s| s.window.id() == window_id) {
                    // закрыли окно настроек — главное живёт дальше
                    settings_win = None;
                } else if pw.win.as_ref().is_some_and(|w| w.window.id() == window_id) {
                    pw.win = None;
                } else if downloads_win.as_ref().is_some_and(|w| w.window.id() == window_id) {
                    downloads_win = None;
                } else if let Some(m) = minis
                    .iter_mut()
                    .find(|m| m.win.as_ref().is_some_and(|w| w.window.id() == window_id))
                {
                    // Alt+F4 на мини-приложении: просто прячем, музыка продолжает играть
                    m.visible = false;
                    if let Some(w) = &m.win {
                        w.window.set_visible(false);
                    }
                    let _ = proxy.send_event(Cmd::Ui("sync".into()));
                }
            }
            _ => {}
        }

        // ---------- фоновое обслуживание ----------
        let now = Instant::now();
        if now >= next_download_poll {
            next_download_poll = now + Duration::from_secs(2);
            let mut completed_by_probe = false;
            for d in downloads.iter_mut().filter(|d| d.status == "качается") {
                if download_file_is_ready(&d.path) {
                    d.status = "готово".into();
                    completed_by_probe = true;
                    elog!("загрузка завершена по проверке файла: {:?}", d.path);
                }
            }
            if completed_by_probe {
                dl_dirty.get_or_insert_with(Instant::now);
                let _ = proxy.send_event(Cmd::Ui("sync".into()));
            }
        }

        if hist_dirty.is_some_and(|t0| now >= t0 + HIST_SAVE_DELAY) {
            save("history.txt", &history);
            hist_dirty = None;
        }

        // мышь ушла со значка музыки и не вернулась на всплывашку — закрываем её
        if music_out_at.is_some_and(|t| now >= t) {
            music_out_at = None;
            if let Some(o) = overlay.as_mut() {
                if o.kind == "music" && !o.closing {
                    begin_close_overlay(o, &proxy);
                }
            }
        }

        // простой вкладки считается с момента, когда с неё ушли
        if last_active_id != active {
            if let Some(t) = tabs.iter_mut().find(|t| t.id == last_active_id) {
                t.last_active = now;
            }
            last_active_id = active;
        }
        if let Some(t) = tabs.iter_mut().find(|t| t.id == active) {
            t.last_active = now;
        }

        // оверлей простаивает — убиваем процесс, при наведении он поднимется снова
        if overlay.as_ref().is_some_and(|o| {
            o.kind.is_empty() && !o.closing && now.saturating_duration_since(o.last_used) >= OVERLAY_IDLE
        }) {
            overlay = None;
        }

        // хранилище паролей: автоблокировка и забывание неподтверждённого пароля
        if pw.vault.is_some() && now.saturating_duration_since(pw.used) >= VAULT_IDLE {
            pw.vault = None;
            pw_push(&pw);
            let _ = proxy.send_event(Cmd::Ui("pw-refresh".into()));
        }
        if pw.pending.as_ref().is_some_and(|p| now >= p.expires) {
            pw.pending = None;
        }

        // давно неактивные вкладки: сначала проверяем, не играет ли на них медиа
        if now >= next_sweep {
            next_sweep = now + SWEEP_EVERY;
            // уничтожение webview может оборвать загрузку файла — в это время ничего не выгружаем
            let downloading = downloads.iter().any(|d| d.status == "качается");
            let idle = idle_limit(&settings, free_until);
            if !downloading && idle.is_some() {
                for t in tabs.iter_mut() {
                    if t.id == active || t.view.is_none() || !(is_web(&t.url) || is_start_url(&t.url)) {
                        continue;
                    }
                    if idle.is_none_or(|d| now.saturating_duration_since(t.last_active) < d) {
                        continue;
                    }
                    if t.probe.is_some_and(|p| now.saturating_duration_since(p) < PROBE_TIMEOUT) {
                        continue;
                    }
                    t.probe = Some(now);
                    if is_start_url(&t.url) {
                        // на стартовой странице играть нечему
                        let _ = proxy.send_event(Cmd::Ui(format!("unload:{}", t.id)));
                        continue;
                    }
                    if let Some(v) = &t.view {
                        let p = proxy.clone();
                        let id = t.id;
                        let _ = v.evaluate_script_with_callback(MEDIA_PROBE_JS, move |res| {
                            // выгружаем только на явное «false»; любой другой ответ = не трогаем
                            let msg = if res.trim() == "false" {
                                format!("unload:{id}")
                            } else {
                                format!("keep:{id}")
                            };
                            let _ = p.send_event(Cmd::Ui(msg));
                        });
                    }
                }
            }
        }

        // когда проснуться в следующий раз: запись истории, смерть оверлея, обход вкладок
        if crate::overlay::autohide() {
            let menu_open = overlay.as_ref().is_some_and(|o| !o.kind.is_empty());
            crate::overlay::poll_cursor(&window, &settings, menu_open);
            *control_flow = match *control_flow {
                ControlFlow::Exit => ControlFlow::Exit,
                _ => ControlFlow::WaitUntil(std::time::Instant::now() + std::time::Duration::from_millis(40)),
            };
        }
        if crate::overlay::anim_tick() {
            apply_bounds(&window, &ui, &tabs, extra_left, extra_right, &settings);
            *control_flow = ControlFlow::WaitUntil(std::time::Instant::now() + std::time::Duration::from_millis(12));
        }
        if matches!(*control_flow, ControlFlow::Wait) {
            let mut wake = hist_dirty.map(|t0| t0 + HIST_SAVE_DELAY);
            if downloads.iter().any(|d| d.status == "качается") {
                wake = earlier(wake, next_download_poll);
            }
            if let Some(t) = music_out_at {
                wake = earlier(wake, t);
            }
            if let Some(o) = overlay.as_ref().filter(|o| o.kind.is_empty() && !o.closing) {
                wake = earlier(wake, o.last_used + OVERLAY_IDLE);
            }
            if tabs.len() > 1 && (settings.tab_idle > 0 || free_until.is_some()) {
                wake = earlier(wake, next_sweep);
            }
            if pw.vault.is_some() {
                wake = earlier(wake, pw.used + VAULT_IDLE);
            }
            if let Some(p) = pw.pending.as_ref() {
                wake = earlier(wake, p.expires);
            }
            if let Some(w) = wake {
                *control_flow = ControlFlow::WaitUntil(w);
            }
        }
    });
}
