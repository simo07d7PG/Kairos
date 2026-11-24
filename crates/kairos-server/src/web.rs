//! Serves the web UI built into the binary.

use axum::{
    body::Body,
    http::{HeaderValue, StatusCode, Uri, header},
    response::{IntoResponse, Response},
};

#[cfg(web_ui)]
static DIST: include_dir::Dir<'_> = include_dir::include_dir!("$CARGO_MANIFEST_DIR/../../web/dist");

const PLACEHOLDER: &str = "<!doctype html><html lang=\"en\"><meta charset=\"utf-8\"><title>Kairos</title>\
<body style=\"font-family: system-ui; max-width: 40rem; margin: 3rem auto; padding: 0 1rem\">\
<h1>Kairos</h1><p>The server is running, but this build does not include the web UI.</p>\
<p>Build it with <code>cd web &amp;&amp; npm ci &amp;&amp; npm run build</code>, then rebuild Kairos.</p></body></html>";

fn content_type(path: &str) -> &'static str {
    match path.rsplit('.').next().unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "ico" => "image/x-icon",
        "json" => "application/json",
        "webmanifest" => "application/manifest+json",
        "woff2" => "font/woff2",
        "txt" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

fn file(path: &str) -> Option<&'static [u8]> {
    #[cfg(web_ui)]
    {
        DIST.get_file(path).map(include_dir::File::contents)
    }
    #[cfg(not(web_ui))]
    {
        (path == "index.html").then_some(PLACEHOLDER.as_bytes())
    }
}

fn respond(path: &str, body: &'static [u8], immutable: bool) -> Response {
    let mut response = Response::new(Body::from(body));
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type(path)));
    headers.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    headers.insert(header::REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(
            "default-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; frame-src blob:; frame-ancestors 'none'",
        ),
    );
    let cache = if immutable { "public, max-age=31536000, immutable" } else { "no-cache" };
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static(cache));
    response
}

/// Any path that is not an API route: a built asset, or the app page so
/// client-side routes work on reload.
pub async fn static_file(uri: Uri) -> Response {
    let path = uri.path().trim_start_matches('/');
    if !path.is_empty()
        && let Some(body) = file(path)
    {
        return respond(path, body, path.starts_with("assets/"));
    }
    if path.starts_with("api/") || path.starts_with("assets/") {
        return StatusCode::NOT_FOUND.into_response();
    }
    match file("index.html") {
        Some(body) => respond("index.html", body, false),
        None => respond("index.html", PLACEHOLDER.as_bytes(), false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_policy_stays_strict() {
        let response = respond("index.html", b"x", false);
        let policy = response.headers()[header::CONTENT_SECURITY_POLICY].to_str().expect("csp");
        assert!(policy.starts_with("default-src 'self';"));
        // Previews of PDFs come from blob: URLs; nothing else loosens.
        assert!(policy.contains("frame-src blob:"));
        for forbidden in ["unsafe-eval", "script-src", "*"] {
            assert!(!policy.contains(forbidden), "{forbidden} in {policy}");
        }
        assert_eq!(content_type("assets/KaTeX_Main-Regular-B22Nviop.woff2"), "font/woff2");
    }

    #[test]
    fn content_types_cover_built_assets() {
        assert_eq!(content_type("assets/index-abc.js"), "text/javascript; charset=utf-8");
        assert_eq!(content_type("index.html"), "text/html; charset=utf-8");
        assert_eq!(content_type("unknown.bin"), "application/octet-stream");
    }
}
