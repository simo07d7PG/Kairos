//! Runs the Tauri build step. The real UI is the web UI that `kairos-server` embeds from
//! `web/dist`; this window's own pages are only the loading and error screens. A build for the
//! installer must not ship without it, so CI sets `KAIROS_REQUIRE_WEB_UI` and a missing
//! `web/dist` then fails the build instead of producing an app that shows a placeholder.

fn main() {
    println!("cargo:rerun-if-env-changed=KAIROS_REQUIRE_WEB_UI");
    let dist = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../web/dist/index.html");
    if std::env::var_os("KAIROS_REQUIRE_WEB_UI").is_some() && !dist.is_file() {
        panic!(
            "web/dist/index.html is missing: build the web UI first (cd web && npm ci && npm run build)"
        );
    }
    tauri_build::build();
}
