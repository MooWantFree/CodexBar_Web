use std::{env, fmt::Write, fs, path::PathBuf};
fn main() {
    if env::var_os("CARGO_FEATURE_WEB").is_none() {
        return;
    }
    let base = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap())
        .join("../src/codex_token_report/static/webui");
    println!("cargo:rerun-if-changed={}", base.display());
    let mut entries = fs::read_dir(&base)
        .expect("Run npm run build in frontend first")
        .map(|e| e.unwrap().path())
        .collect::<Vec<_>>();
    entries.sort();
    let mut source = String::from("&[\n");
    for path in entries {
        if !path.is_file() {
            continue;
        }
        let mime = match path.extension().and_then(|v| v.to_str()) {
            Some("js") => "text/javascript; charset=utf-8",
            Some("css") => "text/css; charset=utf-8",
            Some("svg") => "image/svg+xml",
            Some("woff2") => "font/woff2",
            Some("png") => "image/png",
            _ => continue,
        };
        let name = path.file_name().unwrap().to_str().unwrap();
        writeln!(
            source,
            "({name:?},{mime:?},include_bytes!({path:?}) as &[u8]),"
        )
        .unwrap();
    }
    source.push(']');
    fs::write(
        PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("assets.rs"),
        source,
    )
    .unwrap();
}
