use crate::elog;
use std::time::Instant;
use tao::{event_loop::EventLoopProxy, window::Window};
use wry::{http::Request, PageLoadEvent, Rect, WebContext, WebView, WebViewBuilder};

use crate::passwords::PW_CAPTURE_JS;
use crate::storage::download_target;
use crate::tab::Tab;
use crate::url_utils::{file_name_from_url, is_start_url, HOME};
use crate::{Cmd, TAB_HOTKEYS};
pub(crate) fn spawn_view(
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
  else if ((ctrl && shift && key === 'i') || e.key === 'F12') msg = 'devtools';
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
        .with_devtools(true)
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
                || m == "devtools"
                || m.starts_with("tab-index:")
                || m == "overlay:pw"
                || m.starts_with("fs:")
                || ((!from_web
                    || src.starts_with("http://tauri.localhost")
                    || src.starts_with("https://tauri.localhost"))
                    && m.starts_with("icon-edit-cancel:"))
                || ((!from_web
                    || src.starts_with("http://tauri.localhost")
                    || src.starts_with("https://tauri.localhost"))
                    && m == "icon-edit-done")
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
    crate::progress::attach(&view, proxy.clone());

    view
}

pub(crate) fn new_tab(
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
pub(crate) fn restore_tab(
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
