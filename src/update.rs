use serde_json::json;
use std::cmp::Ordering;
use std::time::Duration;

const RELEASE_LATEST: &str = "https://github.com/browser-wist/wist/releases/latest";
const RELEASE_ASSETS: &str = "https://github.com/browser-wist/wist/releases/expanded_assets/";

fn fetch_text(url: &str) -> Result<(String, String), String> {
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(10))
        .timeout_read(Duration::from_secs(20))
        .timeout_write(Duration::from_secs(20))
        .build();
    let response = agent
        .get(url)
        .set(
            "User-Agent",
            concat!("WistBrowser/", env!("CARGO_PKG_VERSION")),
        )
        .set("Accept", "text/html,application/atom+xml")
        .call()
        .map_err(|error| format!("HTTP request failed: {error}"))?;
    let final_url = response.get_url().to_string();
    let body = response
        .into_string()
        .map_err(|error| format!("Failed to read response: {error}"))?;
    Ok((final_url, body))
}

fn version_parts(value: &str) -> Option<[u64; 3]> {
    let value = value.trim().trim_start_matches(['v', 'V']);
    let mut parts = value.split('.');
    Some([
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
        parts
            .next()?
            .split(|c: char| !c.is_ascii_digit())
            .next()?
            .parse()
            .ok()?,
    ])
}

fn compare_versions(a: &str, b: &str) -> Option<Ordering> {
    Some(version_parts(a)?.cmp(&version_parts(b)?))
}

fn release_tag(final_url: &str) -> Option<&str> {
    final_url
        .split("/releases/tag/")
        .nth(1)
        .map(|tag| tag.split(['?', '#', '/']).next().unwrap_or(tag))
        .filter(|tag| !tag.is_empty() && tag.len() <= 80)
}

fn exe_assets(html: &str) -> Vec<serde_json::Value> {
    let mut assets = Vec::new();
    let mut rest = html;
    while let Some(index) = rest.find("href=\"") {
        rest = &rest[index + 6..];
        let Some(end) = rest.find('"') else { break };
        let href = &rest[..end];
        rest = &rest[end + 1..];
        let path = if href.starts_with("/browser-wist/wist/releases/download/") {
            href.to_string()
        } else if href.starts_with("https://github.com/browser-wist/wist/releases/download/") {
            href.trim_start_matches("https://github.com").to_string()
        } else {
            continue;
        };
        if !path.to_ascii_lowercase().ends_with(".exe") {
            continue;
        }
        let name = path.rsplit('/').next().unwrap_or("Wist-Setup.exe");
        let url = format!("https://github.com{path}");
        if !assets
            .iter()
            .any(|asset: &serde_json::Value| asset["url"] == url)
        {
            assets.push(json!({"name": name, "size": 0, "url": url}));
        }
        if assets.len() >= 8 {
            break;
        }
    }
    assets
}

pub fn check_latest() -> Result<(bool, serde_json::Value), String> {
    let (release_url, release_html) = fetch_text(RELEASE_LATEST)?;
    let tag = release_tag(&release_url)
        .ok_or_else(|| "GitHub did not redirect to a release tag".to_string())?;
    let comparison = compare_versions(tag, env!("CARGO_PKG_VERSION"))
        .ok_or_else(|| format!("Invalid release version: {tag}"))?;

    let assets_url = format!("{RELEASE_ASSETS}{tag}");
    let (_, assets_html) = fetch_text(&assets_url)?;
    let assets = exe_assets(&assets_html);
    if assets.is_empty() {
        return Err("No Windows installer (.exe) was found in the latest release".into());
    }

    let release_name = format!("Wist {tag}");
    let info = json!({
        "version": tag,
        "name": release_name,
        "publishedAt": "",
        "body": release_notes(tag, &release_html),
        "assets": assets,
        "url": release_url,
        "hasReleasePage": !release_html.is_empty()
    });
    Ok((comparison == Ordering::Greater, info))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_release_versions() {
        assert_eq!(compare_versions("v1.2.0", "1.1.9"), Some(Ordering::Greater));
        assert_eq!(compare_versions("1.1.3", "v1.1.3"), Some(Ordering::Equal));
        assert_eq!(compare_versions("1.0.9", "1.1.0"), Some(Ordering::Less));
        assert_eq!(compare_versions("latest", "1.0.0"), None);
    }

    #[test]
    fn extracts_release_tag_from_redirect() {
        assert_eq!(
            release_tag("https://github.com/browser-wist/wist/releases/tag/v1.2.0"),
            Some("v1.2.0")
        );
    }

    #[test]
    fn only_accepts_windows_installer_from_official_release_path() {
        let html = r#"
            <a href="/browser-wist/wist/releases/download/1.2.0/Wist-Setup-1.2.0.exe">Setup</a>
            <a href="https://github.com/browser-wist/wist/releases/download/1.2.0/notes.txt">Notes</a>
            <a href="https://evil.example/Wist-Setup.exe">Fake</a>
        "#;
        let assets = exe_assets(html);
        assert_eq!(assets.len(), 1);
        assert_eq!(assets[0]["name"], "Wist-Setup-1.2.0.exe");
        assert_eq!(
            assets[0]["url"],
            "https://github.com/browser-wist/wist/releases/download/1.2.0/Wist-Setup-1.2.0.exe"
        );
    }
}

fn release_body(html: &str) -> String {
    let Some(marker) = html.find("class=\"markdown-body") else {
        return String::new();
    };
    let Some(open_end) = html[marker..].find('>') else {
        return String::new();
    };
    let body_start = marker + open_end + 1;
    let Some(close_rel) = html[body_start..].find("</div>") else {
        return String::new();
    };
    let fragment = &html[body_start..body_start + close_rel];

    let mut plain = String::with_capacity(fragment.len());
    let mut in_tag = false;
    let mut tag = String::new();
    for ch in fragment.chars() {
        if ch == '<' {
            in_tag = true;
            tag.clear();
            continue;
        }
        if in_tag {
            if ch == '>' {
                let name = tag.trim().trim_start_matches('/');
                if name.starts_with('p')
                    || name.starts_with("li")
                    || name.starts_with("ul")
                    || name.starts_with("ol")
                    || name.starts_with('h')
                    || name.starts_with("br")
                {
                    plain.push('\n');
                }
                in_tag = false;
            } else {
                tag.push(ch);
            }
        } else {
            plain.push(ch);
        }
    }

    let decoded = decode_html_entities(&plain);
    decoded
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

fn decode_html_entities(input: &str) -> String {
    let mut output = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(index) = rest.find('&') {
        output.push_str(&rest[..index]);
        rest = &rest[index..];
        let Some(end) = rest.find(';') else {
            output.push_str(rest);
            return output;
        };
        if end > 12 {
            output.push('&');
            rest = &rest[1..];
            continue;
        }
        let entity = &rest[1..end];
        let decoded = match entity {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" | "#39" => Some('\''),
            "nbsp" => Some(' '),
            _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                u32::from_str_radix(&entity[2..], 16)
                    .ok()
                    .and_then(char::from_u32)
            }
            _ if entity.starts_with('#') => {
                entity[1..].parse::<u32>().ok().and_then(char::from_u32)
            }
            _ => None,
        };
        if let Some(ch) = decoded {
            output.push(ch);
            rest = &rest[end + 1..];
        } else {
            output.push('&');
            rest = &rest[1..];
        }
    }
    output.push_str(rest);
    output
}

#[cfg(test)]
mod release_body_tests {
    use super::*;

    #[test]
    fn extracts_and_decodes_release_notes() {
        let html = r#"<div class="markdown-body tmp-my-3"><p>Wist 1.2.0</p><ul><li>Исправлена работа &amp; интерфейс.</li><li>Добавлена &#x43; функция.</li></ul></div>"#;
        assert_eq!(
            release_body(html),
            "Wist 1.2.0\nИсправлена работа & интерфейс.\nДобавлена C функция."
        );
    }

    #[test]
    fn returns_empty_when_release_notes_are_missing() {
        assert!(release_body("<div>No notes</div>").is_empty());
    }
}

const RELEASE_ATOM: &str = "https://github.com/browser-wist/wist/releases.atom";

fn atom_release_body(atom: &str, tag: &str) -> String {
    let Some(mut entry) = atom.split("<entry>").find(|entry| entry.contains(tag)) else {
        return String::new();
    };
    if let Some(end) = entry.find("</entry>") {
        entry = &entry[..end];
    }
    let Some(content_start) = entry.find("<content") else {
        return String::new();
    };
    let Some(open_end) = entry[content_start..].find('>') else {
        return String::new();
    };
    let body_start = content_start + open_end + 1;
    let Some(body_end) = entry[body_start..].find("</content>") else {
        return String::new();
    };
    let xml_encoded_html = &entry[body_start..body_start + body_end];
    let html = decode_html_entities(xml_encoded_html);
    html_fragment_to_text(&html)
}

fn html_fragment_to_text(fragment: &str) -> String {
    let mut plain = String::with_capacity(fragment.len());
    let mut in_tag = false;
    let mut tag = String::new();
    for ch in fragment.chars() {
        if ch == '<' {
            in_tag = true;
            tag.clear();
            continue;
        }
        if in_tag {
            if ch == '>' {
                let name = tag.trim().trim_start_matches('/');
                if name.starts_with('p')
                    || name.starts_with("li")
                    || name.starts_with("ul")
                    || name.starts_with("ol")
                    || name.starts_with('h')
                    || name.starts_with("br")
                    || name.starts_with("div")
                {
                    plain.push('\n');
                }
                in_tag = false;
            } else {
                tag.push(ch);
            }
        } else {
            plain.push(ch);
        }
    }
    decode_html_entities(&plain)
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

fn release_notes(tag: &str, page_html: &str) -> String {
    let from_page = release_body(page_html);
    if !from_page.is_empty() {
        return from_page;
    }
    match fetch_text(RELEASE_ATOM) {
        Ok((_, atom)) => atom_release_body(&atom, tag),
        Err(error) => {
            crate::elog!("release notes Atom fallback failed: {error}");
            String::new()
        }
    }
}

pub fn download_installer(
    url: &str,
    cancelled: impl Fn() -> bool,
    mut on_progress: impl FnMut(u64, u64),
) -> Result<std::path::PathBuf, String> {
    use std::io::{Read, Write};

    let parsed = url::Url::parse(url).map_err(|e| format!("Invalid installer URL: {e}"))?;
    if parsed.scheme() != "https"
        || parsed.host_str() != Some("github.com")
        || !parsed
            .path()
            .starts_with("/browser-wist/wist/releases/download/")
    {
        return Err("Installer URL is outside the official Wist GitHub release".into());
    }
    let filename = parsed
        .path_segments()
        .and_then(|mut parts| parts.next_back())
        .filter(|name| {
            name.to_ascii_lowercase().ends_with(".exe")
                && name.len() <= 160
                && name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        })
        .ok_or_else(|| "Invalid installer filename".to_string())?;

    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(15))
        .timeout_read(Duration::from_secs(60))
        .timeout_write(Duration::from_secs(30))
        .build();
    let response = agent
        .get(url)
        .set(
            "User-Agent",
            concat!("WistBrowser/", env!("CARGO_PKG_VERSION")),
        )
        .call()
        .map_err(|e| format!("Installer download failed: {e}"))?;

    let final_url = url::Url::parse(response.get_url())
        .map_err(|e| format!("Invalid final download URL: {e}"))?;
    let final_host = final_url.host_str().unwrap_or_default();
    if final_url.scheme() != "https"
        || !(final_host == "github.com" || final_host.ends_with(".githubusercontent.com"))
    {
        return Err("GitHub redirected the installer to an untrusted host".into());
    }

    let total = response
        .header("Content-Length")
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(0);
    if total > 500 * 1024 * 1024 {
        return Err("Installer is unexpectedly large".into());
    }

    let directory = std::env::temp_dir().join("WistUpdate");
    std::fs::create_dir_all(&directory)
        .map_err(|e| format!("Cannot create update directory: {e}"))?;
    let destination = directory.join(filename);
    let partial = directory.join(format!("{filename}.download"));
    let mut output = std::fs::File::create(&partial)
        .map_err(|e| format!("Cannot create installer file: {e}"))?;
    let mut input = response.into_reader();
    let mut received = 0u64;
    let mut last_report = 0u64;
    let mut buffer = [0u8; 64 * 1024];
    loop {
        if cancelled() {
            let _ = std::fs::remove_file(&partial);
            return Err("Download cancelled".into());
        }
        let count = input
            .read(&mut buffer)
            .map_err(|e| format!("Installer download interrupted: {e}"))?;
        if count == 0 {
            break;
        }
        received = received.saturating_add(count as u64);
        if received > 500 * 1024 * 1024 {
            let _ = std::fs::remove_file(&partial);
            return Err("Installer exceeded the 500 MB safety limit".into());
        }
        output
            .write_all(&buffer[..count])
            .map_err(|e| format!("Cannot write installer: {e}"))?;
        if received.saturating_sub(last_report) >= 256 * 1024 {
            on_progress(received, total);
            last_report = received;
        }
    }
    if last_report != received {
        on_progress(received, total);
    }
    output
        .flush()
        .and_then(|_| output.sync_all())
        .map_err(|e| format!("Cannot finalize installer: {e}"))?;
    drop(output);

    if received < 1024 * 1024 {
        let _ = std::fs::remove_file(&partial);
        return Err("Downloaded installer is too small to be valid".into());
    }
    let mut check =
        std::fs::File::open(&partial).map_err(|e| format!("Cannot verify installer: {e}"))?;
    let mut signature = [0u8; 2];
    check
        .read_exact(&mut signature)
        .map_err(|e| format!("Cannot read installer signature: {e}"))?;
    if signature != *b"MZ" {
        let _ = std::fs::remove_file(&partial);
        return Err("Downloaded file is not a Windows executable".into());
    }
    if destination.exists() {
        std::fs::remove_file(&destination)
            .map_err(|e| format!("Cannot replace previous installer: {e}"))?;
    }
    std::fs::rename(&partial, &destination)
        .map_err(|e| format!("Cannot finalize installer path: {e}"))?;
    Ok(destination)
}
