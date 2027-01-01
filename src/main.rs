#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
use serde_json::json;
use std::path::PathBuf;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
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
use url_utils::{is_allowed_navigation_url, is_start_url, is_web, to_url, HOME};
mod tab;
use tab::Tab;
mod fonts;
mod progress;
mod update;
mod webview;
use webview::{new_tab, restore_tab};
mod passwords;
mod security;
mod vault;
use passwords::{pw_handle, pw_overlay_json, pw_push, Pw, PwHandleContext, PwWin};
use storage::{
    data_dir, downloads_dir, downloads_json, load, load_downloads, save, save_downloads, Download,
    Mark,
};

// Лог в %TEMP%\wist.log: при windows_subsystem = "windows" eprintln! никто не видит.
pub(crate) fn log_line(msg: &str) {
    let security_failure = msg.starts_with("download security processing failed");
    if !cfg!(debug_assertions) && std::env::var_os("WIST_LOG").is_none() && !security_failure {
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

const WIST_RELEASE_URL: &str = "https://github.com/browser-wist/wist/releases/latest";
pub(crate) fn internal_ui_navigation(target: String) -> bool {
    // Wry implements with_html() via a data:text/html URL on WebView2.
    // Allow that initial in-memory document, while blocking navigation to external pages.
    if target.eq_ignore_ascii_case("about:blank")
        || target
            .get(.."data:text/html".len())
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("data:text/html"))
    {
        true
    } else {
        elog!("blocked navigation away from internal Wist UI: {target:?}");
        false
    }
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
const RESOURCE_SAMPLE_INTERVAL: Duration = Duration::from_secs(2); // process-tree scan is relatively expensive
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
    PageLoad(u32, bool),
    Title(u32, String),
    NewTab(String),
    Download(String, PathBuf),
    Downloaded(String, Option<PathBuf>, bool),
    DownloadScanned(PathBuf, String),
    TabSuspended(u32, bool),
}

fn start_update_check(proxy: EventLoopProxy<Cmd>, manual: bool) {
    if manual {
        let _ = proxy.send_event(Cmd::Ui("update-checking".into()));
    }
    std::thread::spawn(move || match update::check_latest() {
        Ok((true, info)) => {
            if let Ok(payload) = serde_json::to_string(&info) {
                let _ = proxy.send_event(Cmd::Ui(format!("update-available:{payload}")));
            }
        }
        Ok((false, info)) => {
            if manual {
                if let Ok(payload) = serde_json::to_string(&info) {
                    let _ = proxy.send_event(Cmd::Ui(format!("update-current:{payload}")));
                }
            }
        }
        Err(error) => {
            elog!("update check failed: {error}");
            if manual {
                let _ = proxy.send_event(Cmd::Ui("update-error".into()));
            }
        }
    });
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

// Оба дочерних WebView объявлены раньше окна, чтобы уничтожаться первыми.
struct MiniWin {
    view: WebView,
    _controls_view: WebView,
    controls_window: Window,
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
    minis: &'a [Mini],
    tabs: &'a [Tab],
}

fn refresh_start_pages(tabs: &[Tab], settings: &Settings) {
    let html = start_html(settings);
    let mut refreshed = 0usize;
    for tab in tabs.iter().filter(|tab| tab.url == HOME) {
        if tab.view.is_some() {
            tab.load_html(&html);
            refreshed += 1;
        }
    }
    elog!(
        "start page refresh: refreshed={refreshed}, search={}",
        settings.search
    );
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
        minis,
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
    for mini in minis {
        if let Some(w) = &mini.win {
            w.controls_window.set_theme(Some(win_theme(s)));
            let _ = w._controls_view.evaluate_script(&js);
        }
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
    if minis
        .iter()
        .any(|mini| mini.win.is_some() && !mini.st.title.is_empty())
    {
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
                w.controls_window.set_visible(false);
            }
        }
    }
    any
}

// Ставит окно мини-приложения под верхнюю панель, у правого края
fn place_mini(main: &Window, mini: &Window, controls: &Window, w: f64, s: &Settings) {
    const RAIL_W: f64 = 38.0;
    const RAIL_H: f64 = 68.0;
    let k = main.scale_factor();
    let sz = main.inner_size();
    let wh = sz.height as f64 / k;
    let (_, right_w, top_h) = panel_metrics(s);
    let h = (wh - top_h - 20.0).clamp(240.0, MINI_H);
    mini.set_inner_size(tao::dpi::LogicalSize::new(w, h));
    controls.set_inner_size(tao::dpi::LogicalSize::new(RAIL_W, RAIL_H));
    if let Ok(p) = main.inner_position() {
        let x = p.x as f64 + sz.width as f64 - (right_w + 8.0 + w) * k;
        let y = p.y as f64 + (top_h + 6.0) * k;
        let px = x.round() as i32;
        let py = y.round() as i32;
        mini.set_outer_position(tao::dpi::PhysicalPosition::new(px, py));
        // Отдельное нативное окно панели стоит СНАРУЖИ слева от окна мини-приложения.
        // Берём фактическую физическую ширину окна панели, а не пересчитываем
        // её через DPI главного окна: так правый край лепестка точно стыкуется
        // с левой границей мини-приложения без зазора и без наложения на контент.
        let rail_physical_width = controls.outer_size().width as i32;
        controls.set_outer_position(tao::dpi::PhysicalPosition::new(
            px - rail_physical_width,
            py,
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
    const RAIL_W: f64 = 38.0;
    let owner_size = owner.inner_size();
    let scale = owner.scale_factor();
    let (_, _, top_h) = panel_metrics(s);
    let mini_h = (owner_size.height as f64 / scale - top_h - 20.0).clamp(240.0, MINI_H);
    let builder = WindowBuilder::new()
        .with_title(def.name)
        .with_inner_size(tao::dpi::LogicalSize::new(def.w, mini_h))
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
        .with_bounds(Rect {
            position: LogicalPosition::new(0.0, 0.0).into(),
            size: LogicalSize::new(def.w, mini_h).into(),
        })
        .with_background_color(overlay_bg(s))
        .with_url(def.url)
        .with_navigation_handler(|target| {
            let allowed = is_allowed_navigation_url(&target);
            if !allowed {
                elog!("mini-app navigation blocked by URL policy: {target:?}");
            }
            allowed
        })
        .with_initialization_script(MINI_JS)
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

    // Лепесток — отдельное маленькое НАТИВНОЕ окно слева от окна сайта.
    let rail_builder = WindowBuilder::new()
        .with_title("Wist mini controls")
        .with_inner_size(tao::dpi::LogicalSize::new(RAIL_W, 68.0))
        .with_resizable(false)
        .with_decorations(false)
        .with_visible(false)
        .with_theme(Some(win_theme(s)))
        .with_background_color((0, 0, 0, 0));
    #[cfg(windows)]
    let rail_builder = rail_builder
        .with_owner_window(owner.hwnd())
        .with_skip_taskbar(true)
        .with_undecorated_shadow(false);
    #[cfg(not(windows))]
    let rail_builder = rail_builder.with_always_on_top(true);
    let controls_window = rail_builder
        .build(target)
        .expect("не создалось окно лепестка");
    let controls_html = r#"<!doctype html><html><head><meta charset="utf-8"><style>/*__THEME__*/</style>
<style>
*{box-sizing:border-box}html,body{margin:0;width:100%;height:100%;overflow:hidden;background:transparent!important}
body{font:12px/1.45 "SFMono-Regular",Consolas,"Liberation Mono",monospace}
.rail{position:relative;width:100%;height:66px;display:flex;flex-direction:column;align-items:center;justify-content:center;gap:4px;padding:4px 4px;
background:var(--rail,var(--panel));border:1px solid var(--line);border-right:0;border-radius:0;
box-shadow:none;overflow:hidden}
.rail::after{content:"";position:absolute;left:0;right:0;bottom:0;height:1px;background:var(--line);pointer-events:none}
button{width:22px;height:22px;flex:0 0 22px;border:1px solid transparent;border-radius:0;
background:transparent;color:var(--mid);display:grid;place-items:center;cursor:pointer;
transition:background .14s ease,border-color .14s ease,color .14s ease,transform .14s ease;padding:0}
button:hover{background:var(--s3);border-color:var(--line);color:var(--hi)}
button.close:hover{background:var(--accent);border-color:var(--accent);color:var(--on-accent)}
button:active{transform:scale(.92);background:var(--s2)}
button:focus-visible{outline:1px solid var(--accent);outline-offset:1px}
svg{width:12px;height:12px;stroke:currentColor;stroke-width:1.8;fill:none;stroke-linecap:round;stroke-linejoin:round}
</style></head><body><div class="rail">
<button title="Свернуть окно" aria-label="Свернуть окно" onclick="window.ipc.postMessage('mini-minimize')"><svg viewBox="0 0 16 16"><path d="M3 8h10"/></svg></button>
<button class="close" title="Закрыть окно" aria-label="Закрыть окно" onclick="window.ipc.postMessage('mini-close')"><svg viewBox="0 0 16 16"><path d="m4 4 8 8M12 4l-8 8"/></svg></button>
</div></body></html>"#;
    let p_controls = proxy.clone();
    let controls_size = controls_window.inner_size();
    let controls_scale = controls_window.scale_factor();
    let controls_view = WebViewBuilder::with_web_context(ctx)
        .with_bounds(Rect {
            position: LogicalPosition::new(0.0, 0.0).into(),
            size: LogicalSize::new(
                controls_size.width as f64 / controls_scale,
                controls_size.height as f64 / controls_scale,
            )
            .into(),
        })
        .with_background_color((0, 0, 0, 0))
        .with_html(themed(controls_html, s))
        .with_ipc_handler(move |req: Request<String>| {
            let action = req.into_body();
            if action == "mini-minimize" || action == "mini-close" {
                let _ = p_controls.send_event(Cmd::Ui(format!("{action}:{id}")));
            }
        })
        .build(&controls_window)
        .expect("не создался WebView лепестка");
    let _ = view.zoom(def.zoom);
    MiniWin {
        view,
        _controls_view: controls_view,
        controls_window,
        window,
    }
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

fn adaptive_idle_limit(
    s: &Settings,
    free_until: Option<Instant>,
    memory_pressure: u8,
) -> Option<Duration> {
    idle_limit(s, free_until).map(|idle| match memory_pressure {
        2 => idle.min(Duration::from_secs(30)),
        1 => idle.min(Duration::from_secs(120)),
        _ => idle,
    })
}

fn memory_pressure_level(total: u64, available: u64) -> u8 {
    let available_percent = available
        .saturating_mul(100)
        .checked_div(total)
        .unwrap_or(100);
    if available < 768 * 1024 * 1024 || available_percent < 10 {
        2
    } else if available < 1536 * 1024 * 1024 || available_percent < 18 {
        1
    } else {
        0
    }
}

fn sweep_interval(memory_pressure: u8) -> Duration {
    match memory_pressure {
        2 => Duration::from_secs(10),
        1 => Duration::from_secs(30),
        _ => SWEEP_EVERY,
    }
}

// Все данные (закладки, история, настройки, загрузки) лежат в %APPDATA%\Wist, рядом с vault.bin.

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
            // Slightly overlap the client edge to avoid a 1px uncovered seam
            // caused by fractional DPI conversion (e.g. 125% scaling).
            (s.width as f64 / k + 1.0).max(1.0),
            (s.height as f64 / k + 1.0).max(1.0),
        )
        .into(),
    }
}

// Remember window geometry. Fullscreen and minimized states are not stored.
fn remember_window(window: &Window, s: &mut Settings, fullscreen: bool) {
    if fullscreen || window.is_minimized() {
        return;
    }
    s.window_maximized = window.is_maximized();
    if !s.window_maximized {
        let size = window.inner_size();
        s.window_width = size.width.clamp(720, 7680);
        s.window_height = size.height.clamp(480, 4320);
        if let Ok(pos) = window.outer_position() {
            s.window_x = Some(pos.x);
            s.window_y = Some(pos.y);
        }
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
    // Use the shared full-window bounds helper to keep the UI WebView exactly
    // aligned with the native client area after maximize/Snap/DPI transitions.
    let _ = ui.set_bounds(full_window_rect(window));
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
            "experimental_resources": settings.experimental_resources,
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
        // The downloads window only consumes `downloads`; avoid cloning the full browser state.
        let downloads_state = json!({ "downloads": downloads_json(downloads, 100) });
        let _ = v.evaluate_script(&format!("render({downloads_state})"));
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
        .with_navigation_handler(internal_ui_navigation)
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
        .with_navigation_handler(internal_ui_navigation)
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

#[cfg(windows)]
fn register_default_browser() -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let exe = exe.to_string_lossy();
    let open_command = format!("\"{}\" \"%1\"", exe);
    let icon = format!("{},0", exe);
    fn add(key: &str, name: Option<&str>, value: &str) -> Result<(), String> {
        let mut cmd = std::process::Command::new("reg.exe");
        cmd.args(["add", key]);
        if let Some(name) = name {
            cmd.args(["/v", name]);
        } else {
            cmd.arg("/ve");
        }
        let status = cmd
            .args(["/t", "REG_SZ", "/d", value, "/f"])
            .status()
            .map_err(|e| e.to_string())?;
        if status.success() {
            Ok(())
        } else {
            Err(format!("reg.exe failed for {key}"))
        }
    }
    const ROOT: &str = r"HKCU\Software\Clients\StartMenuInternet\Wist";
    add(ROOT, None, "Wist")?;
    add(&format!(r"{ROOT}\DefaultIcon"), None, &icon)?;
    add(&format!(r"{ROOT}\shell\open\command"), None, &open_command)?;
    add(
        &format!(r"{ROOT}\Capabilities"),
        Some("ApplicationName"),
        "Wist",
    )?;
    add(
        &format!(r"{ROOT}\Capabilities"),
        Some("ApplicationDescription"),
        "Wist browser",
    )?;
    add(
        &format!(r"{ROOT}\Capabilities\URLAssociations"),
        Some("http"),
        "WistHTML",
    )?;
    add(
        &format!(r"{ROOT}\Capabilities\URLAssociations"),
        Some("https"),
        "WistHTML",
    )?;
    add(
        &format!(r"{ROOT}\Capabilities\FileAssociations"),
        Some(".htm"),
        "WistHTML",
    )?;
    add(
        &format!(r"{ROOT}\Capabilities\FileAssociations"),
        Some(".html"),
        "WistHTML",
    )?;
    add(r"HKCU\Software\Classes\WistHTML\DefaultIcon", None, &icon)?;
    add(
        r"HKCU\Software\Classes\WistHTML\shell\open\command",
        None,
        &open_command,
    )?;
    add(
        r"HKCU\Software\RegisteredApplications",
        Some("Wist"),
        r"Software\Clients\StartMenuInternet\Wist\Capabilities",
    )?;
    let child = std::process::Command::new("explorer.exe")
        .arg("ms-settings:defaultapps")
        .spawn()
        .map_err(|e| e.to_string())?;
    drop(child);
    Ok(())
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
    let initial_url = std::env::args()
        .skip(1)
        .find(|arg| is_web(arg) && is_allowed_navigation_url(arg))
        .unwrap_or_else(|| HOME.to_string());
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
         --disable-sync \
         --process-per-site \
         --disable-gpu-shader-disk-cache",
        downloads_dir().display()
    );
    if settings.mem_saver {
        // Дописывается WebView2 к аргументам из wry. Список --disable-features повторяет умолчания wry,
        // потому что при повторе ключа Chromium берёт только последнее значение.
        args.push_str(" --disable-features=msWebOOUI,msPdfOOUI,SpareRendererForSitePerProcess");
    }
    std::env::set_var("WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS", args);

    let builder = WindowBuilder::new()
        .with_title("Wist")
        // Показываем окно только после готовности внутреннего интерфейса:
        // геометрия и состояние maximize успевают примениться без видимого скачка.
        .with_visible(false)
        .with_inner_size(tao::dpi::PhysicalSize::new(
            settings.window_width,
            settings.window_height,
        ))
        // Минимум оставляет возможность Windows Snap на половину экрана,
        // но не позволяет схлопнуть рабочую область до нечитаемого состояния.
        .with_min_inner_size(tao::dpi::LogicalSize::new(640.0, 480.0))
        .with_theme(Some(win_theme(&settings)))
        .with_decorations(false)
        .with_background_color(main_bg(&settings));
    let builder = if let (Some(x), Some(y)) = (settings.window_x, settings.window_y) {
        builder.with_position(tao::dpi::PhysicalPosition::new(x, y))
    } else {
        builder
    };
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
        .with_bounds(full_window_rect(&window))
        .with_background_color(main_bg(&settings))
        .with_navigation_handler(internal_ui_navigation)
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
        &initial_url,
        l.page,
        &start_html(&settings),
        &mut web_ctx,
    )];
    let mut active = 0u32;
    let mut next_id = 1u32;
    let mut marks = load("bookmarks.txt");
    let mut history = load("history.txt");
    let mut downloads = load_downloads();
    while downloads.len() > DOWNLOAD_HISTORY_LIMIT {
        downloads.remove(0);
    }
    let mut closed: Vec<Mark> = Vec::new();
    let mut ui_loaded = false;
    let mut extra_left: f64 = 0.0;
    let mut extra_right: f64 = 0.0;
    let mut overlay: Option<Overlay> = None;
    let mut update_available = false;
    let mut update_installer: Option<PathBuf> = None;
    let update_download_cancel = Arc::new(AtomicBool::new(false));
    let mut overlay_seq: u32 = 0;
    let mut settings_win: Option<SettingsWin> = None;
    let mut settings_open_updates_pending = false;
    let mut downloads_win: Option<DownloadsWin> = None;
    let mut hist_dirty: Option<Instant> = None;
    let mut dl_dirty: Option<Instant> = (!downloads.is_empty()).then(Instant::now);
    let mut vis_key: (u32, usize, bool) = (u32::MAX, 0, false);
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
    let mut resource_system = sysinfo::System::new();
    let mut next_resource_sample = Instant::now();
    let mut resource_monitor_visible = false;
    let mut next_pressure_sample = Instant::now();
    let mut memory_pressure = 0u8; // 0 = normal, 1 = elevated, 2 = critical

    event_loop.run(move |event, target, control_flow| {
        *control_flow = ControlFlow::Wait;

        match event {
            Event::UserEvent(cmd) => {
                let mut open_tab: Option<String> = None;
                let mut skip_render = false;
                let mut theme_changed = false;

                match cmd {
                    Cmd::PageLoad(id, loading) => {
                        let _ = ui.evaluate_script(&format!(
                            "window.setPageLoading&&window.setPageLoading({id},{loading})"
                        ));
                        skip_render = true;
                    }
                    Cmd::Loaded(id, url) => {
                        // PageLoad::Started and Loaded are emitted together; keep the loading
                        // indicator update in this event instead of queueing a second IPC event.
                        let _ = ui.evaluate_script(&format!(
                            "window.setPageLoading&&window.setPageLoading({id},true)"
                        ));
                        if let Some(t) = tabs.iter_mut().find(|t| t.id == id && t.view.is_some()) {
                            // Wry reports the in-memory start page as data:text/html.
                            // Keep its logical Wist URL so settings changes can refresh it later.
                            // Wry may report the in-memory HTML as data:, about:blank,
                            // or another non-web internal URL. Keep the logical HOME marker
                            // until the tab actually navigates to an HTTP(S) website.
                            let internal_start = t.url == HOME && !is_web(&url);
                            if !internal_start {
                                t.url = url.clone();
                            }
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
                            if is_allowed_navigation_url(&url) {
                                open_tab = Some(url);
                            } else {
                                elog!("new-window navigation blocked by URL policy: {url:?}");
                            }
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
                    Cmd::Downloaded(url, completed_path, ok) => {
                        let completed = if let Some(path) = completed_path.as_ref() {
                            downloads.iter_mut().rev().find(|d| &d.path == path)
                        } else {
                            downloads.iter_mut().rev().find(|d| d.url == url)
                        };
                        if let Some(d) = completed {
                            if d.status == "качается" && ok && std::fs::metadata(&d.path).is_ok_and(|meta| meta.len() > 0) {
                                d.status = "проверка".into();
                                let path = d.path.clone();
                                let source = url.clone();
                                let scan_proxy = proxy.clone();
                                std::thread::spawn(move || {
                                    let result =
                                        crate::security::download_guard::register_download(&path, &source);
                                    let status = match result {
                                        Ok(()) => "готово".to_string(),
                                        Err(e) => {
                                            elog!("download security processing failed for {:?}: {e}", path);
                                            if path.exists() {
                                                "не проверено".to_string()
                                            } else {
                                                "заблокировано".to_string()
                                            }
                                        }
                                    };
                                    let _ = scan_proxy.send_event(Cmd::DownloadScanned(path, status));
                                });
                            } else {
                                d.status = "ошибка".into();
                            }
                        }
                        dl_dirty.get_or_insert_with(Instant::now);
                    }
                    Cmd::DownloadScanned(path, status) => {
                        if let Some(d) = downloads.iter_mut().rev().find(|d| d.path == path) {
                            d.status = status;
                        }
                        dl_dirty.get_or_insert_with(Instant::now);
                    }
                    Cmd::TabSuspended(id, successful) => {
                        if let Some(t) = tabs.iter_mut().find(|t| t.id == id) {
                            t.suspend_pending = false;
                            if successful && t.id != active {
                                t.suspended = true;
                            } else if successful {
                                if let Some(view) = &t.view {
                                    let _ = crate::webview::resume_view(view);
                                }
                                t.suspended = false;
                            }
                        }
                    }
                    Cmd::Ui(msg) => {
                        let msg = msg.strip_prefix("hotkey:").unwrap_or(&msg);
                        let (name, arg) = msg.split_once(':').unwrap_or((msg, ""));
                        let num: Option<usize> = arg.parse().ok();
                        let current = tabs.iter().position(|t| t.id == active).unwrap_or(0);

                        match name {
                            "devtools" => {
                                if let Some(t) = tabs.iter().find(|t| t.id == active) {
                                    if let Some(v) = &t.view { v.open_devtools(); }
                                }
                                skip_render = true;
                            }
                            "drm-probe" => {
                                if let Some(t) = tabs.iter().find(|t| t.id == active) {
                                    if let Some(v) = &t.view {
                                        let _ = v.evaluate_script(
                                            r#"(async () => {
  const id = '__wist_drm_probe';
  let host = document.getElementById(id);
  if (!host) {
    host = document.createElement('div');
    host.id = id;
    Object.assign(host.style, {
      position: 'fixed', zIndex: '2147483647', top: '12px', left: '50%',
      transform: 'translateX(-50%)', width: 'min(760px, 92vw)',
      color: '#f4f4f5', font: '13px/1.55 Segoe UI, sans-serif'
    });
    document.documentElement.appendChild(host);
  }
  const root = host.shadowRoot || host.attachShadow({ mode: 'open' });
  root.innerHTML = '';
  const panel = document.createElement('section');
  Object.assign(panel.style, {
    padding: '16px 20px', background: '#17191f', border: '1px solid #666',
    borderRadius: '12px', boxShadow: '0 8px 32px #0009', whiteSpace: 'pre-wrap'
  });
  const close = document.createElement('button');
  close.textContent = 'Закрыть';
  Object.assign(close.style, {
    float: 'right', marginLeft: '12px', padding: '5px 10px',
    color: '#fff', background: '#30343d', border: '1px solid #555',
    borderRadius: '6px', cursor: 'pointer'
  });
  close.onclick = () => host.remove();
  const output = document.createElement('div');
  output.textContent = 'Проверка EME и DRM…';
  panel.append(close, output);
  root.appendChild(panel);

  const lines = [
    'Проверка DRM для текущей вкладки',
    'Secure context: ' + (window.isSecureContext ? 'да' : 'нет'),
    'EME API: ' + (navigator.requestMediaKeySystemAccess ? 'доступен' : 'отсутствует'),
    ''
  ];
  if (!navigator.requestMediaKeySystemAccess) {
    lines.push('Браузерный API EME недоступен. Проверка CDM невозможна.');
    output.textContent = lines.join('\n');
    return;
  }

  const systems = [
    { name: 'Widevine', key: 'com.widevine.alpha' },
    { name: 'PlayReady', key: 'com.microsoft.playready' }
  ];
  const configs = [
    {
      name: 'аудио + видео MP4 (AAC/H.264)',
      value: {
        initDataTypes: ['cenc'],
        distinctiveIdentifier: 'optional',
        persistentState: 'optional',
        sessionTypes: ['temporary'],
        audioCapabilities: [{ contentType: 'audio/mp4; codecs="mp4a.40.2"' }],
        videoCapabilities: [{ contentType: 'video/mp4; codecs="avc1.42E01E"' }]
      }
    },
    {
      name: 'только аудио MP4 (AAC)',
      value: {
        initDataTypes: ['cenc'],
        distinctiveIdentifier: 'optional',
        persistentState: 'optional',
        sessionTypes: ['temporary'],
        audioCapabilities: [{ contentType: 'audio/mp4; codecs="mp4a.40.2"' }]
      }
    }
  ];

  for (const system of systems) {
    lines.push(system.name + ' (' + system.key + '):');
    let supported = false;
    for (const config of configs) {
      try {
        const access = await navigator.requestMediaKeySystemAccess(system.key, [config.value]);
        lines.push('  ДОСТУПЕН: ' + config.name);
        lines.push('  Принятая конфигурация: ' + JSON.stringify(access.getConfiguration()));
        supported = true;
        break;
      } catch (error) {
        lines.push('  Не принят (' + config.name + '): ' +
          (error.name || 'Error') + ': ' + (error.message || String(error)));
      }
    }
    if (!supported) lines.push('  Нет подходящей EME-конфигурации.');
    lines.push('');
  }
  lines.push('Важно: доступность EME/CDM ещё не гарантирует выдачу лицензии или воспроизведение конкретного сервиса.');
  output.textContent = lines.join('\n');
})()"#,
                                        );
                                    }
                                }
                                skip_render = true;
                            }
                            "ready" => {
                                ui_loaded = true;
                                // The saved maximized state is applied while the window is
                                // hidden. Windows may not publish the final client size until
                                // it becomes visible, so synchronize all WebView bounds here
                                // as well as on the subsequent resize event.
                                window.set_visible(true);
                                if settings.window_maximized {
                                    window.set_maximized(true);
                                }
                                apply_bounds(&window, &ui, &tabs, extra_left, extra_right, &settings);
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
                            "update-checking" => {
                                if let Some(w) = settings_win.as_ref() {
                                    let _ = w.view.evaluate_script("updateCheckStatus.textContent='Проверка обновлений...';checkUpdates.disabled=true;checkUpdates.textContent='Проверка...'");
                                }
                                skip_render = true;
                            }
                            "update-current" => {
                                if let Some(w) = settings_win.as_ref() {
                                    let _ = w.view.evaluate_script("updateCheckStatus.textContent='Вы используете последнюю версию Wist.';checkUpdates.disabled=false;checkUpdates.textContent='Проверить обновления'");
                                    if let Ok(info) = serde_json::from_str::<serde_json::Value>(arg) {
                                        if let Ok(payload) = serde_json::to_string(&info) {
                                            let script = format!("window.showWistReleaseInfo&&window.showWistReleaseInfo({payload}, false)");
                                            let _ = w.view.evaluate_script(&script);
                                        }
                                    }
                                }
                                skip_render = true;
                            }
                            "update-error" => {
                                if let Some(w) = settings_win.as_ref() {
                                    let _ = w.view.evaluate_script("updateCheckStatus.textContent='Не удалось проверить обновления. Проверьте подключение и повторите попытку.';checkUpdates.disabled=false;checkUpdates.textContent='Повторить проверку'");
                                }
                                skip_render = true;
                            }                            "update-available" => {
                                update_available = true;
                                if let Some(w) = settings_win.as_ref() {
                                    let _ = w.view.evaluate_script("updateCheckStatus.textContent=\"Доступна новая версия Wist. Можно скачать установщик ниже.\";checkUpdates.disabled=false;checkUpdates.textContent=\"Проверить снова\"");
                                    if let Ok(info) = serde_json::from_str::<serde_json::Value>(arg) {
                                        if let Ok(payload) = serde_json::to_string(&info) {
                                            let script = format!("window.showWistReleaseInfo&&window.showWistReleaseInfo({payload}, true)");
                                            let _ = w.view.evaluate_script(&script);
                                        }
                                    }
                                }
                                let _ = ui.evaluate_script("bmMoreBtn.classList.add('update-available')");
                                if let Some(o) = overlay.as_ref() {
                                    let _ = o.view.evaluate_script("showWistUpdate&&showWistUpdate()");
                                }
                                skip_render = true;
                            }
                            "set-default-browser" => {
                                #[cfg(windows)]
                                if let Err(e) = register_default_browser() {
                                    elog!("default browser registration failed: {e}");
                                }
                                skip_render = true;
                            }
                            "open-release" => {
                                // Открываем страницу релиза внутри текущего окна Wist.
                                // Так Windows не запускает второй экземпляр браузера через обработчик URL.
                                open_tab = Some(WIST_RELEASE_URL.to_string());
                                skip_render = true;
                            }
                            "download-update" => {
                                start_update_download(proxy.clone(), arg.to_string(), update_download_cancel.clone());
                                skip_render = true;
                            }
                            "cancel-update-download" => { update_download_cancel.store(true, Ordering::Relaxed); skip_render = true; }
                            "update-download-cancelled" => { if let Some(w) = settings_win.as_ref() { let _ = w.view.evaluate_script("window.updateDownloadCancelled&&window.updateDownloadCancelled()"); } skip_render = true; }
                            "update-download-started" => {
                                if let Some(w) = settings_win.as_ref() { let _ = w.view.evaluate_script("window.updateDownloadStarted&&window.updateDownloadStarted()"); }
                                skip_render = true;
                            }
                            "update-download-progress" => {
                                if let Some(w) = settings_win.as_ref() {
                                    if let Some((received, total)) = arg.split_once(':') {
                                        if let (Ok(received), Ok(total)) = (received.parse::<u64>(), total.parse::<u64>()) {
                                            let script = format!("window.updateDownloadProgress&&window.updateDownloadProgress({received},{total})");
                                            let _ = w.view.evaluate_script(&script);
                                        }
                                    }
                                }
                                skip_render = true;
                            }
                            "update-download-ready" => {
                                let path = PathBuf::from(arg);
                                let expected_dir = std::env::temp_dir().join("WistUpdate");
                                if path.parent() == Some(expected_dir.as_path()) && path.is_file() {
                                    update_installer = Some(path);
                                    if let Some(w) = settings_win.as_ref() { let _ = w.view.evaluate_script("window.updateDownloadReady&&window.updateDownloadReady()"); }
                                } else {
                                    elog!("rejected unexpected update installer path: {arg}");
                                    if let Some(w) = settings_win.as_ref() { let _ = w.view.evaluate_script("window.updateDownloadFailed&&window.updateDownloadFailed()"); }
                                }
                                skip_render = true;
                            }
                            "update-download-error" => {
                                if let Some(w) = settings_win.as_ref() { let _ = w.view.evaluate_script("window.updateDownloadFailed&&window.updateDownloadFailed()"); }
                                skip_render = true;
                            }
                            "install-update" => {
                                if let Some(path) = update_installer.take() {
                                    let expected_dir = std::env::temp_dir().join("WistUpdate");
                                    if path.parent() == Some(expected_dir.as_path()) && path.is_file() {
                                        match std::process::Command::new(&path).spawn() {
                                            Ok(_) => { elog!("launching verified Wist installer: {:?}", path); *control_flow = ControlFlow::Exit; }
                                            Err(error) => {
                                                elog!("failed to launch Wist installer: {error}");
                                                if let Some(w) = settings_win.as_ref() { let _ = w.view.evaluate_script("window.updateInstallFailed&&window.updateInstallFailed()"); }
                                            }
                                        }
                                    }
                                }
                                skip_render = true;
                            }
                            "check-updates" => {
                                start_update_check(proxy.clone(), true);
                                skip_render = true;
                            }
                            "check-updates-auto" => {
                                start_update_check(proxy.clone(), false);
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
                                            for m in minis.iter().filter(|m| m.visible) { if let Some(w) = &m.win { place_mini(&window, &w.window, &w.controls_window, m.def.w, &settings); } }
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
                                        if update_available {
                                            let _ = o.view.evaluate_script("showWistUpdate&&showWistUpdate()");
                                        }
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
                                    "resources" => "resources",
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
                                let expanded = if same { "false" } else if kind == "resources" { "true" } else { "false" };
                                let _ = ui.evaluate_script(&format!("document.getElementById('resourceMonitorToggle')?.setAttribute('aria-expanded','{expanded}')"));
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
                                        o.h = clamp_overlay_h(&window, kind, if kind == "history" { 420.0 } else if kind == "resources" { 440.0 } else { 480.0 }, &settings);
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
                                            place_mini(&window, &w.window, &w.controls_window, minis[i].def.w, &settings);
                                            w.window.set_visible(true);
                                            w.window.set_focus();
                                            w.controls_window.set_visible(true);
                                        }
                                        minis[i].visible = true;
                                    }
                                }
                            }
                            "mini-minimize" => {
                                if let Some(m) = minis.iter_mut().find(|m| m.def.id == arg) {
                                    m.visible = false;
                                    if let Some(w) = &m.win { w.window.set_visible(false);
                w.controls_window.set_visible(false); }
                                }
                            }
                            "mini-kill" | "mini-close" => {
                                if let Some(m) = minis.iter_mut().find(|m| m.def.id == arg) {
                                    m.visible = false;
                                    m.win = None; // закрытие уничтожает страницу и останавливает воспроизведение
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
                                let _ = ui.evaluate_script("document.getElementById('resourceMonitorToggle')?.setAttribute('aria-expanded','false')");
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
                                    let _ = ui.evaluate_script("document.getElementById('resourceMonitorToggle')?.setAttribute('aria-expanded','false')");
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
                                                        refresh_start_pages(&tabs, &settings);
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
                                refresh_start_pages(&tabs, &settings);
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
                                            refresh_start_pages(&tabs, &settings);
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
                                        "experimental_resources" if val == "0" || val == "1" => {
                                            settings.experimental_resources = val == "1";
                                            if !settings.experimental_resources {
                                                let _ = ui.evaluate_script("window.setResourceMonitor&&window.setResourceMonitor(null)");
                                                hide_overlay(&mut overlay);
                                                resource_monitor_visible = false;
                                            } else {
                                                next_resource_sample = Instant::now();
                                            }
                                        }
                                        "tabs_pos" if val == "left" || val == "top" => {
                                            settings.tabs_pos = val.to_string();
                                            apply_bounds(&window, &ui, &tabs, extra_left, extra_right, &settings);
                                            if let Some(o) = overlay.as_ref().filter(|o| !o.kind.is_empty()) { let _ = o.view.set_bounds(overlay_rect(&window, o.kind, o.h, &settings)); }
                                            for m in minis.iter().filter(|m| m.visible) { if let Some(w) = &m.win { place_mini(&window, &w.window, &w.controls_window, m.def.w, &settings); } }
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
                                            for m in minis.iter().filter(|m| m.visible) { if let Some(w) = &m.win { place_mini(&window, &w.window, &w.controls_window, m.def.w, &settings); } }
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
                                dl_dirty = None;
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
                                remember_window(&window, &mut settings, fullscreen_tab.is_some());
                                save_settings(&settings);
                                if hist_dirty.take().is_some() {
                                    save("history.txt", &history);
                                }
                                save_downloads(&downloads);
                                dl_dirty = None;
                                *control_flow = ControlFlow::Exit;
                            }
                            "wipe" => {
                                history.clear();
                                hist_dirty = None;
                                save("history.txt", &history);
                            }
                            "open-file" => {
                                if let Some(d) = num.and_then(|i| downloads.iter().rev().nth(i)) {
                                    if d.status == "готово" { open_path(&d.path); }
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
                            "open-updates" => {
                                hide_overlay(&mut overlay);
                                if let Some(s) = settings_win.as_ref() {
                                    s.window.set_minimized(false);
                                    s.window.set_focus();
                                    let _ = s.view.evaluate_script("showSettingsSection(String.fromCharCode(97,98,111,117,116));document.querySelector('.main').scrollTop=0");
                                } else {
                                    settings_win = Some(open_settings_window(target, &proxy, &settings, &mut web_ctx));
                                    settings_open_updates_pending = true;
                                }
                            }
                            "settings-ready" => {
                                if settings_open_updates_pending {
                                    if let Some(s) = settings_win.as_ref() {
                                        let _ = s.view.evaluate_script("showSettingsSection(String.fromCharCode(97,98,111,117,116));document.querySelector('.main').scrollTop=0");
                                    }
                                    settings_open_updates_pending = false;
                                }
                                skip_render = true;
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
                                    let idle = adaptive_idle_limit(&settings, free_until, if settings.mem_saver { memory_pressure } else { 0 });
                                    if t.id != active
                                        && idle.is_some_and(|d| Instant::now().saturating_duration_since(t.last_active) >= d)
                                    {
                                        if t.suspended {
                                            t.view = None;
                                            t.suspended = false;
                                        } else if !t.suspend_pending {
                                            if let Some(view) = &t.view {
                                                t.suspend_pending = crate::webview::request_suspend(view, t.id, &proxy);
                                            }
                                        }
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
                        minis: &minis,
                        tabs: &tabs,
                    });
                }

                if fullscreen_tab.is_some_and(|id| id != active) {
                    fullscreen_tab = None;
                    window.set_fullscreen(None);
                    let _ = ui.set_visible(true);
                    apply_bounds(&window, &ui, &tabs, extra_left, extra_right, &settings);
                }
                if vis_key != (active, tabs.len(), settings.mem_saver) {
                    vis_key = (active, tabs.len(), settings.mem_saver);
                    for t in &mut tabs {
                        if let Some(v) = &t.view {
                            if t.id == active && t.suspended {
                                let _ = crate::webview::resume_view(v);
                                t.suspended = false;
                            }
                            crate::webview::set_memory_target(v, t.id == active || !settings.mem_saver);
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
                if ui_loaded && fullscreen_tab.is_none() && !window.is_minimized() {
                    settings.window_maximized = window.is_maximized();
                }
                if !window.is_maximized() && !window.is_minimized() && fullscreen_tab.is_none() {
                    let size = window.inner_size();
                    settings.window_width = size.width.clamp(720, 7680);
                    settings.window_height = size.height.clamp(480, 4320);
                }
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
                if !window.is_maximized() && !window.is_minimized() && fullscreen_tab.is_none() {
                    if let Ok(pos) = window.outer_position() {
                        settings.window_x = Some(pos.x);
                        settings.window_y = Some(pos.y);
                    }
                }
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
                    remember_window(&window, &mut settings, fullscreen_tab.is_some());
                    save_settings(&settings);
                    if hist_dirty.take().is_some() {
                        save("history.txt", &history);
                    }
                    save_downloads(&downloads);
                    dl_dirty = None;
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
                w.controls_window.set_visible(false);
                    }
                    let _ = proxy.send_event(Cmd::Ui("sync".into()));
                }
            }
            _ => {}
        }

        // ---------- фоновое обслуживание ----------
        let now = Instant::now();
        if settings.mem_saver && now >= next_pressure_sample {
            next_pressure_sample = now + Duration::from_secs(5);
            resource_system.refresh_memory();
            let total = resource_system.total_memory();
            let available = resource_system.available_memory();
            let available_percent = available.saturating_mul(100).checked_div(total).unwrap_or(100);
            let previous_pressure = memory_pressure;
            memory_pressure = memory_pressure_level(total, available);

            if memory_pressure > previous_pressure {
                // Не ждём следующего минутного обхода: усилившееся давление требует
                // немедленной повторной проверки неактивных вкладок.
                next_sweep = now;
                elog!(
                    "Adaptive RAM pressure increased: {} -> {}, available={} MB ({}%)",
                    previous_pressure,
                    memory_pressure,
                    available / 1_048_576,
                    available_percent
                );
            } else if memory_pressure < previous_pressure {
                elog!(
                    "Adaptive RAM pressure decreased: {} -> {}, available={} MB ({}%)",
                    previous_pressure,
                    memory_pressure,
                    available / 1_048_576,
                    available_percent
                );
            }
        }
        if now >= next_download_poll {
            next_download_poll = now + Duration::from_secs(2);
            let mut completed_by_probe = false;
            for d in downloads.iter_mut().filter(|d| d.status == "качается") {
                if download_file_is_ready(&d.path) {
                    d.status = "проверка".into();
                    completed_by_probe = true;
                    let path = d.path.clone();
                    let source = d.url.clone();
                    let scan_proxy = proxy.clone();
                    elog!("download completion callback was missed; starting system processing: {:?}", path);
                    std::thread::spawn(move || {
                        let result = crate::security::download_guard::register_download(&path, &source);
                        let status = match result {
                            Ok(()) => "готово".to_string(),
                            Err(e) => {
                                elog!("download security processing failed for {:?}: {e}", path);
                                if path.exists() { "не проверено".to_string() } else { "заблокировано".to_string() }
                            }
                        };
                        let _ = scan_proxy.send_event(Cmd::DownloadScanned(path, status));
                    });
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
        if dl_dirty.is_some_and(|t0| now >= t0 + HIST_SAVE_DELAY) {
            save_downloads(&downloads);
            dl_dirty = None;
        }

        // Экспериментальный монитор: суммируем Wist и всё дерево его WebView2-процессов.
        if settings.experimental_resources && now >= next_resource_sample {
            next_resource_sample = now + RESOURCE_SAMPLE_INTERVAL;
            use std::collections::HashSet;
            use sysinfo::{Pid, ProcessesToUpdate};
            let root = Pid::from_u32(std::process::id());
            // Обновляем список процессов, чтобы увидеть renderer/GPU/utility-потомков WebView2.
            resource_system.refresh_processes(ProcessesToUpdate::All, true);
            resource_system.refresh_memory();

            // Build the WebView2 child index once, then walk descendants from Wist.
            // The previous repeated full-process scans were O(processes × tree depth).
            let mut children = std::collections::HashMap::<Pid, Vec<Pid>>::new();
            for (pid, process) in resource_system.processes() {
                if process.name().to_string_lossy().eq_ignore_ascii_case("msedgewebview2.exe") {
                    if let Some(parent) = process.parent() {
                        children.entry(parent).or_default().push(*pid);
                    }
                }
            }
            let mut tracked = HashSet::from([root]);
            let mut pending = vec![root];
            while let Some(parent) = pending.pop() {
                if let Some(descendants) = children.get(&parent) {
                    for child in descendants {
                        if tracked.insert(*child) {
                            pending.push(*child);
                        }
                    }
                }
            }

            let mut total_cpu = 0.0f32;
            let mut total_memory = 0u64;
            let mut webview_processes = 0usize;
            let mut renderer_processes = 0usize;
            let mut gpu_processes = 0usize;
            for pid in &tracked {
                if let Some(process) = resource_system.process(*pid) {
                    total_cpu += process.cpu_usage();
                    total_memory = total_memory.saturating_add(process.memory());
                    if process.name().to_string_lossy().eq_ignore_ascii_case("msedgewebview2.exe") {
                        webview_processes += 1;
                        // Inspect argv in place: joining every command line allocates on each sample.
                        if process.cmd().iter().any(|arg| arg.to_string_lossy().eq_ignore_ascii_case("--type=renderer")) {
                            renderer_processes += 1;
                        }
                        if process.cmd().iter().any(|arg| arg.to_string_lossy().eq_ignore_ascii_case("--type=gpu-process")) {
                            gpu_processes += 1;
                        }
                    }
                }
            }
            let cpu_count = resource_system.cpus().len().max(1) as f32;
            let normalized_cpu = (total_cpu / cpu_count).clamp(0.0, 100.0);
            let available = resource_system.available_memory();
            let total = resource_system.total_memory();
            let pressure = memory_pressure_level(total, available);
            let mb = |bytes: u64| (bytes as f64 / 1_048_576.0).round() as u64;
            let data = json!({
                "cpu": normalized_cpu,
                "process_mb": mb(total_memory),
                "available_mb": mb(available),
                "total_mb": mb(total),
                "memory_pressure": pressure,
                "webview_processes": webview_processes,
                "renderer_processes": renderer_processes,
                "gpu_processes": gpu_processes,
                "processes_total": tracked.len(),
                "loaded_tabs": tabs.iter().filter(|t| t.view.is_some()).count(),
                "total_tabs": tabs.len(),
            });
            let script = format!(
                "window.setResourceMonitor&&window.setResourceMonitor({data});document.getElementById('resourceMonitor')?.classList.add('on')"
            );
            match ui.evaluate_script(&script) {
                Ok(()) => resource_monitor_visible = true,
                Err(error) if !resource_monitor_visible => {
                    elog!("resource monitor UI update failed: {error}");
                }
                Err(_) => {}
            }
            if let Some(o) = overlay.as_ref().filter(|o| o.kind == "resources" && !o.closing) { let _ = o.view.evaluate_script(&format!("window.setResourceMonitor&&window.setResourceMonitor({data})")); }
        } else if !settings.experimental_resources && resource_monitor_visible {
            let _ = ui.evaluate_script("window.setResourceMonitor&&window.setResourceMonitor(null)");
            resource_monitor_visible = false;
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
            next_sweep = now + sweep_interval(if settings.mem_saver { memory_pressure } else { 0 });
            // уничтожение webview может оборвать загрузку файла — в это время ничего не выгружаем
            let downloading = downloads.iter().any(|d| d.status == "качается");
            let idle = adaptive_idle_limit(&settings, free_until, if settings.mem_saver { memory_pressure } else { 0 });
            if !downloading && idle.is_some() {
                for t in tabs.iter_mut() {
                    if t.id == active || t.view.is_none() || !(is_web(&t.url) || is_start_url(&t.url)) {
                        continue;
                    }
                    if idle.is_none_or(|d| now.saturating_duration_since(t.last_active) < d) {
                        continue;
                    }
                    // Уже приостановленный WebView больше не нуждается в JS probe.
                    // Освобождаем его на следующем проходе, сохраняя URL и заголовок.
                    if t.suspended {
                        t.view = None;
                        t.suspended = false;
                        t.suspend_pending = false;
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
            if let Some(t0) = dl_dirty {
                wake = earlier(wake, t0 + HIST_SAVE_DELAY);
            }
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
            // Adaptive RAM Manager must get a guaranteed sampling wake-up.
            if settings.mem_saver {
                wake = earlier(wake, next_pressure_sample);
            }
            if settings.experimental_resources {
                wake = earlier(wake, next_resource_sample);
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

fn start_update_download(proxy: EventLoopProxy<Cmd>, url: String, cancel: Arc<AtomicBool>) {
    cancel.store(false, Ordering::Relaxed);
    let _ = proxy.send_event(Cmd::Ui("update-download-started".into()));
    std::thread::spawn(move || {
        let result = update::download_installer(
            &url,
            || cancel.load(Ordering::Relaxed),
            |received, total| {
                let _ = proxy.send_event(Cmd::Ui(format!(
                    "update-download-progress:{received}:{total}"
                )));
            },
        );
        match result {
            Ok(path) => {
                let _ = proxy.send_event(Cmd::Ui(format!(
                    "update-download-ready:{}",
                    path.to_string_lossy()
                )));
            }
            Err(error) if error == "Download cancelled" => {
                let _ = proxy.send_event(Cmd::Ui("update-download-cancelled".into()));
            }
            Err(error) => {
                elog!("update installer download failed: {error}");
                let _ = proxy.send_event(Cmd::Ui("update-download-error".into()));
            }
        }
    });
}

#[cfg(test)]
mod ram_manager_tests {
    use super::*;

    #[test]
    fn memory_pressure_uses_available_memory_and_percentage() {
        let total = 16 * 1024 * 1024 * 1024;
        assert_eq!(memory_pressure_level(total, 4 * 1024 * 1024 * 1024), 0);
        assert_eq!(memory_pressure_level(total, 2 * 1024 * 1024 * 1024), 1);
        assert_eq!(memory_pressure_level(total, 1024 * 1024 * 1024), 2);
    }

    #[test]
    fn sweep_interval_shortens_when_memory_pressure_rises() {
        assert_eq!(sweep_interval(0), SWEEP_EVERY);
        assert_eq!(sweep_interval(1), Duration::from_secs(30));
        assert_eq!(sweep_interval(2), Duration::from_secs(10));
    }
}
