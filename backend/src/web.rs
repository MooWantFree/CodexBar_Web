use axum::{
    http::{header, StatusCode},
    response::{Html, IntoResponse, Response},
};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::sync::LazyLock;

static ASSETS: &[(&str, &str, &[u8])] = include!(concat!(env!("OUT_DIR"), "/assets.rs"));
static INDEX: LazyLock<String> = LazyLock::new(|| {
    let mut html = include_str!("../../src/codex_token_report/templates/index.html").to_owned();
    for &(name, _, bytes) in ASSETS {
        let path = format!("/static/webui/{name}");
        html = html.replace(
            &format!("{{{{ url_for('static', path='webui/{name}') }}}}"),
            &path,
        );
        if let Some((stem, _)) = name.split_once('.') {
            let digest = hex::encode(Sha256::digest(bytes));
            html = html.replace(&format!("{{{{ {stem}_version }}}}"), &digest[..16]);
        }
    }
    html
});

pub fn asset(name: &str) -> Response {
    match ASSETS.iter().find(|a| a.0 == name) {
        Some(&(_, mime, bytes)) => (
            [
                (header::CONTENT_TYPE, mime),
                (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            ],
            bytes,
        )
            .into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}
pub fn index(config: Value) -> Response {
    let mut page = INDEX.clone();
    for (key, tag) in [
        ("defaultStart", "default_start"),
        ("defaultEnd", "default_end"),
        ("minimumDate", "minimum_date"),
        ("maximumDate", "maximum_date"),
        ("timezone", "timezone"),
        ("codexHome", "codex_home"),
    ] {
        let escaped = config[key]
            .as_str()
            .unwrap_or_default()
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace('"', "&quot;")
            .replace('\'', "&#39;");
        page = page.replace(&format!("{{{{ {tag} }}}}"), &escaped);
    }
    Html(page).into_response()
}
