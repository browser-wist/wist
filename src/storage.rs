use crate::elog;
use serde_json::json;
use std::path::PathBuf;
use std::sync::OnceLock;

#[derive(Clone)]
pub(crate) struct Download {
    pub(crate) url: String,
    pub(crate) path: PathBuf,
    pub(crate) status: String,
}

#[derive(Clone)]
pub(crate) struct Mark {
    pub(crate) url: String,
    pub(crate) title: String,
}

static DATA_DIR: OnceLock<Option<PathBuf>> = OnceLock::new();

pub(crate) fn data_dir() -> Option<PathBuf> {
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
pub(crate) fn dir_writable(dir: &std::path::Path) -> bool {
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

pub(crate) fn downloads_dir() -> PathBuf {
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

pub(crate) fn download_target(name: &str) -> PathBuf {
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

pub(crate) fn data_file(name: &str) -> PathBuf {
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
pub(crate) fn load(name: &str) -> Vec<Mark> {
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

pub(crate) fn save(name: &str, marks: &[Mark]) {
    let text: String = marks
        .iter()
        .map(|m| format!("{}\t{}\n", m.url, m.title))
        .collect();
    if let Err(e) = std::fs::write(data_file(name), text) {
        elog!("не сохранился {name}: {e}");
    }
}

pub(crate) fn load_downloads() -> Vec<Download> {
    let path = data_file("downloads.json");
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Vec::new();
    };

    text.lines()
        .filter_map(|line| {
            let entry: serde_json::Value = match serde_json::from_str(line) {
                Ok(entry) => entry,
                Err(error) => {
                    elog!("пропущена повреждённая запись загрузки: {error}");
                    return None;
                }
            };
            let url = entry.get("url")?.as_str()?.to_string();
            let path = PathBuf::from(entry.get("path")?.as_str()?);
            if path.as_os_str().is_empty() {
                return None;
            }

            let mut status = entry.get("status")?.as_str()?.to_string();
            match status.as_str() {
                // Активные операции не переживают завершение процесса WebView2.
                "качается" => status = "прервано".into(),
                "проверка" => status = "не проверено".into(),
                // Не показываем отсутствующий или пустой файл как успешно загруженный.
                "готово"
                    if !std::fs::metadata(&path)
                        .is_ok_and(|metadata| metadata.is_file() && metadata.len() > 0) =>
                {
                    status = "файл отсутствует".into();
                }
                _ => {}
            }

            Some(Download { url, path, status })
        })
        .collect()
}

pub(crate) fn save_downloads(downloads: &[Download]) {
    let mut text = String::new();
    for d in downloads {
        text.push_str(
            &json!({
                "url": d.url,
                "path": d.path.to_string_lossy(),
                "status": d.status,
                "pct": crate::progress::pct(&d.path),
                "eta": crate::progress::eta(&d.path),
            })
            .to_string(),
        );
        text.push('\n');
    }
    if let Err(e) = std::fs::write(data_file("downloads.json"), text) {
        elog!("не сохранились загрузки: {e}");
    }
}

pub(crate) fn downloads_json(downloads: &[Download], limit: usize) -> serde_json::Value {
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
                "pct": crate::progress::pct(&d.path),
                "eta": crate::progress::eta(&d.path),
                "url": d.url,
            })
        })
        .collect::<Vec<_>>()
        .into()
}
