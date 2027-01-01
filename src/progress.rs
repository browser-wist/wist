// Download progress taken straight from WebView2 (wry only reports start and finish).
use crate::Cmd;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tao::event_loop::EventLoopProxy;
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::{BytesReceivedChangedEventHandler, DownloadStartingEventHandler};
use windows::core::{Interface, PWSTR};
use windows::Win32::System::WinRT::EventRegistrationToken;
use wry::WebViewExtWindows;

struct Item {
    path: PathBuf,
    got: i64,
    total: i64,
    start: Instant,
}
static ITEMS: Mutex<Vec<Item>> = Mutex::new(Vec::new());

pub(crate) fn pct(path: &Path) -> Option<u8> {
    let items = ITEMS.lock().unwrap();
    let i = items.iter().rev().find(|i| i.path.as_path() == path)?;
    (i.total > 0).then(|| (i.got.saturating_mul(100) / i.total).clamp(0, 100) as u8)
}

pub(crate) fn eta(path: &Path) -> Option<u64> {
    let items = ITEMS.lock().unwrap();
    let i = items.iter().rev().find(|i| i.path.as_path() == path)?;
    let secs = i.start.elapsed().as_secs_f64();
    if i.total <= 0 || i.got <= 0 || secs < 1.0 {
        return None;
    }
    Some(((i.total - i.got).max(0) as f64 / (i.got as f64 / secs)).ceil() as u64)
}

pub(crate) fn attach(view: &wry::WebView, proxy: EventLoopProxy<Cmd>) {
    let _ = unsafe { hook(view, proxy) };
}

unsafe fn hook(view: &wry::WebView, proxy: EventLoopProxy<Cmd>) -> windows::core::Result<()> {
    let core: ICoreWebView2_4 = view.controller().CoreWebView2()?.cast()?;
    let handler = DownloadStartingEventHandler::create(Box::new(move |_, args| {
        let Some(args) = args else { return Ok(()) };
        let op = unsafe { args.DownloadOperation()? };
        let proxy = proxy.clone();
        let start = Instant::now();
        let mut sent: Option<Instant> = None;
        let changed = BytesReceivedChangedEventHandler::create(Box::new(move |op, _| {
            let Some(op) = op else { return Ok(()) };
            let (mut got, mut total, mut result_file_path) = (0i64, 0i64, PWSTR::null());
            unsafe {
                op.BytesReceived(&mut got)?;
                op.TotalBytesToReceive(&mut total)?;
                op.ResultFilePath(&mut result_file_path)?;
            }
            let result_path = webview2_com::take_pwstr(result_file_path);
            if result_path.is_empty() {
                return Ok(());
            }
            let path = PathBuf::from(result_path);
            {
                let mut items = ITEMS.lock().unwrap();
                match items.iter_mut().find(|i| i.path == path) {
                    Some(i) => {
                        i.got = got;
                        i.total = total;
                        i.start = start;
                    }
                    None => items.push(Item {
                        path,
                        got,
                        total,
                        start,
                    }),
                }
                if items.len() > 40 {
                    items.remove(0);
                }
            }
            if sent.is_none_or(|t| t.elapsed() >= Duration::from_millis(500)) {
                sent = Some(Instant::now());
                let _ = proxy.send_event(Cmd::Ui("dl-progress".into()));
            }
            Ok(())
        }));
        let mut token = EventRegistrationToken::default();
        unsafe { op.add_BytesReceivedChanged(&changed, &mut token)? };
        Ok(())
    }));
    let mut token = EventRegistrationToken::default();
    core.add_DownloadStarting(&handler, &mut token)
}
