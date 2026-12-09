//! Embedded runtime assets produced by `build.rs` when the `bundle` feature is enabled.
//!
//! - `zellij-bridge-plugin.wasm` and `zelcage-sandbox-init` are extracted once per
//!   content hash (`ASSETS_HASH`) into `$XDG_RUNTIME_DIR/zellij-gw/assets/<hash>/`
//!   using atomic temp-file + rename so `bwrap` can `--ro-bind` real host files.
//! - Frontend static files (`web/dist`) are served directly from memory in O(1)
//!   with SPA fallback to `index.html`.

use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use anyhow::Context;
use axum::body::Body;
use axum::http::{HeaderValue, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};

mod generated {
    include!(concat!(env!("OUT_DIR"), "/embedded_assets.rs"));
}

/// Returns `true` when this binary was built with embedded runtime assets.
#[must_use]
pub const fn is_bundled() -> bool {
    generated::BUNDLED
}

/// Returns `true` when embedded frontend static assets are available.
#[must_use]
pub const fn has_embedded_web() -> bool {
    generated::BUNDLED && !generated::WEB_FILES.is_empty()
}

/// Extracts the embedded `zellij-bridge-plugin.wasm` into `state_root/assets/<hash>/`.
/// Returns `Ok(None)` when built without embedded assets.
pub fn extract_plugin_wasm(state_root: &Path) -> anyhow::Result<Option<PathBuf>> {
    if !generated::BUNDLED || generated::PLUGIN_WASM.is_empty() {
        return Ok(None);
    }
    let path = extract_asset(
        state_root,
        generated::ASSETS_HASH,
        "zellij-bridge-plugin.wasm",
        generated::PLUGIN_WASM,
        0o644,
    )?;
    Ok(Some(path))
}

/// Extracts the embedded `zelcage-sandbox-init` binary into `state_root/assets/<hash>/`
/// with executable permissions (`0o755`). Returns `Ok(None)` when built without embedded assets.
pub fn extract_sandbox_init(state_root: &Path) -> anyhow::Result<Option<PathBuf>> {
    if !generated::BUNDLED || generated::SANDBOX_INIT.is_empty() {
        return Ok(None);
    }
    let path = extract_asset(
        state_root,
        generated::ASSETS_HASH,
        "zelcage-sandbox-init",
        generated::SANDBOX_INIT,
        0o755,
    )?;
    Ok(Some(path))
}

fn extract_asset(
    state_root: &Path,
    hash: &str,
    filename: &str,
    bytes: &[u8],
    mode: u32,
) -> anyhow::Result<PathBuf> {
    let dir = state_root.join("assets").join(hash);
    fs::create_dir_all(&dir).with_context(|| format!("create asset dir {}", dir.display()))?;
    let dest = dir.join(filename);
    if let Ok(meta) = fs::metadata(&dest)
        && meta.is_file()
        && meta.len() == bytes.len() as u64
    {
        return dest
            .canonicalize()
            .with_context(|| format!("canonicalize cached asset {}", dest.display()));
    }

    let tmp = dir.join(format!(".{filename}.{}.tmp", std::process::id()));
    fs::write(&tmp, bytes).with_context(|| format!("write temp asset {}", tmp.display()))?;
    fs::set_permissions(&tmp, fs::Permissions::from_mode(mode))
        .with_context(|| format!("chmod temp asset {}", tmp.display()))?;
    fs::rename(&tmp, &dest)
        .with_context(|| format!("rename {} -> {}", tmp.display(), dest.display()))?;
    dest.canonicalize()
        .with_context(|| format!("canonicalize extracted asset {}", dest.display()))
}

fn web_index() -> &'static HashMap<&'static str, (&'static str, &'static [u8])> {
    static INDEX: OnceLock<HashMap<&'static str, (&'static str, &'static [u8])>> = OnceLock::new();
    INDEX.get_or_init(|| {
        generated::WEB_FILES
            .iter()
            .map(|&(path, mime, bytes)| (path, (mime, bytes)))
            .collect()
    })
}

/// Axum fallback handler serving embedded SPA static assets directly from memory.
pub async fn serve_embedded_web(uri: Uri) -> Response {
    serve_from_map(web_index(), uri.path())
}

fn serve_from_map(
    files: &HashMap<&'static str, (&'static str, &'static [u8])>,
    raw_path: &str,
) -> Response {
    let trimmed = raw_path.trim_start_matches('/');
    if trimmed.contains("..") || trimmed.contains('\0') {
        return StatusCode::BAD_REQUEST.into_response();
    }

    let key = if trimmed.is_empty() {
        "index.html"
    } else {
        trimmed
    };

    if let Some(&(mime, bytes)) = files.get(key) {
        let cache = if key.starts_with("assets/") {
            "public, max-age=31536000, immutable"
        } else {
            "no-cache"
        };
        return build_static_response(mime, cache, bytes);
    }

    // Do not mask missing API/WS endpoints or missing versioned static files as index.html.
    let is_reserved = key.starts_with("api/") || key.starts_with("ws/");
    let looks_like_file = key.rsplit('/').next().is_some_and(|seg| seg.contains('.'));
    if !is_reserved
        && !looks_like_file
        && let Some(&(mime, bytes)) = files.get("index.html")
    {
        return build_static_response(mime, "no-cache", bytes);
    }

    StatusCode::NOT_FOUND.into_response()
}

fn build_static_response(
    mime: &'static str,
    cache_control: &'static str,
    bytes: &'static [u8],
) -> Response {
    let mut resp = Response::new(Body::from(bytes));
    *resp.status_mut() = StatusCode::OK;
    let headers = resp.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(mime));
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(cache_control),
    );
    resp
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_asset_is_idempotent_and_sets_mode() {
        let tmp_root = std::env::temp_dir().join(format!(
            "zelcage-embedded-test-{}-{}",
            std::process::id(),
            uuid::Uuid::now_v7()
        ));
        let payload = b"#!/bin/sh\necho ok\n";
        let first = extract_asset(
            &tmp_root,
            "deadbeef01234567",
            "zelcage-sandbox-init",
            payload,
            0o755,
        )
        .expect("first extract");
        assert!(first.is_file());
        let mode = fs::metadata(&first).expect("meta").permissions().mode() & 0o777;
        assert_eq!(mode, 0o755);

        let second = extract_asset(
            &tmp_root,
            "deadbeef01234567",
            "zelcage-sandbox-init",
            payload,
            0o755,
        )
        .expect("second extract");
        assert_eq!(first, second);
        let _ = fs::remove_dir_all(&tmp_root);
    }

    #[test]
    fn serve_from_map_handles_assets_spa_and_404() {
        let mut map = HashMap::new();
        map.insert(
            "index.html",
            ("text/html; charset=utf-8", b"<html>ok</html>".as_slice()),
        );
        map.insert(
            "assets/app.js",
            (
                "text/javascript; charset=utf-8",
                b"console.log(1)".as_slice(),
            ),
        );

        let root = serve_from_map(&map, "/");
        assert_eq!(root.status(), StatusCode::OK);
        assert_eq!(root.headers()[header::CACHE_CONTROL], "no-cache");

        let asset = serve_from_map(&map, "/assets/app.js");
        assert_eq!(asset.status(), StatusCode::OK);
        assert_eq!(
            asset.headers()[header::CACHE_CONTROL],
            "public, max-age=31536000, immutable"
        );

        let spa = serve_from_map(&map, "/session/abc-123");
        assert_eq!(spa.status(), StatusCode::OK);
        assert_eq!(
            spa.headers()[header::CONTENT_TYPE],
            "text/html; charset=utf-8"
        );

        let missing_api = serve_from_map(&map, "/api/unknown");
        assert_eq!(missing_api.status(), StatusCode::NOT_FOUND);

        let missing_file = serve_from_map(&map, "/assets/missing.js");
        assert_eq!(missing_file.status(), StatusCode::NOT_FOUND);

        let traversal = serve_from_map(&map, "/../etc/passwd");
        assert_eq!(traversal.status(), StatusCode::BAD_REQUEST);
    }
}
