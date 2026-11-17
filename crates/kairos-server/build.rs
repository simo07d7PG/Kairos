//! Embeds the built web UI (`web/dist`) when it exists. Without it the
//! server still builds and serves a page explaining how to build the UI.

use std::path::Path;

fn main() {
    let dist = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../web/dist");
    println!("cargo:rustc-check-cfg=cfg(web_ui)");
    println!("cargo:rerun-if-changed={}", dist.display());
    if dist.join("index.html").is_file() {
        println!("cargo:rustc-cfg=web_ui");
    }
}
