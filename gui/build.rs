use std::{env, fs, path::PathBuf};

#[path = "src/app_icon.rs"]
mod app_icon;

fn main() -> std::io::Result<()> {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=src/app_icon.rs");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return Ok(());
    }

    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let mut icons = ico::IconDir::new(ico::ResourceType::Icon);
    for size in [16, 20, 24, 32, 40, 48, 64, 96, 128, 256] {
        let image = ico::IconImage::from_rgba_data(size, size, app_icon::rgba(size));
        icons.add_entry(ico::IconDirEntry::encode(&image)?);
    }
    icons.write(fs::File::create(out.join("codex-report.ico"))?)?;
    // GPUI's Windows platform loads icon resource 1 for its window class.
    let rc = out.join("codex-report.rc");
    fs::write(&rc, "1 ICON \"codex-report.ico\"\n")?;
    embed_resource::compile(rc, embed_resource::ParamsIncludeDirs([&out]))
        .manifest_required()
        .expect("could not embed the Windows application icon");
    Ok(())
}
