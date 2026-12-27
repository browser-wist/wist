pub(crate) const HOME: &str = "wist:home";

pub(crate) fn is_start_url(url: &str) -> bool {
    url == HOME || url.starts_with("about:") || url.is_empty()
}

pub(crate) fn file_name_from_url(url: &str) -> String {
    url.split('/')
        .next_back()
        .and_then(|s| s.split('?').next())
        .filter(|s| !s.is_empty())
        .unwrap_or("download.bin")
        .to_string()
}

pub(crate) fn to_url(text: &str, engine: &str) -> String {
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

pub(crate) fn is_web(url: &str) -> bool {
    url.starts_with("http://") || url.starts_with("https://")
}

#[cfg(test)]
mod tests {
    use super::{file_name_from_url, is_start_url, is_web, to_url, HOME};

    #[test]
    fn recognizes_internal_and_web_urls() {
        assert!(is_start_url(HOME));
        assert!(is_start_url("about:blank"));
        assert!(!is_start_url("https://example.com"));
        assert!(is_web("https://example.com"));
        assert!(is_web("http://example.com"));
        assert!(!is_web("wist:home"));
    }

    #[test]
    fn converts_search_text_and_domain_to_url() {
        assert_eq!(to_url("example.com", "google"), "https://example.com");
        assert_eq!(
            to_url("red fox", "google"),
            "https://www.google.com/search?q=red fox"
        );
        assert_eq!(to_url("a&b", "ddg"), "https://duckduckgo.com/?q=a%26b");
        assert_eq!(
            to_url("cats", "brave"),
            "https://search.brave.com/search?q=cats"
        );
    }

    #[test]
    fn extracts_download_filename() {
        assert_eq!(
            file_name_from_url("https://example.com/file.zip?token=1"),
            "file.zip"
        );
        assert_eq!(file_name_from_url("https://example.com/"), "download.bin");
    }
}
