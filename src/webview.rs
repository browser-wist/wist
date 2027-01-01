use crate::elog;
use std::time::Instant;
use tao::{event_loop::EventLoopProxy, window::Window};
#[cfg(windows)]
use windows::core::Interface;
#[cfg(windows)]
use wry::WebViewExtWindows;
use wry::{http::Request, PageLoadEvent, Rect, WebContext, WebView, WebViewBuilder};

use crate::passwords::PW_CAPTURE_JS;
use crate::storage::download_target;
use crate::tab::Tab;
use crate::url_utils::{file_name_from_url, is_allowed_navigation_url, is_start_url, HOME};
use crate::{Cmd, TAB_HOTKEYS};

#[cfg(windows)]
pub(crate) fn request_suspend(view: &WebView, id: u32, proxy: &EventLoopProxy<Cmd>) -> bool {
    use webview2_com::{
        Microsoft::Web::WebView2::Win32::ICoreWebView2_3, TrySuspendCompletedHandler,
    };

    let controller = view.controller();
    let Ok(core) = (unsafe { controller.CoreWebView2() }) else {
        return false;
    };
    let Ok(core3) = core.cast::<ICoreWebView2_3>() else {
        return false;
    };
    let callback_proxy = proxy.clone();
    let handler = TrySuspendCompletedHandler::create(Box::new(move |status, successful| {
        let _ = callback_proxy.send_event(Cmd::TabSuspended(id, status.is_ok() && successful));
        Ok(())
    }));
    unsafe { core3.TrySuspend(&handler).is_ok() }
}

#[cfg(not(windows))]
pub(crate) fn request_suspend(_view: &WebView, _id: u32, _proxy: &EventLoopProxy<Cmd>) -> bool {
    false
}

#[cfg(windows)]
pub(crate) fn resume_view(view: &WebView) -> bool {
    use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2_3;

    let controller = view.controller();
    let Ok(core) = (unsafe { controller.CoreWebView2() }) else {
        return false;
    };
    let Ok(core3) = core.cast::<ICoreWebView2_3>() else {
        return false;
    };
    let mut suspended = Default::default();
    if unsafe { core3.IsSuspended(&mut suspended) }.is_err() || !suspended.as_bool() {
        return false;
    }
    unsafe { core3.Resume().is_ok() }
}

#[cfg(not(windows))]
pub(crate) fn resume_view(_view: &WebView) -> bool {
    false
}

#[cfg(windows)]
pub(crate) fn set_memory_target(view: &WebView, active: bool) {
    let level = if active {
        wry::MemoryUsageLevel::Normal
    } else {
        wry::MemoryUsageLevel::Low
    };
    let _ = view.set_memory_usage_level(level);
}

#[cfg(not(windows))]
pub(crate) fn set_memory_target(_view: &WebView, _active: bool) {}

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
    let is_start_page = url == HOME;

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
  else if (ctrl && shift && key === 'm') msg = 'drm-probe';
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

    let init = format!("{}\n{}", hotkey_script, PW_CAPTURE_JS);
    let builder = WebViewBuilder::with_web_context(ctx)
        .with_bounds(page_rect)
        .with_initialization_script(&init)
        .with_devtools(cfg!(debug_assertions))
        .with_navigation_handler(move |target| {
            // Wry loads the built-in start page through an in-memory data URL.
            // Permit it only for the Wist start page, never for ordinary website tabs.
            let is_internal_start = is_start_page
                && target
                    .get(.."data:text/html".len())
                    .is_some_and(|prefix| prefix.eq_ignore_ascii_case("data:text/html"));
            let allowed = is_internal_start || is_allowed_navigation_url(&target);
            if !allowed {
                elog!("navigation blocked by URL policy: {target:?}");
            }
            allowed
        })
        // ВАЖНО: это чужие сайты. Пропускаем только горячие клавиши; "go:" — только от стартовой страницы
        .with_ipc_handler(move |req: Request<String>| {
            let (parts, m) = req.into_parts();
            let from_web = parts.uri.scheme_str().is_some_and(|scheme| {
                scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https")
            });
            // перехват пароля: URI материализуем только для редкого pw-capture сообщения.
            if from_web {
                if let Some(rest) = m.strip_prefix("pw-capture:") {
                    let src = parts.uri.to_string();
                    let _ = p6.send_event(Cmd::Ui(format!("pw-capture:{id}\u{1}{src}\u{1}{rest}")));
                    return;
                }
            }
            let ok = TAB_HOTKEYS.contains(&m.as_str())
                || m == "devtools"
                || m == "drm-probe"
                || m.starts_with("tab-index:")
                || m == "overlay:pw"
                || (is_start_page
                    && (m.starts_with("icon-edit-cancel:")
                        || m == "icon-edit-done"
                        || m.starts_with("go:")));
            if ok {
                let _ = p6.send_event(Cmd::Ui(m));
            }
        });

    let builder = if url == HOME {
        builder.with_html(start.to_string())
    } else if is_allowed_navigation_url(url) {
        builder.with_url(url)
    } else {
        elog!("blocked unsafe initial tab URL: {url:?}");
        builder.with_html(start.to_string())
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
        .with_download_completed_handler(move |url, path, ok| {
            let _ = p5.send_event(Cmd::Downloaded(url, path, ok));
        })
        .with_on_page_load_handler(move |event, url| match event {
            PageLoadEvent::Started => {
                // Cmd::Loaded also raises the loading indicator, so one event is enough here.
                let _ = p1.send_event(Cmd::Loaded(id, url));
            }
            PageLoadEvent::Finished => {
                let _ = p1.send_event(Cmd::PageLoad(id, false));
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
    #[cfg(windows)]
    {
        use webview2_com::{
            ContainsFullScreenElementChangedEventHandler,
            Microsoft::Web::WebView2::Win32::{
                ICoreWebView2, ICoreWebView2_14,
                COREWEBVIEW2_SERVER_CERTIFICATE_ERROR_ACTION_CANCEL,
            },
            ServerCertificateErrorDetectedEventHandler,
        };

        let controller = view.controller();
        if let Ok(core) = unsafe { controller.CoreWebView2() } {
            let fullscreen_proxy = proxy.clone();
            let handler = ContainsFullScreenElementChangedEventHandler::create(Box::new(
                move |sender: Option<ICoreWebView2>, _args| {
                    if let Some(sender) = sender {
                        let mut contains_fullscreen = Default::default();
                        unsafe {
                            sender.ContainsFullScreenElement(&mut contains_fullscreen)?;
                        }
                        let state = if contains_fullscreen.as_bool() {
                            "1"
                        } else {
                            "0"
                        };
                        let _ = fullscreen_proxy.send_event(Cmd::Ui(format!("fs:{id}:{state}")));
                    }
                    Ok(())
                },
            ));
            let mut token = Default::default();
            let _ = unsafe { core.add_ContainsFullScreenElementChanged(&handler, &mut token) };

            // Не разрешаем обход ошибок TLS-сертификатов.
            match core.cast::<ICoreWebView2_14>() {
                Ok(core14) => {
                    let cert_handler = ServerCertificateErrorDetectedEventHandler::create(
                        Box::new(move |_sender, args| {
                            if let Some(args) = args {
                                unsafe {
                                    args.SetAction(
                                        COREWEBVIEW2_SERVER_CERTIFICATE_ERROR_ACTION_CANCEL,
                                    )?;
                                }
                                elog!("TLS: WebView2 отклонил соединение из-за ошибки сертификата");
                            }
                            Ok(())
                        }),
                    );
                    let mut cert_token = Default::default();
                    if let Err(e) = unsafe {
                        core14.add_ServerCertificateErrorDetected(&cert_handler, &mut cert_token)
                    } {
                        elog!("TLS: не удалось подключить обработчик сертификатов: {e}");
                    }
                }
                Err(e) => {
                    // Старые Runtime не имеют ICoreWebView2_14; стандартная TLS-страница
                    // WebView2 остаётся включённой и сама блокирует такие соединения.
                    elog!(
                        "TLS: расширенный обработчик недоступен, используется защита WebView2: {e}"
                    );
                }
            }
        }
    }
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
        suspended: false,
        suspend_pending: false,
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
    t.suspended = false;
    t.suspend_pending = false;
    t.restoring = true;
    t.probe = None;
    t.last_active = Instant::now();
}
