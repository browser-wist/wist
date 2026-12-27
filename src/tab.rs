use std::time::Instant;
use wry::WebView;

pub(crate) struct Tab {
    pub(crate) id: u32,
    pub(crate) view: Option<WebView>, // None = вкладка выгружена (остались только url/title/zoom)
    pub(crate) url: String,
    pub(crate) title: String,
    pub(crate) zoom: f64,
    pub(crate) last_active: Instant, // когда вкладку в последний раз видели активной
    pub(crate) probe: Option<Instant>, // идёт проверка «играет ли звук/видео»
    pub(crate) restoring: bool,      // только что подняли из выгрузки: не писать в историю повторно
}

impl Tab {
    pub(crate) fn eval(&self, js: &str) {
        if let Some(v) = &self.view {
            let _ = v.evaluate_script(js);
        }
    }
    pub(crate) fn load_url(&self, url: &str) {
        if let Some(v) = &self.view {
            let _ = v.load_url(url);
        }
    }
    pub(crate) fn load_html(&self, html: &str) {
        if let Some(v) = &self.view {
            let _ = v.load_html(html);
        }
    }
}
