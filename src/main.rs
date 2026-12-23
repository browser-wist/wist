#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
use serde_json::json;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::{mpsc, OnceLock};
use std::time::{Duration, Instant};
#[cfg(windows)]
use tao::platform::windows::{IconExtWindows, WindowBuilderExtWindows, WindowExtWindows};
use tao::{
    event::{Event, WindowEvent},
    event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy, EventLoopWindowTarget},
    window::{Fullscreen, Theme, Window, WindowBuilder},
};
use wry::{
    dpi::{LogicalPosition, LogicalSize},
    http::Request,
    PageLoadEvent, Rect, WebContext, WebView, WebViewBuilder,
};

mod vault;
use zeroize::Zeroize;

// Лог в %TEMP%\wist.log: при windows_subsystem = "windows" eprintln! никто не видит.
fn log_line(msg: &str) {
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
macro_rules! elog {
    ($($a:tt)*) => { log_line(&format!($($a)*)) };
}

const LEFT_W: f64 = 48.0;
const RIGHT_W: f64 = 48.0;
const TOP_H: f64 = 52.0;
const GAP: f64 = 0.0;
const DEFAULT_HISTORY_LIMIT: usize = 500;
const CLOSED_LIMIT: usize = 20;
const DOWNLOAD_HISTORY_LIMIT: usize = 100;
const HOME: &str = "wist:home";
const TAB_HOTKEYS: &[&str] = &[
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
const PW_W: f64 = 330.0;
// true, если на странице что-то играет (video/audio без паузы или mediaSession=playing)
const MEDIA_PROBE_JS: &str = "(()=>{try{if([...document.querySelectorAll('video,audio')].some(m=>!m.paused&&!m.ended))return true;return !!(navigator.mediaSession&&navigator.mediaSession.playbackState==='playing')}catch(e){return false}})()";

const DEFAULT_ACCENT: &str = "#d71921";
const THEME_MARK: &str = "/*__THEME__*/";

const UI: &str = include_str!("ui.html");
const START: &str = include_str!("start.html");
const OVERLAY: &str = include_str!("overlay.html");
const SETTINGS: &str = include_str!("settings.html");
const PASSWORDS: &str = include_str!("passwords.html");
const DOWNLOADS: &str = include_str!("downloads.html");

enum Cmd {
    Ui(String),
    Loaded(u32, String),
    Title(u32, String),
    NewTab(String),
    Download(String, PathBuf),
    Downloaded(String, bool),
}

fn download_file_is_ready(path: &PathBuf) -> bool {
    let Ok(meta) = std::fs::metadata(path) else { return false; };
    if meta.len() == 0 { return false; }
    if meta.modified().ok().and_then(|t| t.elapsed().ok()).is_none_or(|age| age < Duration::from_secs(5)) { return false; }
    #[cfg(windows)] {
        use std::os::windows::fs::OpenOptionsExt;
        return std::fs::OpenOptions::new().read(true).share_mode(0).open(path).is_ok();
    }
    #[cfg(not(windows))] {
        true
    }
}

#[derive(Clone)]
struct Download {
    url: String,
    path: PathBuf,
    status: String,
}

struct Tab {
    id: u32,
    view: Option<WebView>, // None = вкладка выгружена (остались только url/title/zoom)
    url: String,
    title: String,
    zoom: f64,
    last_active: Instant,   // когда вкладку в последний раз видели активной
    probe: Option<Instant>, // идёт проверка «играет ли звук/видео»
    restoring: bool,        // только что подняли из выгрузки: не писать в историю повторно
}

impl Tab {
    fn eval(&self, js: &str) {
        if let Some(v) = &self.view {
            let _ = v.evaluate_script(js);
        }
    }
    fn load_url(&self, url: &str) {
        if let Some(v) = &self.view {
            let _ = v.load_url(url);
        }
    }
    fn load_html(&self, html: &str) {
        if let Some(v) = &self.view {
            let _ = v.load_html(html);
        }
    }
}

// ---------- мини-приложения (Spotify, Яндекс Музыка) ----------
const MINI_H: f64 = 620.0;
const MU_W: f64 = 280.0;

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
const MINI_JS: &str = r##"(()=>{
if(window.top!==window||window.__wist)return;
const ms=navigator.mediaSession,H={};
const P=window.MediaSession&&MediaSession.prototype;
if(P&&P.setActionHandler){const o=P.setActionHandler;P.setActionHandler=function(a,h){if(h)H[a]=h;else delete H[a];return o.call(this,a,h)}}
let vol=null;
const T=new Set(),R=new Set(),G=new Map();
// все элементы, которые хоть раз играли: Spotify держит <audio> вне DOM, querySelectorAll его не видит
const media=()=>[...new Set([...T,...document.querySelectorAll('audio,video')])];
const elVol=()=>vol===null?null:(R.size>0?1:vol);
const gainVal=()=>vol===null?1:((R.size>0||media().length===0)?vol:1);
const applyGain=()=>{for(const g of G.values())try{g.gain.value=gainVal()}catch(e){}};
const hook=m=>{
 if(T.has(m))return;
 T.add(m);if(T.size>40)T.delete(T.values().next().value);
 // События медиа обновляют состояние сразу; таймер остаётся только страховкой для Media Session.
 ['play','pause','ended','loadedmetadata','emptied'].forEach(ev=>m.addEventListener(ev,()=>setTimeout(tick,0),{passive:true}));
 // сайт сам дёргает громкость (свой ползунок) — возвращаем нашу сразу, не ждём таймер
 m.addEventListener('volumechange',()=>{const v=elVol();if(v!==null&&Math.abs(m.volume-v)>.005)try{m.volume=v}catch(e){}});
 const v=elVol();if(v!==null)try{m.volume=v}catch(e){}
};
if(window.HTMLMediaElement){const op=HTMLMediaElement.prototype.play;HTMLMediaElement.prototype.play=function(){hook(this);return op.apply(this,arguments)}}
// плееры на Web Audio: всё, что идёт в destination, пропускаем через наш общий регулятор
const AC=window.AudioContext||window.webkitAudioContext;
if(AC&&AC.prototype.createMediaElementSource){const oms=AC.prototype.createMediaElementSource;AC.prototype.createMediaElementSource=function(el){R.add(el);hook(el);return oms.call(this,el)}}
if(window.AudioNode&&window.AudioDestinationNode){
 const oc=AudioNode.prototype.connect;
 AudioNode.prototype.connect=function(d){
  if(d instanceof AudioDestinationNode&&!this.__wm){
   let g=G.get(d.context);
   if(!g){g=d.context.createGain();g.__wm=1;oc.call(g,d);G.set(d.context,g);applyGain()}
   const a=[...arguments];a[0]=g;oc.apply(this,a);return d}
  return oc.apply(this,arguments)};
}
const $=s=>document.querySelector(s);
const tx=e=>e?(e.textContent||'').trim():'';
const SEL={
 play:['[data-testid="control-button-playpause"]','.player-controls__btn_play'],
 next:['[data-testid="control-button-skip-forward"]','.player-controls__btn_next'],
 prev:['[data-testid="control-button-skip-back"]','.player-controls__btn_prev']};
const RX={play:/^(play|pause|воспроизвести|пауза|играть)/i,next:/(next|след|вперёд|вперед)/i,prev:/(prev|назад|предыд)/i};
const click=k=>{
 for(const s of SEL[k]||[]){const b=$(s);if(b){b.click();return true}}
 for(const b of document.querySelectorAll('button,[role=button]')){
  const l=b.getAttribute('aria-label')||b.title||'';
  if(l&&RX[k].test(l)){b.click();return true}}
 return false};
const playing=()=>(ms&&ms.playbackState==='playing')||media().some(m=>!m.paused&&!m.ended&&m.readyState>2);
const info=()=>{
 const m=ms&&ms.metadata;
 if(m&&m.title)return{t:m.title,a:m.artist||''};
 const t=tx($('[data-testid="context-item-info-title"]'));
 if(t)return{t,a:tx($('[data-testid="context-item-info-artist"]'))};
 return{t:'',a:''}};
let last='';
const tick=()=>{
 if(vol!==null){const ev=elVol();for(const m of media())if(Math.abs(m.volume-ev)>.005)try{m.volume=ev}catch(e){}applyGain()}
 const i=info(),s=JSON.stringify({p:playing(),t:i.t,a:i.a,vs:vol!==null});
 if(s!==last){last=s;window.ipc&&window.ipc.postMessage('mini-state:'+s)}};
const act=a=>{if(H[a]){try{H[a]({action:a});return true}catch(e){}}return false};
window.__wist={
 vol(v){vol=Math.max(0,Math.min(1,+v||0));tick()},
 cmd(k){
  if(k==='toggle'){
   // пауза/играть каскадом: обработчик сайта -> кнопка на странице -> сам элемент; дальше — только если состояние не сменилось
   const was=playing();
   const direct=()=>{const l=media();if(was)l.forEach(m=>{if(!m.paused)m.pause()});else{const m=l.find(x=>x.paused&&x.currentSrc)||l[0];if(m)m.play().catch(()=>{})}};
   const steps=[()=>act(was?'pause':'play'),()=>click('play'),direct];
   let i=0;
   const run=()=>{
    if(i>=steps.length)return;
    if(steps[i++]()===false){run();return}
    setTimeout(()=>{if(playing()===was)run();else tick()},500)};
   run();
  }else{
   const a=k==='next'?'nexttrack':'previoustrack';
   if(!act(a))click(k);
   setTimeout(tick,150)}}};
setInterval(tick,5000);
addEventListener('keydown',e=>{if(e.key==='Escape'&&window.ipc)window.ipc.postMessage('mini-hide')},true);
})();"##;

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

fn is_start_url(url: &str) -> bool {
    url == HOME || url.starts_with("about:") || url.is_empty()
}

fn earlier(a: Option<Instant>, b: Instant) -> Option<Instant> {
    Some(a.map_or(b, |x| x.min(b)))
}

#[derive(Clone)]
struct Mark {
    url: String,
    title: String,
}

// ---------- настройки ----------
struct Settings {
    search: String, // google | ddg | brave
    history_limit: usize,
    theme: String,    // dark | light
    accent: String,   // #rrggbb
    ui_color: String, // "" = стандартный, иначе #rrggbb: оттенок фона панелей и окон
    grad_on: bool,    // градиентный фон интерфейса
    grad_a: String,
    grad_b: String,
    grad_angle: u16,   // 0..=360
    grad_str: u8,      // 10..=100: насколько цвета градиента перекрывают базовый фон
    tab_idle: u32,     // минут без открытия до выгрузки вкладки; 0 = никогда
    mem_saver: bool,   // экономный режим движка (флаги WebView2, нужен перезапуск)
    music_vol: u8,     // громкость мини-плеера, 0..=100
    tabs_pos: String,  // left | top
    marks_pos: String, // right | top
    show_logo: bool,
    show_clock: bool,
    show_date: bool,
    show_search: bool,
    wallpaper: String, // filename inside %APPDATA%\\Wist\\wallpapers
    data_dir: String,  // только для показа в настройках, на диск не пишется
}

fn load_settings() -> Settings {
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
        music_vol: 70,
        tabs_pos: "left".into(),
        marks_pos: "right".into(),
        show_logo: true,
        show_clock: true,
        show_date: true,
        show_search: true,
        wallpaper: String::new(),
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
            "tabs_pos" if m.title == "left" || m.title == "top" => s.tabs_pos = m.title,
            "marks_pos" if m.title == "right" || m.title == "top" => s.marks_pos = m.title,
            "show_logo" => s.show_logo = m.title != "0",
            "show_clock" => s.show_clock = m.title != "0",
            "show_date" => s.show_date = m.title != "0",
            "show_search" => s.show_search = m.title != "0",
            "wallpaper" => s.wallpaper = m.title,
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

fn save_settings(s: &Settings) {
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
            kv("music_vol", s.music_vol.to_string()),
            kv("tabs_pos", s.tabs_pos.clone()),
            kv("marks_pos", s.marks_pos.clone()),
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

fn valid_hex(s: &str) -> bool {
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
fn set_look(s: &mut Settings, key: &str, val: &str) -> bool {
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

fn themed(html: &str, s: &Settings) -> String {
    html.replace(THEME_MARK, &theme_css(s)).replace("__WIST_VERSION__", env!("CARGO_PKG_VERSION"))
}

fn wallpaper_path(s: &Settings) -> Option<PathBuf> {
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
fn wallpaper_server(path: Option<PathBuf>) -> Option<String> {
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
fn theme_js(s: &Settings) -> String {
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

fn main_bg(s: &Settings) -> (u8, u8, u8, u8) {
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
fn overlay_bg(s: &Settings) -> (u8, u8, u8, u8) {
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
fn settings_bg(s: &Settings) -> (u8, u8, u8, u8) {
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
fn win_theme(s: &Settings) -> Theme {
    if is_light(s) {
        Theme::Light
    } else {
        Theme::Dark
    }
}

fn start_html(s: &Settings) -> String {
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
    if !s.show_logo && !s.show_clock && !s.show_date && !s.show_search {
        classes.push("empty-start");
    }
    themed(START, s)
        .replace("<body>", &format!("<body class=\"{}\">", classes.join(" ")))
        .replace("__WALLPAPER__", &wallpaper_markup)
        .replace("__SEARCH_BASE__", base)
}
// Применяет тему на лету ко всем живым окнам и стартовым страницам
fn apply_theme(
    s: &Settings,
    window: &Window,
    ui: &WebView,
    overlay: Option<&Overlay>,
    settings_win: Option<&SettingsWin>,
    pw_win: Option<&PwWin>,
    downloads_win: Option<&DownloadsWin>,
    tabs: &[Tab],
) {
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

fn file_name_from_url(url: &str) -> String {
    url.split('/')
        .next_back()
        .and_then(|s| s.split('?').next())
        .filter(|s| !s.is_empty())
        .unwrap_or("download.bin")
        .to_string()
}

struct Layout {
    page: Rect,
}

// Всплывашка (история / меню закладок) — ЛЕНИВЫЙ webview. Создаётся, когда мышь наводится
// на кнопку меню/закладок/журнала (до клика успевает подняться), создаётся после вкладок
// (значит рисуется поверх них), а после OVERLAY_IDLE простоя уничтожается.
// Новая/восстановленная вкладка тоже просто сбрасывает его (None): иначе он остался бы под ней.
struct Overlay {
    kind: &'static str, // "" (простаивает, скрыт) | "history" | "bookmarks" | "bookmark"
    id: u32,            // номер открытия: отсекает устаревшие таймеры закрытия
    closing: bool,      // идёт анимация закрытия
    shown: bool,        // показан ли (показываем только после готовой вёрстки)
    view: WebView,
    h: f64,
    last_used: Instant, // последнее «касание»: наведение, открытие или закрытие
}

// Мгновенно прячет оверлей (без анимации), webview остаётся жить
fn hide_overlay(o: &mut Option<Overlay>) {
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

// Запускает плавное закрытие: страница оверлея гасит себя, а через ~150 мс окно прячется
fn begin_close_overlay(o: &mut Overlay, proxy: &EventLoopProxy<Cmd>) {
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

fn panel_metrics(s: &Settings) -> (f64, f64, f64) {
    let left_w = if s.tabs_pos == "left" { LEFT_W } else { 0.0 };
    let right_w = if s.marks_pos == "right" { RIGHT_W } else { 0.0 };
    let top_h = TOP_H
        + if s.tabs_pos == "top" { 32.0 } else { 0.0 }
        + if s.marks_pos == "top" { 32.0 } else { 0.0 };
    (left_w, right_w, top_h)
}

fn clamp_overlay_h(window: &Window, kind: &str, h: f64, s: &Settings) -> f64 {
    let wh = window.inner_size().height as f64 / window.scale_factor();
    let (_, _, top_h) = panel_metrics(s);
    let max: f64 = if kind == "history" { 420.0 } else { 600.0 };
    let max = max.min(wh - top_h - 20.0).max(40.0);
    h.clamp(40.0, max)
}

fn overlay_rect(window: &Window, kind: &str, h: f64, s: &Settings) -> Rect {
    let sz = window.inner_size();
    let k = window.scale_factor();
    let (w, wh) = (sz.width as f64 / k, sz.height as f64 / k);
    let (left_w, right_w, top_h) = panel_metrics(s);
    let (x, y, ow) = if kind == "history" {
        (left_w + 8.0, wh - 14.0 - h, HIST_W)
    } else {
        let mw = match kind {
            "bookmark" => BK_W,
            "music" => MU_W,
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
fn create_overlay(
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
fn open_overlay(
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
fn to_url(text: &str, engine: &str) -> String {
    let t = text.trim();
    if t.contains("://") {
        t.to_string()
    } else if t.contains('.') && !t.contains(' ') {
        format!("https://{t}")
    } else {
        let q = t
            .replace('%', "%25")
            .replace('&', "%26")
            .replace('#', "%23")
            .replace('+', "%2B");
        let base = match engine {
            "ddg" => "https://duckduckgo.com/?q=",
            "brave" => "https://search.brave.com/search?q=",
            _ => "https://www.google.com/search?q=",
        };
        format!("{base}{q}")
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
static DATA_DIR: OnceLock<Option<PathBuf>> = OnceLock::new();

fn data_dir() -> Option<PathBuf> {
    DATA_DIR
        .get_or_init(|| {
            let base =
                dirs::config_dir().or_else(|| std::env::var_os("APPDATA").map(PathBuf::from))?;
            let dir = base.join("Wist");
            if let Err(e) = std::fs::create_dir_all(&dir) {
                elog!(
                    "data_dir: не создать {:?}: {e} (код {:?})",
                    dir,
                    e.raw_os_error()
                );
                return None;
            }
            Some(dir)
        })
        .clone()
}

// Можно ли реально создать файл в папке. Если нет, Chromium сам открывает окно «Сохранение»
// с ошибкой «нет разрешения», поэтому недоступную папку подсовывать ему нельзя.
fn dir_writable(dir: &std::path::Path) -> bool {
    if let Err(e) = std::fs::create_dir_all(dir) {
        elog!(
            "dir_writable: не создать {:?}: {e} (код {:?})",
            dir,
            e.raw_os_error()
        );
        return false;
    }
    let probe = dir.join(format!(".wist_probe_{}", std::process::id()));
    let ok = match std::fs::File::create(&probe) {
        Ok(_) => true,
        Err(e) => {
            elog!(
                "dir_writable: не записать в {:?}: {e} (код {:?})",
                dir,
                e.raw_os_error()
            );
            false
        }
    };
    let _ = std::fs::remove_file(&probe);
    ok
}

// Папка загрузок: системная «Загрузки» (учитывает перенесённую папку), настройка убрана.
// Если в неё нельзя писать (права, «Контролируемый доступ к папкам»), качаем в %LOCALAPPDATA%\Wist\Downloads.
static DL_DIR: OnceLock<PathBuf> = OnceLock::new();

fn downloads_dir() -> PathBuf {
    DL_DIR
        .get_or_init(|| {
            let preferred = dirs::download_dir().or_else(|| {
                std::env::var_os("USERPROFILE").map(|p| PathBuf::from(p).join("Downloads"))
            });
            if let Some(d) = preferred {
                if dir_writable(&d) {
                    return d;
                }
            }
            let fallback = dirs::data_local_dir()
                .map(|d| d.join("Wist").join("Downloads"))
                .unwrap_or_else(std::env::temp_dir);
            let _ = std::fs::create_dir_all(&fallback);
            fallback
        })
        .clone()
}

fn download_target(name: &str) -> PathBuf {
    let dir = downloads_dir();
    let _ = std::fs::create_dir_all(&dir);
    // на случай, если имя уже занято: берём unique-вариант
    let base = PathBuf::from(name);
    let candidate = dir.join(&base);
    if !candidate.exists() {
        return candidate;
    }
    let stem = base
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| name.to_string());
    let ext = base.extension().map(|e| e.to_string_lossy().to_string());
    let suffix = ext.map(|e| format!(".{e}")).unwrap_or_default();
    for n in 1..1000 {
        let t = dir.join(format!("{stem} ({n}){suffix}"));
        if !t.exists() {
            return t;
        }
    }
    candidate
}

fn data_file(name: &str) -> PathBuf {
    if let Some(dir) = data_dir() {
        let target = dir.join(name);
        // один раз подтягиваем старый файл: из «Документы\Wist», из %TEMP% (запасной путь) или рядом с exe
        if !target.exists() {
            let mut olds: Vec<PathBuf> = Vec::new();
            if let Some(d) = dirs::document_dir() {
                olds.push(d.join("Wist").join(name));
            }
            olds.push(std::env::temp_dir().join(format!("wist_{name}")));
            if let Ok(mut exe) = std::env::current_exe() {
                exe.set_file_name(name);
                olds.push(exe);
            }
            for old in olds {
                if old.is_file() && std::fs::copy(&old, &target).is_ok() {
                    break;
                }
            }
        }
        return target;
    }
    // запасной вариант, если «Документы» недоступны
    let mut fallback = std::env::temp_dir();
    fallback.push(format!("wist_{name}"));
    fallback
}
fn load(name: &str) -> Vec<Mark> {
    std::fs::read_to_string(data_file(name))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.split_once('\t'))
        .map(|(url, title)| Mark {
            url: url.into(),
            title: title.into(),
        })
        .collect()
}

fn save(name: &str, marks: &[Mark]) {
    let text: String = marks
        .iter()
        .map(|m| format!("{}\t{}\n", m.url, m.title))
        .collect();
    if let Err(e) = std::fs::write(data_file(name), text) {
        elog!("не сохранился {name}: {e}");
    }
}

fn save_downloads(downloads: &[Download]) {
    let mut text = String::new();
    for d in downloads {
        text.push_str(
            &json!({
                "url": d.url,
                "path": d.path.to_string_lossy(),
                "status": d.status,
            })
            .to_string(),
        );
        text.push('\n');
    }
    if let Err(e) = std::fs::write(data_file("downloads.json"), text) {
        elog!("не сохранились загрузки: {e}");
    }
}

fn is_web(url: &str) -> bool {
    url.starts_with("http://") || url.starts_with("https://")
}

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

fn spawn_view(
    window: &Window,
    proxy: &EventLoopProxy<Cmd>,
    id: u32,
    url: &str,
    page_rect: Rect,
    start: &str,
    ctx: &mut WebContext,
) -> WebView {
    let (p1, p2, p3) = (proxy.clone(), proxy.clone(), proxy.clone());
    let (p4, p5, p6) = (proxy.clone(), proxy.clone(), proxy.clone());

    let hotkey_script = r#"
document.addEventListener('keydown', e => {
  const ctrl = e.ctrlKey || e.metaKey;
  const shift = e.shiftKey;
  const key = e.key.toLowerCase();
  let msg = null;
  if (ctrl && shift && key === 't') msg = 'reopen';
  else if (ctrl && key === 't') msg = 'new';
  else if (ctrl && key === 'w') msg = 'close-active';
  else if (ctrl && (key === 'r' || e.key === 'F5')) msg = 'reload';
  else if (ctrl && shift && key === 'l') msg = 'overlay:pw';
  else if (ctrl && key === 'l') msg = 'focus-url';
  else if (ctrl && key === 'tab') msg = shift ? 'prev-tab' : 'next-tab';
  else if (ctrl && key >= '1' && key <= '9') msg = 'tab-index:' + (parseInt(key) - 1);
  else if (e.altKey && e.key === 'ArrowLeft') msg = 'back';
  else if (e.altKey && e.key === 'ArrowRight') msg = 'forward';
  else if (e.key === 'F5') msg = 'reload';
  if (msg) {
    e.preventDefault();
    e.stopPropagation();
    window.ipc.postMessage(msg);
  }
}, true);
document.addEventListener('mousedown', () => window.ipc.postMessage('close-overlay'), true);
"#;

    let fullscreen_script = format!("document.addEventListener('fullscreenchange',()=>window.ipc.postMessage('fs:{id}:'+(document.fullscreenElement?'1':'0')));document.addEventListener('webkitfullscreenchange',()=>window.ipc.postMessage('fs:{id}:'+(document.webkitFullscreenElement?'1':'0')));");
    let init = format!(
        "{}\n{}\n{}",
        hotkey_script, PW_CAPTURE_JS, fullscreen_script
    );
    let builder = WebViewBuilder::with_web_context(ctx)
        .with_bounds(page_rect)
        .with_initialization_script(&init)
        // ВАЖНО: это чужие сайты. Пропускаем только горячие клавиши; "go:" — только от стартовой страницы
        .with_ipc_handler(move |req: Request<String>| {
            let src = req.uri().to_string();
            let from_web = src.starts_with("http://") || src.starts_with("https://");
            let m = req.into_body();
            // перехват пароля: источник берём из запроса WebView2, а не из тела сообщения (страница его не подделает)
            if from_web {
                if let Some(rest) = m.strip_prefix("pw-capture:") {
                    let _ = p6.send_event(Cmd::Ui(format!("pw-capture:{id}\u{1}{src}\u{1}{rest}")));
                    return;
                }
            }
            let ok = TAB_HOTKEYS.contains(&m.as_str())
                || m.starts_with("tab-index:")
                || m == "overlay:pw"
                || m.starts_with("fs:")
                || (!from_web && m.starts_with("go:"));
            if ok {
                let _ = p6.send_event(Cmd::Ui(m));
            }
        });

    let builder = if url == HOME {
        builder.with_html(start.to_string())
    } else {
        builder.with_url(url)
    };

    let view = builder
        .with_download_started_handler(move |url, path| {
            // Всегда стандартная папка «Загрузки»: любой абсолютный путь, который
            // пришёл из движка, заменяем, чтобы загрузка не ушла в неожиданное место.
            let name = path
                .file_name()
                .map(|n| n.to_os_string())
                .filter(|n| !n.is_empty() && *n != *"." && *n != *"..")
                .unwrap_or_else(|| std::ffi::OsString::from(file_name_from_url(&url)));
            let proposed = path.display().to_string();
            *path = download_target(&name.to_string_lossy());
            elog!(
                "загрузка: движок предложил {proposed:?}, сохраняем в {:?} (диалог подавлен)",
                path
            );
            let _ = p4.send_event(Cmd::Download(url, path.clone()));
            true
        })
        .with_download_completed_handler(move |url, _, ok| {
            let _ = p5.send_event(Cmd::Downloaded(url, ok));
        })
        .with_on_page_load_handler(move |event, url| {
            if matches!(event, PageLoadEvent::Started) {
                let _ = p1.send_event(Cmd::Loaded(id, url));
            }
        })
        .with_document_title_changed_handler(move |title| {
            let _ = p2.send_event(Cmd::Title(id, title));
        })
        .with_new_window_req_handler(move |url| {
            let _ = p3.send_event(Cmd::NewTab(url));
            false
        })
        .build_as_child(window)
        .expect("не создалась вкладка");

    view
}

fn new_tab(
    window: &Window,
    proxy: &EventLoopProxy<Cmd>,
    id: u32,
    url: &str,
    page_rect: Rect,
    start: &str,
    ctx: &mut WebContext,
) -> Tab {
    let view = spawn_view(window, proxy, id, url, page_rect, start, ctx);
    Tab {
        id,
        view: Some(view),
        url: url.into(),
        title: "Новая вкладка".into(),
        zoom: 1.0,
        last_active: Instant::now(),
        probe: None,
        restoring: false,
    }
}

// Поднимает выгруженную вкладку заново: тот же id, url, заголовок и зум
fn restore_tab(
    t: &mut Tab,
    window: &Window,
    proxy: &EventLoopProxy<Cmd>,
    page_rect: Rect,
    start: &str,
    ctx: &mut WebContext,
) {
    let url = if is_start_url(&t.url) {
        HOME.to_string()
    } else {
        t.url.clone()
    };
    let view = spawn_view(window, proxy, t.id, &url, page_rect, start, ctx);
    if (t.zoom - 1.0).abs() > 0.01 {
        let _ = view.zoom(t.zoom);
    }
    t.url = url;
    t.view = Some(view);
    t.restoring = true;
    t.probe = None;
    t.last_active = Instant::now();
}

fn downloads_json(downloads: &[Download], limit: usize) -> serde_json::Value {
    downloads
        .iter()
        .rev()
        .take(limit)
        .enumerate()
        .map(|(i, d)| {
            json!({
                "index": i,
                "name": d.path.file_name().unwrap_or_default().to_string_lossy(),
                "path": d.path.to_string_lossy(),
                "status": d.status,
                "url": d.url,
            })
        })
        .collect::<Vec<_>>()
        .into()
}

fn render(
    ui: &WebView,
    overlay: Option<&Overlay>,
    settings_view: Option<&WebView>,
    downloads_view: Option<&WebView>,
    tabs: &[Tab],
    active: u32,
    marks: &[Mark],
    history: &[Mark],
    downloads: &[Download],
    minis: &[Mini],
    music_src: Option<&str>,
    settings: &Settings,
    pw_json: &serde_json::Value,
) {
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

struct PwWin {
    view: WebView, // объявлен раньше окна, чтобы уничтожаться первым
    window: Window,
}

// Пароль, пойманный на странице и ждущий решения человека
struct PwPending {
    origin: String,
    user: String,
    pass: String,
    expires: Instant,
    confirmed: bool, // человек уже нажал «Создать хранилище»: после создания сохраним сами
    update: bool,    // для этого логина уже есть другой пароль
}

impl Drop for PwPending {
    fn drop(&mut self) {
        self.pass.zeroize();
    }
}

struct Pw {
    vault: Option<vault::Vault>, // None = заблокировано
    exists: bool,                // файл хранилища есть на диске
    pending: Option<PwPending>,
    seq: u64,
    mode: &'static str, // что показывает оверлей: "save" | "fill"
    err: bool,          // неверный мастер-пароль в оверлее
    used: Instant,      // последнее обращение — от него считается автоблокировка
    win: Option<PwWin>,
}

impl Pw {
    fn new() -> Pw {
        Pw {
            vault: None,
            exists: vault::exists(),
            pending: None,
            seq: 0,
            mode: "fill",
            err: false,
            used: Instant::now(),
            win: None,
        }
    }
}

fn json_str(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into())
}

fn pw_vault_state(pw: &Pw) -> &'static str {
    if pw.vault.is_some() {
        "open"
    } else if pw.exists {
        "locked"
    } else {
        "none"
    }
}

// Состояние для оверлея. Пароли сюда не попадают никогда: только сайт, логины и флаги.
fn pw_overlay_json(pw: &Pw, tabs: &[Tab], active: u32) -> serde_json::Value {
    let cur = tabs
        .iter()
        .find(|t| t.id == active)
        .and_then(|t| vault::origin_of(&t.url));
    let save = pw.mode == "save";
    let (site, user, update) = match (&pw.pending, save) {
        (Some(p), true) => (p.origin.clone(), p.user.clone(), p.update),
        _ => (cur.clone().unwrap_or_default(), String::new(), false),
    };
    let entries: Vec<serde_json::Value> = match (pw.vault.as_ref(), cur.as_ref(), save) {
        (Some(v), Some(c), false) => v
            .entries
            .iter()
            .filter(|e| &e.origin == c)
            .map(|e| json!({"id": e.id, "user": e.user}))
            .collect(),
        _ => Vec::new(),
    };
    json!({
        "mode": pw.mode,
        "vault": pw_vault_state(pw),
        "err": pw.err,
        "pending": pw.pending.is_some(),
        "site": site,
        "user": user,
        "update": update,
        "entries": entries,
    })
}

// Список для окна паролей: без паролей (их окно запрашивает по одному, по клику)
fn pw_push(pw: &Pw) {
    let Some(w) = &pw.win else { return };
    let entries: Vec<serde_json::Value> = match pw.vault.as_ref() {
        Some(v) => {
            let mut es: Vec<&vault::Entry> = v.entries.iter().collect();
            es.sort_by(|a, b| a.origin.cmp(&b.origin).then(a.user.cmp(&b.user)));
            es.iter()
                .map(|e| json!({"id": e.id, "origin": e.origin, "user": e.user, "note": e.note}))
                .collect()
        }
        None => Vec::new(),
    };
    let st = json!({"vault": pw_vault_state(pw), "entries": entries});
    let _ = w.view.evaluate_script(&format!("render({st})"));
}

fn pw_toast(pw: &Pw, msg: &str) {
    if let Some(w) = &pw.win {
        let _ = w
            .view
            .evaluate_script(&format!("pwToast({})", json_str(msg)));
    }
}

// Кладёт ожидающий пароль в хранилище (оно должно быть открыто)
fn pw_commit(pw: &mut Pw) -> bool {
    let Some(p) = pw.pending.take() else {
        return false;
    };
    let Some(vt) = pw.vault.as_mut() else {
        pw.pending = Some(p);
        return false;
    };
    vt.upsert(&p.origin, &p.user, &p.pass, None);
    match vt.save() {
        Ok(()) => true,
        Err(e) => {
            elog!("не удалось сохранить хранилище: {e}");
            false
        }
    }
}

fn close_pw_overlay(overlay: &mut Option<Overlay>, proxy: &EventLoopProxy<Cmd>) {
    if let Some(o) = overlay.as_mut() {
        if o.kind == "pw" && !o.closing {
            begin_close_overlay(o, proxy);
        }
    }
}

fn open_pw_window(
    target: &EventLoopWindowTarget<Cmd>,
    proxy: &EventLoopProxy<Cmd>,
    s: &Settings,
    ctx: &mut WebContext,
) -> PwWin {
    let builder = WindowBuilder::new()
        .with_title("Пароли — Wist")
        .with_inner_size(tao::dpi::LogicalSize::new(820.0, 600.0))
        .with_min_inner_size(tao::dpi::LogicalSize::new(560.0, 420.0))
        .with_theme(Some(win_theme(s)))
        .with_decorations(false) // рамку рисует сама страница, как в окне настроек
        .with_background_color(settings_bg(s));
    #[cfg(windows)]
    let builder = builder
        .with_window_icon(app_icon())
        .with_taskbar_icon(app_icon())
        .with_undecorated_shadow(true);
    let window = builder.build(target).expect("не создалось окно паролей");
    let p = proxy.clone();
    let view = WebViewBuilder::with_web_context(ctx)
        .with_background_color(settings_bg(s))
        .with_html(themed(PASSWORDS, s))
        .with_ipc_handler(move |req: Request<String>| {
            let _ = p.send_event(Cmd::Ui(req.into_body()));
        })
        .build(&window)
        .expect("не создался webview паролей");
    PwWin { view, window }
}

// Подстановка. Функция целиком уходит в страницу одним выражением, а не вызывает глобал страницы:
// иначе сайт мог бы подменить функцию и перехватить аргументы. Плюс проверка origin прямо в странице.
const FILL_JS: &str = r#"(function(O,U,P){
if(location.origin!==O)return;
var vis=function(e){var r=e.getBoundingClientRect();if(!r.width||!r.height)return false;var s=getComputedStyle(e);return s.visibility!=='hidden'&&s.display!=='none'};
var set=function(el,v){var d=Object.getOwnPropertyDescriptor(HTMLInputElement.prototype,'value');d.set.call(el,v);el.dispatchEvent(new Event('input',{bubbles:true}));el.dispatchEvent(new Event('change',{bubbles:true}))};
var pw=[].slice.call(document.querySelectorAll('input[type=password]')).filter(vis)[0];
var scope=pw&&pw.form?pw.form:document;
var us=[].slice.call(scope.querySelectorAll('input')).filter(function(i){var t=(i.type||'text').toLowerCase();return vis(i)&&(t==='text'||t==='email'||t==='tel')});
var user=null;
if(pw){for(var i=0;i<us.length;i++){if(us[i].compareDocumentPosition(pw)&4)user=us[i];}}
else{user=us.filter(function(i){return /user|login|email|mail|phone|name/i.test((i.name||'')+(i.id||'')+(i.autocomplete||''))})[0]||us[0]||null}
if(user&&U)set(user,U);
if(pw)set(pw,P);
})"#;

fn fill_js(origin: &str, user: &str, pass: &str) -> String {
    format!(
        "{}({},{},{})",
        FILL_JS,
        json_str(origin),
        json_str(user),
        json_str(pass)
    )
}

// Перехват входа на странице: submit / Enter / клик по кнопке при заполненном поле пароля.
// Отправляем, когда форма исчезла (SPA) или страница уходит (pagehide); провалившийся вход на месте не ловим.
const PW_CAPTURE_JS: &str = r#"(function(){
if(window.top!==window)return;
var send=function(o){try{window.ipc.postMessage('pw-capture:'+JSON.stringify(o))}catch(e){}};
var vis=function(e){var r=e.getBoundingClientRect();if(!r.width||!r.height)return false;var s=getComputedStyle(e);return s.visibility!=='hidden'&&s.display!=='none'};
var attempt=null,timer=0;
function read(scope){
  var pws=[].slice.call((scope||document).querySelectorAll('input[type=password]')).filter(function(e){return vis(e)&&e.value});
  if(!pws.length)return null;
  var pw=pws[0],root=pw.form||document;
  var us=[].slice.call(root.querySelectorAll('input')).filter(function(i){var t=(i.type||'text').toLowerCase();return vis(i)&&i.value&&(t==='text'||t==='email'||t==='tel')});
  var user='';
  for(var i=0;i<us.length;i++){if(us[i].compareDocumentPosition(pw)&4)user=us[i].value}
  return {u:user,p:pw.value,el:pw};
}
function arm(scope){
  var r=read(scope);if(!r)return;
  attempt=r;clearTimeout(timer);
  timer=setTimeout(function(){
    if(attempt&&(!document.contains(attempt.el)||!vis(attempt.el))){send({u:attempt.u,p:attempt.p,d:0});attempt=null}
  },1800);
}
document.addEventListener('submit',function(e){arm(e.target)},true);
document.addEventListener('keydown',function(e){if(e.key==='Enter'&&e.target&&e.target.tagName==='INPUT')arm(e.target.form||document)},true);
document.addEventListener('click',function(e){if(!document.querySelector('input[type=password]'))return;var b=e.target&&e.target.closest&&e.target.closest('button,input[type=submit],[role=button]');if(b)arm(b.form||document)},true);
window.addEventListener('pagehide',function(){if(attempt){send({u:attempt.u,p:attempt.p,d:1200});attempt=null}});
})();"#;

fn pw_handle(
    pw: &mut Pw,
    name: &str,
    arg: &str,
    tabs: &[Tab],
    active: u32,
    overlay: &mut Option<Overlay>,
    window: &Window,
    target: &EventLoopWindowTarget<Cmd>,
    proxy: &EventLoopProxy<Cmd>,
    settings: &Settings,
    ctx: &mut WebContext,
) {
    let _ = window;
    let now = Instant::now();
    // всё, что трогает записи, работает только при открытом хранилище
    if matches!(
        name,
        "pw-add" | "pw-edit" | "pw-del" | "pw-secret" | "pw-import" | "pw-fill" | "pw-save-confirm"
    ) && pw.vault.is_none()
    {
        return;
    }
    match name {
        // кнопки собственной рамки окна паролей
        "pw-drag" => {
            if let Some(w) = &pw.win {
                let _ = w.window.drag_window();
            }
            return;
        }
        "pw-toggle-max" => {
            if let Some(w) = &pw.win {
                w.window.set_maximized(!w.window.is_maximized());
            }
            return;
        }
        "pw-min" => {
            if let Some(w) = &pw.win {
                w.window.set_minimized(true);
            }
            return;
        }
        "pw-close" => {
            pw.win = None;
            return;
        }
        "pw-capture" => {
            let mut it = arg.splitn(3, '\u{1}');
            let id = it.next().unwrap_or("");
            let src = it.next().unwrap_or("");
            let body = it.next().unwrap_or("");
            if body.len() > 4096 {
                return;
            }
            let tab = id
                .parse::<u32>()
                .ok()
                .and_then(|i| tabs.iter().find(|t| t.id == i));
            let Some(tab) = tab else { return };
            let Some(origin) = vault::origin_of(src).or_else(|| vault::origin_of(&tab.url)) else {
                return;
            };
            let Ok(v) = serde_json::from_str::<serde_json::Value>(body) else {
                return;
            };
            let user = v["u"].as_str().unwrap_or("").trim().to_string();
            let pass = v["p"].as_str().unwrap_or("").to_string();
            let delay = v["d"].as_u64().unwrap_or(0).min(5000);
            if pass.is_empty() || pass.len() > 1024 || user.len() > 512 {
                return;
            }
            let mut update = false;
            if let Some(vt) = pw.vault.as_ref() {
                match vt
                    .entries
                    .iter()
                    .find(|e| e.origin == origin && e.user == user)
                {
                    Some(e) if e.pass == pass => return, // такой пароль уже сохранён
                    Some(_) => update = true,
                    None => {}
                }
            }
            pw.seq += 1;
            let seq = pw.seq;
            pw.pending = Some(PwPending {
                origin,
                user,
                pass,
                expires: now + Duration::from_secs(120),
                confirmed: false,
                update,
            });
            let p = proxy.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(delay));
                let _ = p.send_event(Cmd::Ui(format!("pw-show:{seq}")));
            });
            return;
        }
        "pw-show" => {
            if arg.parse::<u64>().ok() != Some(pw.seq) || pw.pending.is_none() {
                return;
            }
            pw.mode = "save";
            pw.err = false;
            let open = overlay
                .as_ref()
                .is_some_and(|o| o.kind == "pw" && !o.closing);
            if !open {
                let _ = proxy.send_event(Cmd::Ui("overlay:pwsave".into()));
            }
            return;
        }
        "pw-unlock" => {
            // из оверлея: в режиме «сохранить» разблокировка сразу сохраняет ожидающий пароль
            let mut master = arg.to_string();
            match vault::unlock(&master) {
                Ok(v) => {
                    pw.vault = Some(v);
                    pw.exists = true;
                    pw.err = false;
                    pw.used = now;
                    if pw.mode == "save" {
                        pw_commit(pw);
                        close_pw_overlay(overlay, proxy);
                    }
                }
                Err(vault::UnlockError::Wrong) => pw.err = true,
                Err(vault::UnlockError::Other(e)) => {
                    pw.err = true;
                    elog!("хранилище: {e}");
                }
            }
            master.zeroize();
        }
        "pw-wunlock" => {
            let mut master = arg.to_string();
            match vault::unlock(&master) {
                Ok(v) => {
                    pw.vault = Some(v);
                    pw.exists = true;
                    pw.used = now;
                }
                Err(vault::UnlockError::Wrong) => pw_toast(pw, "Неверный мастер-пароль"),
                Err(vault::UnlockError::Other(e)) => {
                    pw_toast(pw, &format!("Не удалось открыть хранилище: {e}"))
                }
            }
            master.zeroize();
        }
        "pw-create" => {
            let mut master = arg.to_string();
            if pw.vault.is_some() || vault::exists() {
                pw_toast(pw, "Хранилище уже существует");
            } else if master.chars().count() < 8 {
                pw_toast(pw, "Мастер-пароль короче 8 символов");
            } else {
                match vault::create(&master) {
                    Ok(v) => {
                        pw.vault = Some(v);
                        pw.exists = true;
                        pw.used = now;
                        // человек нажал «Создать хранилище» из подсказки «сохранить пароль»
                        if pw.pending.as_ref().is_some_and(|p| p.confirmed) {
                            pw_commit(pw);
                        }
                    }
                    Err(e) => pw_toast(pw, &format!("Не удалось создать хранилище: {e}")),
                }
            }
            master.zeroize();
        }
        "pw-lock" => {
            pw.vault = None;
        }
        "pw-save-confirm" => {
            pw_commit(pw);
            close_pw_overlay(overlay, proxy);
        }
        "pw-dismiss" => {
            pw.pending = None;
            close_pw_overlay(overlay, proxy);
        }
        "pw-fill" => {
            pw.used = now;
            let Some(id) = arg.parse::<u64>().ok() else {
                return;
            };
            let js = {
                let Some(vt) = pw.vault.as_ref() else { return };
                let Some(e) = vt.entries.iter().find(|e| e.id == id) else {
                    return;
                };
                let Some(t) = tabs.iter().find(|t| t.id == active) else {
                    return;
                };
                // подставляем только на тот origin, для которого запись сохранена
                if vault::origin_of(&t.url).as_deref() != Some(e.origin.as_str()) {
                    return;
                }
                zeroize::Zeroizing::new(fill_js(&e.origin, &e.user, &e.pass))
            };
            if let Some(t) = tabs.iter().find(|t| t.id == active) {
                t.eval(&js);
            }
            close_pw_overlay(overlay, proxy);
            return;
        }
        "open-passwords" | "pw-open-create" => {
            if name == "pw-open-create" {
                if let Some(p) = pw.pending.as_mut() {
                    p.confirmed = true;
                    p.expires = now + Duration::from_secs(600);
                }
            }
            hide_overlay(overlay);
            if let Some(w) = &pw.win {
                w.window.set_minimized(false);
                w.window.set_focus();
            } else {
                pw.win = Some(open_pw_window(target, proxy, settings, ctx));
            }
        }
        "pw-add" | "pw-edit" => {
            let Ok(v) = serde_json::from_str::<serde_json::Value>(arg) else {
                return;
            };
            let raw = v["o"].as_str().unwrap_or("").trim().to_string();
            let url = if raw.contains("://") {
                raw
            } else {
                format!("https://{raw}")
            };
            let Some(origin) = vault::origin_of(&url) else {
                pw_toast(pw, "Некорректный адрес. Поддерживается только https://");
                return;
            };
            let user = v["u"].as_str().unwrap_or("").trim().to_string();
            let pass = v["p"].as_str().unwrap_or("").to_string();
            let note = v["n"].as_str().unwrap_or("").to_string();
            if user.len() > 512 || pass.len() > 1024 || note.len() > 4096 {
                pw_toast(pw, "Слишком длинное значение");
                return;
            }
            pw.used = now;
            let saved = pw.vault.as_mut().map(|vt| {
                if name == "pw-add" {
                    vt.upsert(&origin, &user, &pass, Some(note.as_str()));
                } else if let Some(id) = v["id"].as_u64() {
                    vt.edit(id, &origin, &user, Some(pass.as_str()), &note);
                }
                vt.save().is_ok()
            });
            if saved != Some(true) {
                pw_toast(pw, "Не удалось сохранить хранилище");
            }
        }
        "pw-del" => {
            if let Ok(id) = arg.parse::<u64>() {
                pw.used = now;
                let saved = pw.vault.as_mut().map(|vt| {
                    vt.remove(id);
                    vt.save().is_ok()
                });
                if saved != Some(true) {
                    pw_toast(pw, "Не удалось сохранить хранилище");
                }
            }
        }
        "pw-secret" => {
            pw.used = now;
            if let Some((id, mode)) = arg.split_once('\t') {
                if let (Ok(id), Some(w), Some(vt)) =
                    (id.parse::<u64>(), pw.win.as_ref(), pw.vault.as_ref())
                {
                    if let Some(e) = vt.entries.iter().find(|e| e.id == id) {
                        let mode = if mode == "copy" { "copy" } else { "reveal" };
                        let js = zeroize::Zeroizing::new(format!(
                            "pwSecret({},{},{})",
                            id,
                            json_str(mode),
                            json_str(&e.pass)
                        ));
                        let _ = w.view.evaluate_script(&js);
                    }
                }
            }
            return;
        }
        "pw-import" => {
            pw.used = now;
            let res = pw.vault.as_mut().map(|vt| {
                let counts = vt.import_csv(arg);
                (counts, vt.save().is_ok())
            });
            if let Some(((ok, skipped), saved)) = res {
                let msg = if saved {
                    format!("Импортировано: {ok}, пропущено: {skipped}. Удалите CSV-файл: пароли в нём лежат открытым текстом")
                } else {
                    "Не удалось сохранить хранилище".to_string()
                };
                pw_toast(pw, &msg);
            }
        }
        "pw-folder" => {
            if let Some(dir) = vault::path().parent() {
                let _ = std::process::Command::new("explorer").arg(dir).spawn();
            }
            return;
        }
        _ => {} // pw-ready, pw-refresh: только перерисовка
    }
    pw_push(pw);
}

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
fn app_icon() -> Option<tao::window::Icon> {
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
                                skip_render = !changed;
                            }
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
                                pw_handle(&mut pw, n, arg, &tabs, active, &mut overlay, &window, target, &proxy, &settings, &mut web_ctx);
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
                    apply_theme(&settings, &window, &ui, overlay.as_ref(), settings_win.as_ref(), pw.win.as_ref(), downloads_win.as_ref(), &tabs);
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
                    render(&ui, overlay.as_ref(), settings_win.as_ref().map(|s| &s.view), downloads_win.as_ref().map(|d| &d.view), &tabs, active, &marks, &history, &downloads, &minis, music_src, &settings, &pw_json);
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
