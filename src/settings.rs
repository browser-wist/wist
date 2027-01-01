use crate::storage::{data_dir, load, save, Mark};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::{mpsc, OnceLock};
use std::time::Duration;
use tao::window::Theme;

const DEFAULT_HISTORY_LIMIT: usize = 500;
const DEFAULT_ACCENT: &str = "#d71921";
const THEME_MARK: &str = "/*__THEME__*/";
const START: &str = include_str!("pages/start.html");
pub(crate) struct Settings {
    pub(crate) search: String, // google | ddg | brave
    pub(crate) history_limit: usize,
    pub(crate) theme: String,    // dark | light
    pub(crate) accent: String,   // #rrggbb
    pub(crate) ui_color: String, // "" = стандартный, иначе #rrggbb: оттенок фона панелей и окон
    pub(crate) grad_on: bool,    // градиентный фон интерфейса
    pub(crate) grad_a: String,
    pub(crate) grad_b: String,
    pub(crate) grad_angle: u16,              // 0..=360
    pub(crate) grad_str: u8, // 10..=100: насколько цвета градиента перекрывают базовый фон
    pub(crate) tab_idle: u32, // минут без открытия до выгрузки вкладки; 0 = никогда
    pub(crate) mem_saver: bool, // экономный режим движка (флаги WebView2, нужен перезапуск)
    pub(crate) experimental_resources: bool, // экспериментальный монитор ресурсов
    pub(crate) music_vol: u8, // громкость мини-плеера, 0..=100
    pub(crate) tabs_pos: String, // left | top
    pub(crate) marks_pos: String, // right | top
    pub(crate) icon_layout: String,
    pub(crate) icon_scale: u8,
    pub(crate) icon_editing: bool,
    pub(crate) show_logo: bool,
    pub(crate) show_clock: bool,
    pub(crate) show_date: bool,
    pub(crate) show_search: bool,
    pub(crate) wallpaper: String, // filename inside %APPDATA%\\Wist\\wallpapers
    pub(crate) window_x: Option<i32>,
    pub(crate) window_y: Option<i32>,
    pub(crate) window_width: u32,
    pub(crate) window_height: u32,
    pub(crate) window_maximized: bool,
    pub(crate) data_dir: String, // только для показа в настройках, на диск не пишется
}

pub(crate) fn valid_icon_layout(value: &str) -> bool {
    const ITEMS: [&str; 12] = [
        "brand",
        "downloads",
        "history",
        "back",
        "forward",
        "reload",
        "spotify",
        "yandex",
        "music",
        "menu",
        "bookmark",
        "address",
    ];
    let zones: Vec<&str> = value.split('|').collect();
    if zones.len() != 7 {
        return false;
    }
    let items: Vec<&str> = zones
        .iter()
        .flat_map(|z| z.split(',').filter(|x| !x.is_empty()))
        .collect();
    items.len() == ITEMS.len()
        && ITEMS
            .iter()
            .all(|item| items.iter().filter(|x| **x == *item).count() == 1)
        && items.iter().all(|x| ITEMS.contains(x))
}

pub(crate) fn load_settings() -> Settings {
    let mut s = Settings {
        search: "google".into(),
        history_limit: DEFAULT_HISTORY_LIMIT,
        theme: "dark".into(),
        accent: DEFAULT_ACCENT.into(),
        ui_color: String::new(),
        grad_on: false,
        grad_a: "#2563eb".into(),
        grad_b: "#9333ea".into(),
        grad_angle: 135,
        grad_str: 55,
        tab_idle: 5,
        mem_saver: false,
        experimental_resources: false,
        music_vol: 70,
        tabs_pos: "left".into(),
        marks_pos: "right".into(),
        icon_layout: "brand|back,forward,reload,address,spotify,yandex,music|bookmark|downloads|history||menu".into(),
        icon_scale: 30,
        icon_editing: false,
        show_logo: true,
        show_clock: true,
        show_date: true,
        show_search: true,
        wallpaper: String::new(),
        window_x: None,
        window_y: None,
        window_width: 1280,
        window_height: 820,
        window_maximized: false,
        data_dir: data_dir()
            .map(|d| d.display().to_string())
            .unwrap_or_default(),
    };
    // settings.txt в том же формате "ключ\tзначение", что и закладки
    for m in load("settings.txt") {
        match m.url.as_str() {
            "search" if ["google", "ddg", "brave"].contains(&m.title.as_str()) => {
                s.search = m.title
            }
            "search" => s.search = "google".into(),
            "history_limit" => {
                if let Ok(n) = m.title.parse::<usize>() {
                    s.history_limit = n.clamp(1, 10_000);
                }
            }
            "theme" if m.title == "dark" || m.title == "light" => s.theme = m.title,
            "accent" if valid_hex(&m.title) => s.accent = m.title.to_lowercase(),
            "ui_color" if m.title.is_empty() || valid_hex(&m.title) => {
                s.ui_color = m.title.to_lowercase()
            }
            "tab_idle" => {
                if let Ok(n) = m.title.parse::<u32>() {
                    s.tab_idle = n.min(240);
                }
            }
            "mem_saver" => s.mem_saver = m.title == "1",
            "experimental_resources" => s.experimental_resources = m.title == "1",
            "tabs_pos" if m.title == "left" || m.title == "top" => s.tabs_pos = m.title,
            "marks_pos" if m.title == "right" || m.title == "top" => s.marks_pos = m.title,
            "icon_layout" if valid_icon_layout(&m.title) => s.icon_layout = m.title,
            "icon_scale" => {
                if let Ok(n) = m.title.parse::<u8>() {
                    s.icon_scale = n.clamp(24, 42);
                }
            }
            "icon_editing" => s.icon_editing = m.title == "1",
            "show_logo" => s.show_logo = m.title != "0",
            "show_clock" => s.show_clock = m.title != "0",
            "show_date" => s.show_date = m.title != "0",
            "show_search" => s.show_search = m.title != "0",
            "wallpaper" => s.wallpaper = m.title,
            "window_x" => s.window_x = m.title.parse::<i32>().ok(),
            "window_y" => s.window_y = m.title.parse::<i32>().ok(),
            "window_width" => {
                if let Ok(n) = m.title.parse::<u32>() {
                    s.window_width = n.clamp(720, 7680);
                }
            }
            "window_height" => {
                if let Ok(n) = m.title.parse::<u32>() {
                    s.window_height = n.clamp(480, 4320);
                }
            }
            "window_maximized" => s.window_maximized = m.title == "1",
            "music_vol" => {
                if let Ok(n) = m.title.parse::<u8>() {
                    s.music_vol = n.min(100);
                }
            }
            "grad_on" => s.grad_on = m.title == "1",
            "grad_a" if valid_hex(&m.title) => s.grad_a = m.title.to_lowercase(),
            "grad_b" if valid_hex(&m.title) => s.grad_b = m.title.to_lowercase(),
            "grad_angle" => {
                if let Ok(n) = m.title.parse::<u16>() {
                    s.grad_angle = n.min(360);
                }
            }
            "grad_str" => {
                if let Ok(n) = m.title.parse::<u8>() {
                    s.grad_str = n.clamp(10, 100);
                }
            }
            _ => {}
        }
    }
    s
}

pub(crate) fn save_settings(s: &Settings) {
    let kv = |k: &str, v: String| Mark {
        url: k.into(),
        title: v,
    };
    save(
        "settings.txt",
        &[
            kv("search", s.search.clone()),
            kv("history_limit", s.history_limit.to_string()),
            kv("theme", s.theme.clone()),
            kv("accent", s.accent.clone()),
            kv("ui_color", s.ui_color.clone()),
            kv("tab_idle", s.tab_idle.to_string()),
            kv("mem_saver", if s.mem_saver { "1" } else { "0" }.to_string()),
            kv(
                "experimental_resources",
                if s.experimental_resources { "1" } else { "0" }.to_string(),
            ),
            kv("music_vol", s.music_vol.to_string()),
            kv("tabs_pos", s.tabs_pos.clone()),
            kv("marks_pos", s.marks_pos.clone()),
            kv("icon_layout", s.icon_layout.clone()),
            kv("icon_scale", s.icon_scale.to_string()),
            kv(
                "icon_editing",
                if s.icon_editing { "1" } else { "0" }.to_string(),
            ),
            kv("show_logo", if s.show_logo { "1" } else { "0" }.to_string()),
            kv(
                "show_clock",
                if s.show_clock { "1" } else { "0" }.to_string(),
            ),
            kv("show_date", if s.show_date { "1" } else { "0" }.to_string()),
            kv(
                "show_search",
                if s.show_search { "1" } else { "0" }.to_string(),
            ),
            kv("wallpaper", s.wallpaper.clone()),
            kv(
                "window_x",
                s.window_x
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| "none".into()),
            ),
            kv(
                "window_y",
                s.window_y
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| "none".into()),
            ),
            kv("window_width", s.window_width.to_string()),
            kv("window_height", s.window_height.to_string()),
            kv(
                "window_maximized",
                if s.window_maximized { "1" } else { "0" }.to_string(),
            ),
            kv("grad_on", if s.grad_on { "1" } else { "0" }.to_string()),
            kv("grad_a", s.grad_a.clone()),
            kv("grad_b", s.grad_b.clone()),
            kv("grad_angle", s.grad_angle.to_string()),
            kv("grad_str", s.grad_str.to_string()),
        ],
    );
}

// ---------- тема и акцентный цвет ----------
const DARK_VARS: &str = "--bg:#0a0a0a;--bg0:#050505;--panel:#090909;--card:#101010;--s1:#0e0e0e;--s2:#151515;--s3:#1f1f1f;\
--ln3:#1a1a1a;--line:#242424;--bd:#303030;--bd2:#3a3a3a;--lo:#666;--muted:#777;--mid:#999;--tx:#ddd;--hi:#f4f4f4;--text:#f4f4f4;\
--logo:#fff;--gap:#000;--dg-bg:#2a0b0e;--dg-bd:#7a1d22;--dg-tx:#ff7b82;--ok-bd:#2d5a36;--ok-tx:#e8f5eb;\
--track:rgba(255,255,255,.12);--scrim:rgba(5,5,5,.45);";
const LIGHT_VARS: &str = "--bg:#f2f2f5;--bg0:#ffffff;--panel:#f7f7f9;--card:#ffffff;--s1:#ffffff;--s2:#efeff3;--s3:#e4e4ea;\
--ln3:#ececf0;--line:#dcdce2;--bd:#cfcfd7;--bd2:#bcbcc6;--lo:#8a8a96;--muted:#70707c;--mid:#5a5a66;--tx:#2c2c34;--hi:#0f0f14;--text:#15151a;\
--logo:#111114;--gap:#e6e6eb;--dg-bg:#fdeaea;--dg-bd:#e3a3a7;--dg-tx:#c0262d;--ok-bd:#86c595;--ok-tx:#1d6b34;\
--track:rgba(0,0,0,.12);--scrim:rgba(240,240,244,.55);";

pub(crate) fn valid_hex(s: &str) -> bool {
    s.len() == 7 && s.starts_with('#') && s[1..].chars().all(|c| c.is_ascii_hexdigit())
}

fn rgb_of(hex: &str) -> (u8, u8, u8) {
    let p = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).unwrap_or(0);
    (p(1), p(3), p(5))
}

// цвет текста поверх акцента: белый или почти чёрный — что контрастнее
fn on_accent(hex: &str) -> &'static str {
    let f = |c: u8| {
        let x = c as f64 / 255.0;
        if x <= 0.03928 {
            x / 12.92
        } else {
            ((x + 0.055) / 1.055).powf(2.4)
        }
    };
    let (r, g, b) = rgb_of(hex);
    let l = 0.2126 * f(r) + 0.7152 * f(g) + 0.0722 * f(b);
    let on_white = 1.05 / (l + 0.05);
    let on_black = (l + 0.05) / 0.0515;
    if on_black > on_white {
        "#050505"
    } else {
        "#ffffff"
    }
}

fn is_light(s: &Settings) -> bool {
    s.theme == "light"
}

// Насколько (в %) цвет интерфейса подмешивается в каждую поверхность базовой темы
const SURFACE_TINT: &[(&str, u8)] = &[
    ("gap", 12),
    ("bg0", 12),
    ("bg", 14),
    ("panel", 14),
    ("card", 16),
    ("s1", 16),
    ("s2", 21),
    ("s3", 27),
    ("ln3", 18),
    ("line", 24),
    ("bd", 30),
    ("bd2", 34),
];

fn var_val(vars: &str, key: &str) -> Option<String> {
    let pat = format!("--{key}:");
    let i = vars.find(&pat)?;
    let rest = &vars[i + pat.len()..];
    let end = rest.find(';')?;
    Some(rest[..end].to_string())
}

// Принимает настройки "внешнего вида" кроме темы/акцента. true — ключ распознан и применён.
fn appearance(s: &Settings) -> Vec<Mark> {
    let kv = |k: &str, v: String| Mark {
        url: k.into(),
        title: v,
    };
    vec![
        kv("theme", s.theme.clone()),
        kv("accent", s.accent.clone()),
        kv("ui_color", s.ui_color.clone()),
        kv("grad_a", s.grad_a.clone()),
        kv("grad_b", s.grad_b.clone()),
        kv("grad_angle", s.grad_angle.to_string()),
        kv("grad_str", s.grad_str.to_string()),
        kv("grad_on", if s.grad_on { "1" } else { "0" }.to_string()),
        kv("tabs_pos", s.tabs_pos.clone()),
        kv("marks_pos", s.marks_pos.clone()),
        kv("icon_layout", s.icon_layout.clone()),
        kv("icon_scale", s.icon_scale.to_string()),
        kv("font", crate::fonts::current()),
    ]
}

pub(crate) fn presets(s: &Settings) -> Vec<serde_json::Value> {
    let now = appearance(s);
    load("presets.txt")
        .iter()
        .map(|p| {
            let saved = load(&format!("preset{}.txt", p.url));
            let on = now
                .iter()
                .all(|a| match saved.iter().find(|b| a.url == b.url) {
                    Some(b) => a.title == b.title,
                    None => a.url == "font",
                });
            serde_json::json!({ "id": p.url, "name": p.title, "on": on })
        })
        .collect()
}

pub(crate) fn preset_new(s: &Settings, name: &str) {
    let mut list = load("presets.txt");
    let name: String = name
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(24)
        .collect();
    if list.len() >= 5 || name.is_empty() {
        return;
    }
    let Some(id) = (1..=5)
        .map(|n| n.to_string())
        .find(|n| list.iter().all(|p| &p.url != n))
    else {
        return;
    };
    save(&format!("preset{id}.txt"), &appearance(s));
    list.push(Mark {
        url: id,
        title: name,
    });
    save("presets.txt", &list);
}

pub(crate) fn preset_delete(id: &str) {
    let mut list = load("presets.txt");
    list.retain(|p| p.url != id);
    save("presets.txt", &list);
}

pub(crate) fn preset_rename(id: &str, name: &str) {
    let mut list = load("presets.txt");
    let name: String = name
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(24)
        .collect();
    if name.is_empty() {
        return;
    }
    for p in list.iter_mut().filter(|p| p.url == id) {
        p.title = name.clone();
    }
    save("presets.txt", &list);
}
pub(crate) fn load_preset(s: &mut Settings, n: u8) -> bool {
    let items = load(&format!("preset{n}.txt"));
    for m in &items {
        let v = m.title.clone();
        match m.url.as_str() {
            "theme" if v == "dark" || v == "light" => s.theme = v,
            "accent" if valid_hex(&v) => s.accent = v,
            "tabs_pos" if v == "left" || v == "top" => s.tabs_pos = v,
            "marks_pos" if v == "right" || v == "top" => s.marks_pos = v,
            "icon_layout" if valid_icon_layout(&v) => s.icon_layout = v,
            "font" => crate::fonts::set(&v),
            "icon_scale" => {
                if let Ok(x) = v.parse::<u8>() {
                    s.icon_scale = x.clamp(24, 42);
                }
            }
            k => {
                set_look(s, k, &v);
            }
        }
    }
    !items.is_empty()
}
pub(crate) fn set_look(s: &mut Settings, key: &str, val: &str) -> bool {
    match key {
        "ui_color" if val.is_empty() || valid_hex(val) => s.ui_color = val.to_lowercase(),
        "grad_on" if val == "0" || val == "1" => s.grad_on = val == "1",
        "grad_a" if valid_hex(val) => s.grad_a = val.to_lowercase(),
        "grad_b" if valid_hex(val) => s.grad_b = val.to_lowercase(),
        "grad_angle" => match val.parse::<u16>() {
            Ok(n) => s.grad_angle = n.min(360),
            Err(_) => return false,
        },
        "grad_str" => match val.parse::<u8>() {
            Ok(n) => s.grad_str = n.clamp(10, 100),
            Err(_) => return false,
        },
        // готовый градиент одним сообщением: "#цвет1,#цвет2,угол"
        "grad" => {
            let p: Vec<&str> = val.split(',').collect();
            if p.len() != 3 || !valid_hex(p[0]) || !valid_hex(p[1]) {
                return false;
            }
            let Ok(angle) = p[2].parse::<u16>() else {
                return false;
            };
            s.grad_a = p[0].to_lowercase();
            s.grad_b = p[1].to_lowercase();
            s.grad_angle = angle.min(360);
            s.grad_on = true;
        }
        _ => return false,
    }
    true
}

// CSS-переменные цвета интерфейса и градиента (идут после базовой палитры темы)
fn look_css(s: &Settings, vars: &str) -> String {
    let mut out = String::new();
    if valid_hex(&s.ui_color) {
        out.push_str(&format!("--ui:{};", s.ui_color));
        for (key, pct) in SURFACE_TINT {
            if let Some(base) = var_val(vars, key) {
                out.push_str(&format!(
                    "--{key}:color-mix(in srgb,var(--ui) {pct}%,{base});"
                ));
            }
        }
    }
    if s.grad_on && valid_hex(&s.grad_a) && valid_hex(&s.grad_b) {
        // --ui-bg — сам фон; --rail — полупрозрачные панели, чтобы градиент просвечивал
        out.push_str(&format!(
            "--ui-bg:linear-gradient({}deg,color-mix(in srgb,{} {st}%,var(--gap)),color-mix(in srgb,{} {st}%,var(--gap)));\
--rail:color-mix(in srgb,var(--panel) 55%,transparent);",
            s.grad_angle, s.grad_a, s.grad_b, st = s.grad_str
        ));
    }
    out
}

fn theme_css(s: &Settings) -> String {
    theme_vars(s) + &crate::fonts::css()
}

fn theme_vars(s: &Settings) -> String {
    let accent = if valid_hex(&s.accent) {
        s.accent.as_str()
    } else {
        DEFAULT_ACCENT
    };
    let vars = if is_light(s) { LIGHT_VARS } else { DARK_VARS };
    format!(
        ":root{{color-scheme:{};{}{}--accent:{};--on-accent:{};\
--ac-bg:color-mix(in srgb,var(--accent) 14%,var(--bg0));\
--ac-bd:color-mix(in srgb,var(--accent) 42%,var(--bg0));}}",
        if is_light(s) { "light" } else { "dark" },
        vars,
        look_css(s, vars),
        accent,
        on_accent(accent),
    )
}

pub(crate) fn themed(html: &str, s: &Settings) -> String {
    html.replace(THEME_MARK, &theme_css(s))
        .replace("__WIST_VERSION__", env!("CARGO_PKG_VERSION"))
}

pub(crate) fn wallpaper_path(s: &Settings) -> Option<PathBuf> {
    if s.wallpaper.is_empty() {
        return None;
    }
    data_dir().map(|d| d.join("wallpapers").join(&s.wallpaper))
}

static WALLPAPER_SERVER: OnceLock<Option<(String, mpsc::Sender<Option<PathBuf>>)>> =
    OnceLock::new();

fn serve_wallpaper(mut stream: TcpStream, file: Option<&std::path::Path>) {
    let mut req = [0u8; 2048];
    let n = stream.read(&mut req).unwrap_or(0);
    let request = String::from_utf8_lossy(&req[..n]);
    let Some(file) = file else {
        let _ = stream
            .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        return;
    };
    let Ok(bytes) = std::fs::read(file) else {
        let _ = stream
            .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        return;
    };
    if bytes.is_empty() {
        let _ = stream.write_all(
            b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        );
        return;
    }
    let mime = match file
        .extension()
        .and_then(|x| x.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "gif" => "image/gif",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "webm" => "video/webm",
        _ => "video/mp4",
    };
    let range = request.lines().find_map(|line| {
        let value = line
            .strip_prefix("Range: bytes=")
            .or_else(|| line.strip_prefix("range: bytes="))?;
        let (a, b) = value.trim().split_once('-')?;
        let start = a.parse::<usize>().ok()?;
        let end = if b.is_empty() {
            bytes.len() - 1
        } else {
            b.parse::<usize>().ok()?
        };
        Some((
            start.min(bytes.len() - 1),
            end.min(bytes.len() - 1).max(start.min(bytes.len() - 1)),
        ))
    });
    let (start, end, status) = range.map_or((0, bytes.len() - 1, "200 OK"), |(a, b)| {
        (a, b, "206 Partial Content")
    });
    let body = &bytes[start..=end];
    let mut head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nAccept-Ranges: bytes\r\nAccess-Control-Allow-Origin: *\r\nCache-Control: no-store\r\nConnection: close\r\n",
        body.len()
    );
    if status == "206 Partial Content" {
        head.push_str(&format!(
            "Content-Range: bytes {start}-{end}/{}\r\n",
            bytes.len()
        ));
    }
    head.push_str("\r\n");
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(body);
}
pub(crate) fn wallpaper_server(path: Option<PathBuf>) -> Option<String> {
    let (url, tx) = WALLPAPER_SERVER
        .get_or_init(|| {
            let listener = TcpListener::bind("127.0.0.1:0").ok()?;
            listener.set_nonblocking(true).ok()?;
            let port = listener.local_addr().ok()?.port();
            let (tx, rx) = mpsc::channel::<Option<PathBuf>>();
            std::thread::spawn(move || {
                let mut current: Option<PathBuf> = None;
                loop {
                    while let Ok(next) = rx.try_recv() {
                        current = next;
                    }
                    match listener.accept() {
                        Ok((stream, _)) => serve_wallpaper(stream, current.as_deref()),
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(40))
                        }
                        Err(_) => std::thread::sleep(Duration::from_millis(100)),
                    }
                }
            });
            Some((format!("http://127.0.0.1:{port}/wallpaper"), tx))
        })
        .as_ref()?;
    let _ = tx.send(path);
    Some(url.clone())
}

fn wallpaper_markup(s: &Settings) -> (String, bool) {
    let Some(path) = wallpaper_path(s).filter(|p| p.is_file()) else {
        let _ = wallpaper_server(None);
        return (String::new(), false);
    };
    let Some(url) = wallpaper_server(Some(path.clone())) else {
        return (String::new(), false);
    };
    let ext = path
        .extension()
        .and_then(|x| x.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let markup = if ["gif", "png", "jpg", "jpeg", "webp"].contains(&ext.as_str()) {
        format!("<img src=\"{url}\" alt=\"\">")
    } else {
        let mime = if ext == "webm" {
            "video/webm"
        } else {
            "video/mp4"
        };
        format!(
            "<video autoplay muted loop playsinline><source src=\"{url}\" type=\"{mime}\"></video>"
        )
    };
    (markup, true)
}
pub(crate) fn theme_js(s: &Settings) -> String {
    let css = serde_json::to_string(&theme_css(s)).unwrap_or_else(|_| "\"\"".into());
    format!(
        "(()=>{{let e=document.getElementById('wist-theme');if(!e){{e=document.createElement('style');e.id='wist-theme';document.head.appendChild(e)}}e.textContent={css};let b=document.body;if(b){{b.classList.toggle('no-logo',!{});b.classList.toggle('no-clock',!{});b.classList.toggle('no-date',!{});b.classList.toggle('no-search',!{});b.classList.toggle('empty-start',!({}||{}||{}||{}));}}}})()",
        s.show_logo, s.show_clock, s.show_date, s.show_search,
        s.show_logo, s.show_clock, s.show_date, s.show_search
    )
}
fn mix_rgb(a: (u8, u8, u8), b: (u8, u8, u8), share_a: f64) -> (u8, u8, u8) {
    let f = |x: u8, y: u8| (x as f64 * share_a + y as f64 * (1.0 - share_a)).round() as u8;
    (f(a.0, b.0), f(a.1, b.1), f(a.2, b.2))
}

// Подложка окна под цвет интерфейса (чтобы при ресайзе и первой отрисовке не мелькал чужой цвет)
fn tinted_bg(s: &Settings, neutral: (u8, u8, u8), pct: f64, use_grad: bool) -> (u8, u8, u8, u8) {
    let (c, share) = if use_grad && s.grad_on && valid_hex(&s.grad_a) && valid_hex(&s.grad_b) {
        (
            mix_rgb(rgb_of(&s.grad_a), rgb_of(&s.grad_b), 0.5),
            s.grad_str as f64 / 100.0,
        )
    } else if valid_hex(&s.ui_color) {
        (rgb_of(&s.ui_color), pct)
    } else {
        return (neutral.0, neutral.1, neutral.2, 255);
    };
    let m = mix_rgb(c, neutral, share);
    (m.0, m.1, m.2, 255)
}

pub(crate) fn main_bg(s: &Settings) -> (u8, u8, u8, u8) {
    tinted_bg(
        s,
        if is_light(s) {
            (230, 230, 235)
        } else {
            (0, 0, 0)
        },
        0.12,
        true,
    )
}
pub(crate) fn overlay_bg(s: &Settings) -> (u8, u8, u8, u8) {
    tinted_bg(
        s,
        if is_light(s) {
            (255, 255, 255)
        } else {
            (14, 14, 14)
        },
        0.16,
        false,
    )
}
pub(crate) fn settings_bg(s: &Settings) -> (u8, u8, u8, u8) {
    tinted_bg(
        s,
        if is_light(s) {
            (242, 242, 245)
        } else {
            (10, 10, 10)
        },
        0.14,
        true,
    )
}
pub(crate) fn win_theme(s: &Settings) -> Theme {
    if is_light(s) {
        Theme::Light
    } else {
        Theme::Dark
    }
}

pub(crate) fn start_html(s: &Settings) -> String {
    let base = match s.search.as_str() {
        "ddg" => "https://duckduckgo.com/?q=",
        "brave" => "https://search.brave.com/search?q=",
        _ => "https://www.google.com/search?q=",
    };
    let (wallpaper_markup, has_wallpaper) = wallpaper_markup(s);
    let mut classes = Vec::new();
    if !s.show_logo {
        classes.push("no-logo");
    }
    if !s.show_clock {
        classes.push("no-clock");
    }
    if !s.show_date {
        classes.push("no-date");
    }
    if !s.show_search {
        classes.push("no-search");
    }
    if has_wallpaper {
        classes.push("has-wallpaper");
    }
    if s.icon_editing {
        classes.push("icon-editing");
    }
    if !s.show_logo && !s.show_clock && !s.show_date && !s.show_search {
        classes.push("empty-start");
    }
    themed(START, s)
        .replace("<body>", &format!("<body class=\"{}\">", classes.join(" ")))
        .replace("__WALLPAPER__", &wallpaper_markup)
        .replace("__SEARCH_BASE__", base)
        .replace("__ICON_LAYOUT__", &s.icon_layout)
}
// Применяет тему на лету ко всем живым окнам и стартовым страницам
#[cfg(test)]
mod tests {
    use super::{valid_hex, valid_icon_layout};

    #[test]
    fn validates_hex_colors() {
        assert!(valid_hex("#a1B2c3"));
        assert!(!valid_hex("#12345"));
        assert!(!valid_hex("red"));
    }

    #[test]
    fn validates_complete_icon_layout() {
        assert!(valid_icon_layout("brand|back,forward,reload,address,spotify,yandex,music|bookmark|downloads|history||menu"));
        assert!(!valid_icon_layout("brand|back|bookmark"));
    }
}
