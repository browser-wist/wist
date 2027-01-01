// Interface font: bundled OFL fonts, only the selected one is embedded into the theme CSS.
use std::sync::Mutex;

static CURRENT: Mutex<Option<String>> = Mutex::new(None);

pub(crate) fn current() -> String {
    let mut c = CURRENT.lock().unwrap();
    c.get_or_insert_with(|| {
        crate::storage::load("font.txt")
            .into_iter()
            .next()
            .map(|m| m.title)
            .unwrap_or_default()
    })
    .clone()
}

// Empty id keeps the original Wist look.
pub(crate) fn set(id: &str) {
    if !matches!(
        id,
        "" | "segoe" | "inter" | "onest" | "jetbrains" | "dotmatrix"
    ) {
        return;
    }
    *CURRENT.lock().unwrap() = Some(id.to_string());
    crate::storage::save(
        "font.txt",
        &[crate::Mark {
            url: "font".into(),
            title: id.into(),
        }],
    );
}

fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16
            | (*c.get(1).unwrap_or(&0) as u32) << 8
            | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            out.push(if i <= c.len() {
                T[(n >> (18 - 6 * i)) as usize & 63] as char
            } else {
                '='
            });
        }
    }
    out
}

pub(crate) fn css() -> String {
    let bytes: &[u8] = match current().as_str() {
        "segoe" => return "body,body *{font-family:'Segoe UI',sans-serif!important}".into(),
        "inter" => include_bytes!("fonts/Inter.ttf"),
        "onest" => include_bytes!("fonts/Onest.ttf"),
        "jetbrains" => include_bytes!("fonts/JetBrainsMono.ttf"),
        "dotmatrix" => include_bytes!("fonts/DotMatrix.woff2"),
        _ => return String::new(),
    };
    format!(
        "@font-face{{font-family:'WistUI';src:url(data:font/{};base64,{});font-weight:100 900}}body,body *{{font-family:'WistUI','Segoe UI',sans-serif!important}}",
        if current() == "dotmatrix" { "woff2" } else { "ttf" },
        base64(bytes)
    )
}
