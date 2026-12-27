// Локальное зашифрованное хранилище паролей Wist.
//
// Файл vault.bin:  "WISTV1" | m_cost u32 | t_cost u32 | p_cost u32 | salt[16] | nonce[24] | шифртекст
//   * ключ = Argon2id(мастер-пароль, salt, параметры из заголовка)
//   * шифр = XChaCha20-Poly1305; всё до nonce идёт как AAD, так что правка заголовка ломает расшифровку
//   * nonce новый при каждом сохранении, запись через временный файл + rename
// Файл самодостаточен: скопируйте его на другой ПК, и он откроется тем же мастер-паролем.

use argon2::{Algorithm, Argon2, Params, Version};
use chacha20poly1305::{
    aead::{Aead, KeyInit, Payload},
    Key, XChaCha20Poly1305, XNonce,
};
use serde_json::{json, Value};
use std::path::PathBuf;
use zeroize::{Zeroize, Zeroizing};

const MAGIC: &[u8; 6] = b"WISTV1";
const SALT_LEN: usize = 16;
const NONCE_LEN: usize = 24;
const AAD_LEN: usize = 6 + 12 + SALT_LEN; // magic + 3×u32 + salt
const HEADER_LEN: usize = AAD_LEN + NONCE_LEN;

// 32 МиБ, 3 прохода, 1 поток: ~0.1–0.3 с на разблокировку; память освобождается сразу после
const M_COST: u32 = 32 * 1024;
const T_COST: u32 = 3;
const P_COST: u32 = 1;

#[derive(Clone)]
pub struct Entry {
    pub id: u64,
    pub origin: String,
    pub user: String,
    pub pass: String,
    pub note: String,
}

impl Drop for Entry {
    fn drop(&mut self) {
        self.pass.zeroize();
        self.user.zeroize();
        self.note.zeroize();
    }
}

pub struct Vault {
    key: Zeroizing<[u8; 32]>,
    salt: [u8; SALT_LEN],
    params: [u32; 3],
    next_id: u64,
    pub entries: Vec<Entry>,
}

pub enum UnlockError {
    Wrong,
    Other(String),
}

pub enum Upsert {
    Added,
    Updated,
    Same,
}

pub fn path() -> PathBuf {
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from))
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("Wist").join("vault.bin")
}

pub fn exists() -> bool {
    path().is_file()
}

fn derive(master: &str, salt: &[u8], p: [u32; 3]) -> Result<Zeroizing<[u8; 32]>, String> {
    let params = Params::new(p[0], p[1], p[2], Some(32)).map_err(|e| e.to_string())?;
    let argon = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
    let mut key = Zeroizing::new([0u8; 32]);
    argon
        .hash_password_into(master.as_bytes(), salt, &mut key[..])
        .map_err(|e| e.to_string())?;
    Ok(key)
}

pub fn create(master: &str) -> Result<Vault, String> {
    if exists() {
        return Err("хранилище уже существует".into());
    }
    let mut salt = [0u8; SALT_LEN];
    getrandom::getrandom(&mut salt).map_err(|e| e.to_string())?;
    let params = [M_COST, T_COST, P_COST];
    let key = derive(master, &salt, params)?;
    let v = Vault {
        key,
        salt,
        params,
        next_id: 1,
        entries: Vec::new(),
    };
    v.save()?;
    Ok(v)
}

pub fn unlock(master: &str) -> Result<Vault, UnlockError> {
    let other = |s: &str| UnlockError::Other(s.to_string());
    let data = std::fs::read(path()).map_err(|e| UnlockError::Other(e.to_string()))?;
    if data.len() < HEADER_LEN + 16 || &data[..6] != MAGIC {
        return Err(other("файл хранилища повреждён или другого формата"));
    }
    let rd = |i: usize| u32::from_le_bytes([data[i], data[i + 1], data[i + 2], data[i + 3]]);
    let params = [rd(6), rd(10), rd(14)];
    // защита от «подсунутого» файла с безумными параметрами
    if params[0] > (1 << 20) || params[1] == 0 || params[1] > 20 || params[2] == 0 || params[2] > 8
    {
        return Err(other("неподдерживаемые параметры шифрования"));
    }
    let mut salt = [0u8; SALT_LEN];
    salt.copy_from_slice(&data[18..34]);
    let key = derive(master, &salt, params).map_err(UnlockError::Other)?;

    let cipher = XChaCha20Poly1305::new(Key::from_slice(&key[..]));
    let nonce = XNonce::from_slice(&data[AAD_LEN..HEADER_LEN]);
    let plain = Zeroizing::new(
        cipher
            .decrypt(
                nonce,
                Payload {
                    msg: &data[HEADER_LEN..],
                    aad: &data[..AAD_LEN],
                },
            )
            .map_err(|_| UnlockError::Wrong)?,
    );

    let v: Value = serde_json::from_slice(plain.as_slice())
        .map_err(|_| other("содержимое хранилища не читается"))?;
    let mut next_id = v["next"].as_u64().unwrap_or(1);
    let mut entries = Vec::new();
    if let Some(arr) = v["entries"].as_array() {
        for e in arr {
            let s = |k: &str| e[k].as_str().unwrap_or("").to_string();
            let id = e["id"].as_u64().unwrap_or(0);
            entries.push(Entry {
                id,
                origin: s("o"),
                user: s("u"),
                pass: s("p"),
                note: s("n"),
            });
            next_id = next_id.max(id + 1);
        }
    }
    Ok(Vault {
        key,
        salt,
        params,
        next_id,
        entries,
    })
}

impl Vault {
    pub fn save(&self) -> Result<(), String> {
        let arr: Vec<Value> = self
            .entries
            .iter()
            .map(|e| json!({"id": e.id, "o": e.origin, "u": e.user, "p": e.pass, "n": e.note}))
            .collect();
        let mut payload = json!({"v": 1, "next": self.next_id, "entries": arr});
        let plain = Zeroizing::new(serde_json::to_vec(&payload).map_err(|e| e.to_string())?);
        // json! создал отдельные String-копии паролей. Очищаем их после сериализации,
        // чтобы в памяти оставался только Zeroizing-буфер с открытым текстом.
        if let Some(entries) = payload.get_mut("entries").and_then(Value::as_array_mut) {
            for entry in entries {
                if let Value::String(pass) = &mut entry["p"] {
                    pass.zeroize();
                }
            }
        }

        let mut out: Vec<u8> = Vec::with_capacity(HEADER_LEN + plain.len() + 16);
        out.extend_from_slice(MAGIC);
        for p in self.params {
            out.extend_from_slice(&p.to_le_bytes());
        }
        out.extend_from_slice(&self.salt);
        let aad = out.clone();

        let mut nonce = [0u8; NONCE_LEN];
        getrandom::getrandom(&mut nonce).map_err(|e| e.to_string())?;
        let cipher = XChaCha20Poly1305::new(Key::from_slice(&self.key[..]));
        let ct = cipher
            .encrypt(
                XNonce::from_slice(&nonce),
                Payload {
                    msg: plain.as_slice(),
                    aad: &aad,
                },
            )
            .map_err(|_| "ошибка шифрования".to_string())?;
        out.extend_from_slice(&nonce);
        out.extend_from_slice(&ct);

        let p = path();
        if let Some(dir) = p.parent() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        let tmp = p.with_extension("tmp");
        std::fs::write(&tmp, &out).map_err(|e| e.to_string())?;
        std::fs::rename(&tmp, &p).map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn upsert(&mut self, origin: &str, user: &str, pass: &str, note: Option<&str>) -> Upsert {
        if let Some(e) = self
            .entries
            .iter_mut()
            .find(|e| e.origin == origin && e.user == user)
        {
            let mut changed = false;
            if e.pass != pass {
                e.pass = pass.to_string();
                changed = true;
            }
            if let Some(n) = note {
                if e.note != n {
                    e.note = n.to_string();
                    changed = true;
                }
            }
            return if changed {
                Upsert::Updated
            } else {
                Upsert::Same
            };
        }
        let id = self.next_id;
        self.next_id += 1;
        self.entries.push(Entry {
            id,
            origin: origin.to_string(),
            user: user.to_string(),
            pass: pass.to_string(),
            note: note.unwrap_or("").to_string(),
        });
        Upsert::Added
    }

    // pass = None или пусто: пароль не меняем
    pub fn edit(
        &mut self,
        id: u64,
        origin: &str,
        user: &str,
        pass: Option<&str>,
        note: &str,
    ) -> bool {
        if let Some(e) = self.entries.iter_mut().find(|e| e.id == id) {
            e.origin = origin.to_string();
            e.user = user.to_string();
            e.note = note.to_string();
            if let Some(p) = pass.filter(|p| !p.is_empty()) {
                e.pass = p.to_string();
            }
            true
        } else {
            false
        }
    }

    pub fn remove(&mut self, id: u64) -> bool {
        let before = self.entries.len();
        self.entries.retain(|e| e.id != id);
        self.entries.len() != before
    }

    // CSV (Chrome / Edge / Firefox): возвращает (импортировано, пропущено)
    pub fn import_csv(&mut self, text: &str) -> (usize, usize) {
        let rows = parse_csv(text);
        let Some(head) = rows.first() else {
            return (0, 0);
        };
        let head: Vec<String> = head.iter().map(|h| h.trim().to_lowercase()).collect();
        let col = |names: &[&str]| head.iter().position(|h| names.contains(&h.as_str()));
        let (Some(ci_url), Some(ci_pass)) = (
            col(&[
                "url",
                "login_uri",
                "origin",
                "website",
                "web site",
                "hostname",
            ]),
            col(&["password", "login_password"]),
        ) else {
            return (0, rows.len().saturating_sub(1));
        };
        let ci_user = col(&["username", "login", "login_username", "user", "email"]);
        let ci_note = col(&["note", "notes"]);

        let (mut ok, mut skipped) = (0usize, 0usize);
        for r in rows.iter().skip(1) {
            let get = |i: usize| r.get(i).map(|s| s.trim()).unwrap_or("");
            let url = get(ci_url);
            let url = if url.contains("://") {
                url.to_string()
            } else {
                format!("https://{url}")
            };
            let pass = r.get(ci_pass).map(|s| s.as_str()).unwrap_or("");
            let user = ci_user.map(get).unwrap_or("");
            let note = ci_note.map(get).unwrap_or("");
            match origin_of(&url) {
                Some(o) if !pass.is_empty() => {
                    self.upsert(
                        &o,
                        user,
                        pass,
                        if note.is_empty() { None } else { Some(note) },
                    );
                    ok += 1;
                }
                _ => skipped += 1,
            }
        }
        (ok, skipped)
    }
}

impl Drop for Vault {
    fn drop(&mut self) {
        self.salt.zeroize();
        // key — Zeroizing, записи — через Drop у Entry
    }
}

// Origin вида "https://host[:порт]". Пускаем только https (и http для localhost):
// пароль по голому http уходит в открытом виде, подставлять его туда нельзя.
pub fn origin_of(url: &str) -> Option<String> {
    let url = url.trim();
    let (scheme, rest) = url.split_once("://")?;
    let scheme = scheme.to_ascii_lowercase();
    if scheme != "https" && scheme != "http" {
        return None;
    }
    // authority кончается на первом / \ ? # — как и в браузере (обратный слэш считается слэшем)
    let end = rest.find(['/', '\\', '?', '#']).unwrap_or(rest.len());
    // всё до последней '@' — логин:пароль, настоящий хост после неё (https://good.com@evil.com — это evil.com)
    let hostport = rest[..end].rsplit('@').next()?.to_ascii_lowercase();
    if hostport.is_empty()
        || hostport
            .chars()
            .any(|c| c.is_whitespace() || c.is_control())
    {
        return None;
    }
    let (host, port) = if hostport.starts_with('[') {
        let close = hostport.find(']')?;
        let host = &hostport[..=close];
        hostport.get(1..close)?.parse::<std::net::Ipv6Addr>().ok()?;
        let suffix = &hostport[close + 1..];
        let port = if suffix.is_empty() {
            None
        } else {
            Some(suffix.strip_prefix(':')?.parse::<u16>().ok()?)
        };
        (host, port)
    } else {
        let mut parts = hostport.split(':');
        let host = parts.next()?;
        let port = match parts.next() {
            Some(value) if !value.is_empty() => Some(value.parse::<u16>().ok()?),
            Some(_) => return None,
            None => None,
        };
        if parts.next().is_some() {
            return None; // IPv6 без квадратных скобок запрещён.
        }
        (host, port)
    };

    if host.is_empty()
        || !host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ':' | '[' | ']'))
    {
        return None;
    }
    if scheme == "http" && !matches!(host, "localhost" | "127.0.0.1" | "[::1]") {
        return None;
    }

    let default_port = if scheme == "https" {
        Some(443)
    } else {
        Some(80)
    };
    let normalized = if port == default_port {
        host.to_string()
    } else if let Some(port) = port {
        format!("{host}:{port}")
    } else {
        host.to_string()
    };
    Some(format!("{scheme}://{normalized}"))
}

// Минимальный RFC 4180: кавычки, "" внутри кавычек, переводы строк внутри поля, BOM
pub fn parse_csv(text: &str) -> Vec<Vec<String>> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut row: Vec<String> = Vec::new();
    let mut field = String::new();
    let mut quoted = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if quoted {
            if c == '"' {
                if chars.peek() == Some(&'"') {
                    field.push('"');
                    chars.next();
                } else {
                    quoted = false;
                }
            } else {
                field.push(c);
            }
        } else {
            match c {
                '"' if field.is_empty() => quoted = true,
                ',' => row.push(std::mem::take(&mut field)),
                '\r' => {}
                '\n' => {
                    row.push(std::mem::take(&mut field));
                    if !(row.len() == 1 && row[0].is_empty()) {
                        rows.push(std::mem::take(&mut row));
                    } else {
                        row.clear();
                    }
                }
                _ => field.push(c),
            }
        }
    }
    if !field.is_empty() || !row.is_empty() {
        row.push(field);
        rows.push(row);
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::{origin_of, parse_csv};

    #[test]
    fn origin_normalizes_scheme_host_and_default_port() {
        assert_eq!(
            origin_of("HTTPS://User:Pass@Example.COM:443/login"),
            Some("https://example.com".to_string())
        );
        assert_eq!(
            origin_of("https://example.com:8443/path"),
            Some("https://example.com:8443".to_string())
        );
        assert_eq!(
            origin_of("http://localhost:80/login"),
            Some("http://localhost".to_string())
        );
    }

    #[test]
    fn origin_rejects_invalid_ports_and_malformed_ipv6() {
        assert_eq!(origin_of("https://example.com:abc"), None);
        assert_eq!(origin_of("https://example.com:65536"), None);
        assert_eq!(origin_of("https://example.com:"), None);
        assert_eq!(origin_of("https://[::1]:abc"), None);
        assert_eq!(origin_of("https://[::1]suffix"), None);
        assert_eq!(origin_of("https://::1"), None);
        assert_eq!(origin_of("http://example.com"), None);
    }

    #[test]
    fn origin_uses_host_after_userinfo() {
        assert_eq!(
            origin_of("https://good.example@evil.example/path"),
            Some("https://evil.example".to_string())
        );
    }

    #[test]
    fn csv_supports_bom_escaped_quotes_and_multiline_fields() {
        let csv = "\u{feff}url,username,password,note\r\nhttps://example.com,alice,\"p\"\"ass\",\"first line\nsecond line\"\r\n";
        let rows = parse_csv(csv);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1][1], "alice");
        assert_eq!(rows[1][2], "p\"ass");
        assert_eq!(rows[1][3], "first line\nsecond line");
    }
}
