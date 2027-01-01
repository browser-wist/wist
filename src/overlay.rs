use crate::settings::{overlay_bg, themed, Settings};
use crate::{Cmd, LEFT_W, MU_W, PW_W, RIGHT_W, TOP_H};
use std::time::Instant;
use tao::{
    dpi::{LogicalPosition, LogicalSize},
    event_loop::EventLoopProxy,
    window::Window,
};
use wry::{http::Request, Rect, WebContext, WebView, WebViewBuilder};

const OVERLAY: &str = include_str!("pages/overlay.html");
pub(crate) struct Overlay {
    pub(crate) kind: &'static str, // "" (простаивает, скрыт) | "history" | "bookmarks" | "bookmark"
    pub(crate) id: u32,            // номер открытия: отсекает устаревшие таймеры закрытия
    pub(crate) closing: bool,      // идёт анимация закрытия
    pub(crate) shown: bool,        // показан ли (показываем только после готовой вёрстки)
    pub(crate) view: WebView,
    pub(crate) h: f64,
    pub(crate) last_used: Instant, // последнее «касание»: наведение, открытие или закрытие
}

// Мгновенно прячет оверлей (без анимации), webview остаётся жить
pub(crate) fn hide_overlay(o: &mut Option<Overlay>) {
    if let Some(o) = o.as_mut() {
        o.last_used = Instant::now();
        if !o.kind.is_empty() || o.shown {
            o.kind = "";
            o.closing = false;
            o.shown = false;
            let _ = o.view.set_visible(false);
        }
    }
}

// Закрывает музыкальную панель, если ни одно мини-приложение не воспроизводит звук.
// Запускает плавное закрытие: страница оверлея гасит себя, а через ~150 мс окно прячется
pub(crate) fn begin_close_overlay(o: &mut Overlay, proxy: &EventLoopProxy<Cmd>) {
    if o.closing {
        return;
    }
    o.closing = true;
    let _ = o.view.evaluate_script("document.body.classList.add('out')");
    let p = proxy.clone();
    let id = o.id;
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(150));
        let _ = p.send_event(Cmd::Ui(format!("overlay-drop:{id}")));
    });
}

const HIST_W: f64 = 340.0;
const BM_W: f64 = 300.0;
const BK_W: f64 = 330.0;

use std::sync::atomic::{AtomicU8, Ordering};
static AUTOHIDE: AtomicU8 = AtomicU8::new(2);
// (start, from, target, active)
static ANIM: std::sync::Mutex<(Option<std::time::Instant>, f64, f64, bool)> =
    std::sync::Mutex::new((None, 0.0, 0.0, false));
const ANIM_MS: f64 = 220.0;

fn progress(a: &(Option<std::time::Instant>, f64, f64, bool)) -> f64 {
    let Some(t0) = a.0 else { return a.2 };
    let x = (t0.elapsed().as_secs_f64() * 1000.0 / ANIM_MS).min(1.0);
    a.1 + (a.2 - a.1) * (1.0 - (1.0 - x).powi(3))
}
pub(crate) fn anim_tick() -> bool {
    let mut a = ANIM.lock().unwrap();
    if !a.3 {
        return false;
    }
    if a.0
        .is_none_or(|t| t.elapsed().as_secs_f64() * 1000.0 >= ANIM_MS)
    {
        a.3 = false;
    }
    true
}

pub(crate) fn autohide() -> bool {
    if AUTOHIDE.load(Ordering::Relaxed) == 2 {
        let on = crate::storage::load("autohide.txt")
            .iter()
            .any(|m| m.title == "1");
        AUTOHIDE.store(on as u8, Ordering::Relaxed);
    }
    AUTOHIDE.load(Ordering::Relaxed) == 1
}
pub(crate) fn set_autohide(on: bool) {
    AUTOHIDE.store(on as u8, Ordering::Relaxed);
    crate::storage::save(
        "autohide.txt",
        &[crate::Mark {
            url: "autohide".into(),
            title: if on { "1" } else { "0" }.into(),
        }],
    );
}
pub(crate) fn set_revealed(on: bool) {
    let mut a = ANIM.lock().unwrap();
    let to = if on { 1.0 } else { 0.0 };
    if a.2 == to {
        return;
    }
    let from = progress(&a);
    *a = (Some(std::time::Instant::now()), from, to, true);
}
pub(crate) fn panel_metrics(s: &Settings) -> (f64, f64, f64) {
    if autohide() && !s.icon_editing {
        let p = progress(&ANIM.lock().unwrap());
        let mix = |full: f64| 8.0 + (full - 8.0) * p;
        let l = if s.tabs_pos == "left" {
            mix(LEFT_W)
        } else {
            0.0
        };
        let r = if s.marks_pos == "right" {
            mix(RIGHT_W)
        } else {
            0.0
        };
        let t = TOP_H
            + if s.tabs_pos == "top" { 32.0 } else { 0.0 }
            + if s.marks_pos == "top" { 32.0 } else { 0.0 };
        return (l, r, mix(t));
    }
    let left_w = if s.tabs_pos == "left" { LEFT_W } else { 0.0 };
    let right_w = if s.marks_pos == "right" { RIGHT_W } else { 0.0 };
    let top_h = TOP_H
        + if s.tabs_pos == "top" { 32.0 } else { 0.0 }
        + if s.marks_pos == "top" { 32.0 } else { 0.0 };
    (left_w, right_w, top_h)
}

pub(crate) fn clamp_overlay_h(window: &Window, kind: &str, h: f64, s: &Settings) -> f64 {
    let wh = window.inner_size().height as f64 / window.scale_factor();
    let (_, _, top_h) = panel_metrics(s);
    let max: f64 = if kind == "history" { 420.0 } else { 600.0 };
    let max = max.min(wh - top_h - 20.0).max(40.0);
    h.clamp(40.0, max)
}

pub(crate) fn overlay_rect(window: &Window, kind: &str, h: f64, s: &Settings) -> Rect {
    let sz = window.inner_size();
    let k = window.scale_factor();
    let (w, wh) = (sz.width as f64 / k, sz.height as f64 / k);
    let (left_w, right_w, top_h) = panel_metrics(s);
    let anchor = if kind == "music" {
        *MUSIC_ANCHOR.lock().unwrap()
    } else {
        None
    };
    let (x, y, ow) = if let Some((bx, by, bw, bh)) = anchor {
        // Open next to the player button, towards the middle of the window.
        let x = if bx + bw <= left_w + 1.0 {
            left_w + 8.0
        } else if right_w > 0.0 && bx >= w - right_w - 1.0 {
            w - right_w - 8.0 - MU_W
        } else if bx + bw / 2.0 < w / 2.0 {
            bx
        } else {
            bx + bw - MU_W
        };
        let y = if by + bh / 2.0 < wh / 2.0 {
            if by + bh <= top_h + 1.0 {
                top_h + 6.0
            } else {
                by
            }
        } else {
            by + bh - h
        };
        (x.min(w - MU_W - 4.0), y.min(wh - h - 4.0), MU_W)
    } else if kind == "history" {
        (left_w + 8.0, wh - 14.0 - h, HIST_W)
    } else {
        let mw = match kind {
            "bookmark" => BK_W,
            "music" => MU_W,
            "resources" => 360.0,
            "pw" => PW_W,
            _ => BM_W,
        };
        (w - right_w - 8.0 - mw, top_h + 6.0, mw)
    };
    Rect {
        position: LogicalPosition::new(x.max(0.0), y.max(0.0)).into(),
        size: LogicalSize::new(ow, h).into(),
    }
}
pub(crate) fn create_overlay(
    window: &Window,
    proxy: &EventLoopProxy<Cmd>,
    s: &Settings,
    ctx: &mut WebContext,
) -> Overlay {
    let p = proxy.clone();
    let h = 480.0;
    let view = WebViewBuilder::with_web_context(ctx)
        .with_bounds(overlay_rect(window, "bookmarks", h, s))
        .with_background_color(overlay_bg(s))
        .with_visible(false)
        .with_focused(false) // пустой скрытый оверлей не должен красть фокус у страницы
        .with_navigation_handler(crate::internal_ui_navigation)
        .with_html(themed(OVERLAY, s))
        .with_ipc_handler(move |req: Request<String>| {
            let _ = p.send_event(Cmd::Ui(req.into_body()));
        })
        .build_as_child(window)
        .expect("не создался оверлей");
    Overlay {
        kind: "",
        id: 0,
        closing: false,
        shown: false,
        view,
        h,
        last_used: Instant::now(),
    }
}

// Открывает всплывашку нужного вида (то же, что делает сообщение "overlay", но для наведения мышью)
pub(crate) fn open_overlay(
    kind: &'static str,
    overlay: &mut Option<Overlay>,
    seq: &mut u32,
    window: &Window,
    proxy: &EventLoopProxy<Cmd>,
    s: &Settings,
    ctx: &mut WebContext,
) {
    if overlay.is_none() {
        *overlay = Some(create_overlay(window, proxy, s, ctx));
    }
    *seq += 1;
    if let Some(o) = overlay.as_mut() {
        o.id = *seq;
        o.last_used = Instant::now();
        o.kind = kind;
        o.closing = false;
        o.shown = false;
        let _ = o.view.set_visible(false);
        let start_h = match kind {
            "history" => 420.0,
            "music" => 128.0,
            _ => 480.0,
        };
        o.h = clamp_overlay_h(window, kind, start_h, s);
        let _ = o.view.set_bounds(overlay_rect(window, kind, o.h, s));
        let _ = o.view.evaluate_script(&format!("setKind('{kind}')"));
    }
}

// Какое мини-приложение сейчас «источник» музыки: последнее начавшее играть, иначе любое с треком

static LEFT_AT: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);

// Autohide: poll the system cursor instead of relying on webview mouse events.
pub(crate) fn poll_cursor(window: &Window, s: &Settings, menu_open: bool) {
    #[repr(C)]
    struct Point {
        x: i32,
        y: i32,
    }
    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetCursorPos(p: *mut Point) -> i32;
    }
    let mut p = Point { x: 0, y: 0 };
    if unsafe { GetCursorPos(&mut p) } == 0 {
        return;
    }
    let Ok(origin) = window.inner_position() else {
        return;
    };
    let size = window.inner_size();
    let k = window.scale_factor();
    let (x, y) = ((p.x - origin.x) as f64 / k, (p.y - origin.y) as f64 / k);
    let (w, h) = (size.width as f64 / k, size.height as f64 / k);
    let shown = ANIM.lock().unwrap().2 > 0.5;
    let left = s.tabs_pos == "left";
    let right = s.marks_pos == "right";
    let top = TOP_H
        + if s.tabs_pos == "top" { 32.0 } else { 0.0 }
        + if s.marks_pos == "top" { 32.0 } else { 0.0 };
    // Small overshoot past the window edge still counts.
    let inside = x >= -12.0 && y >= -12.0 && x <= w + 12.0 && y <= h + 12.0;
    let zt = if shown { top + 8.0 } else { 16.0 };
    let zl = if shown { LEFT_W + 8.0 } else { 16.0 };
    let zr = if shown { RIGHT_W + 8.0 } else { 16.0 };
    let hit = inside && (y <= zt || (left && x <= zl) || (right && x >= w - zr));
    let mut away = LEFT_AT.lock().unwrap();
    if hit || (shown && menu_open) {
        *away = None;
        set_revealed(true);
    } else if away
        .get_or_insert_with(std::time::Instant::now)
        .elapsed()
        .as_millis()
        >= 450
    {
        set_revealed(false);
    }
}
// Player button rectangle in logical pixels, reported by the panel UI.
static MUSIC_ANCHOR: std::sync::Mutex<Option<(f64, f64, f64, f64)>> = std::sync::Mutex::new(None);
pub(crate) fn set_music_anchor(arg: &str) {
    let v: Vec<f64> = arg.split(',').filter_map(|p| p.parse().ok()).collect();
    if let [x, y, w, h] = v[..] {
        *MUSIC_ANCHOR.lock().unwrap() = Some((x, y, w, h));
    }
}
