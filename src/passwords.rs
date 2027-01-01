use crate::elog;
use crate::overlay::{begin_close_overlay, hide_overlay, Overlay};
use crate::settings::{settings_bg, themed, win_theme, Settings};
use crate::tab::Tab;
use crate::vault;
use crate::{app_icon, Cmd};
use serde_json::json;
use std::time::{Duration, Instant};
use tao::event_loop::{EventLoopProxy, EventLoopWindowTarget};
#[cfg(windows)]
use tao::platform::windows::WindowBuilderExtWindows;
use tao::window::{Window, WindowBuilder};
use wry::{http::Request, WebContext, WebView, WebViewBuilder};
use zeroize::Zeroize;
const PASSWORDS: &str = include_str!("pages/passwords.html");
pub(crate) struct PwWin {
    pub(crate) view: WebView, // объявлен раньше окна, чтобы уничтожаться первым
    pub(crate) window: Window,
}

// Пароль, пойманный на странице и ждущий решения человека
pub(crate) struct PwPending {
    pub(crate) origin: String,
    pub(crate) user: String,
    pub(crate) pass: String,
    pub(crate) expires: Instant,
    pub(crate) confirmed: bool, // человек уже нажал «Создать хранилище»: после создания сохраним сами
    pub(crate) update: bool,    // для этого логина уже есть другой пароль
}

impl Drop for PwPending {
    fn drop(&mut self) {
        self.pass.zeroize();
    }
}

pub(crate) struct Pw {
    pub(crate) vault: Option<vault::Vault>, // None = заблокировано
    pub(crate) exists: bool,                // файл хранилища есть на диске
    pub(crate) pending: Option<PwPending>,
    pub(crate) seq: u64,
    pub(crate) mode: &'static str, // что показывает оверлей: "save" | "fill"
    pub(crate) err: bool,          // неверный мастер-пароль в оверлее
    pub(crate) used: Instant,      // последнее обращение — от него считается автоблокировка
    pub(crate) win: Option<PwWin>,
}

impl Pw {
    pub(crate) fn new() -> Pw {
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
pub(crate) fn pw_overlay_json(pw: &Pw, tabs: &[Tab], active: u32) -> serde_json::Value {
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
pub(crate) fn pw_push(pw: &Pw) {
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
        .with_navigation_handler(crate::internal_ui_navigation)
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
const FILL_JS: &str = include_str!("scripts/password-fill.js");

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
pub(crate) const PW_CAPTURE_JS: &str = include_str!("scripts/password-capture.js");

pub(crate) struct PwHandleContext<'a> {
    pub(crate) pw: &'a mut Pw,
    pub(crate) name: &'a str,
    pub(crate) arg: &'a str,
    pub(crate) tabs: &'a [Tab],
    pub(crate) active: u32,
    pub(crate) overlay: &'a mut Option<Overlay>,
    pub(crate) target: &'a EventLoopWindowTarget<Cmd>,
    pub(crate) proxy: &'a EventLoopProxy<Cmd>,
    pub(crate) settings: &'a Settings,
    pub(crate) ctx: &'a mut WebContext,
}

pub(crate) fn pw_handle(context: PwHandleContext<'_>) {
    let PwHandleContext {
        pw,
        name,
        arg,
        tabs,
        active,
        overlay,
        target,
        proxy,
        settings,
        ctx,
    } = context;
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
            // Never trust the page-supplied source URL by itself: an arbitrary page can
            // forge the tab id and source in an IPC message. Both origins must match.
            let Some(source_origin) = vault::origin_of(src) else {
                return;
            };
            let Some(tab_origin) = vault::origin_of(&tab.url) else {
                return;
            };
            if source_origin != tab_origin {
                elog!("password capture rejected: IPC source does not match tab origin");
                return;
            }
            let origin = source_origin;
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
