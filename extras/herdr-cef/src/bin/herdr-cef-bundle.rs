//! Builds `HerdrCef.app` (macOS): the host, its helper apps and the CEF framework.
//!
//!   cargo run --bin herdr-cef-bundle -- <output dir>

#[cfg(target_os = "macos")]
fn main() -> anyhow::Result<()> {
    use cef::build_util::mac::{BundleInfo, build_bundle};
    let output = std::env::args().nth(1).unwrap_or_else(|| "target/bundle".into());
    std::fs::create_dir_all(&output)?;
    let info = BundleInfo {
        name: "herdr-cef".into(),
        identifier: "dev.herdr.cef-browser".into(),
        display_name: "Herdr Browser".into(),
        development_region: "English".into(),
        version: semver::Version::new(0, 1, 0),
    };
    let path = build_bundle(std::path::Path::new(&output), "herdr-cef", info)?;
    println!("{}", path.display());
    Ok(())
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("only macOS needs an app bundle");
}
