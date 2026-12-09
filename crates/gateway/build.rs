//! Unified Cargo build script for `zelcage-gateway`.
//!
//! Strictly adheres to Cargo packaging rules:
//! - Writes ONLY inside `OUT_DIR` (never mutates `web/dist/` or the outer `target/`).
//! - Uses isolated `--target-dir` directories under `OUT_DIR` for nested Cargo builds
//!   to avoid lockfile deadlocks with the outer Cargo invocation.
//! - Supports `ZELCAGE_SKIP_BUNDLE=1` (or `--no-default-features`) for fast Rust-only
//!   dev/test loops, and `ZELCAGE_PREBUILT_{WASM,INIT,WEB_DIR}` for offline/CI builds.

use std::collections::BTreeMap;
use std::env;
use std::error::Error;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() -> Result<(), Box<dyn Error>> {
    println!("cargo::rerun-if-env-changed=ZELCAGE_SKIP_BUNDLE");
    println!("cargo::rerun-if-env-changed=ZELCAGE_PREBUILT_WASM");
    println!("cargo::rerun-if-env-changed=ZELCAGE_PREBUILT_INIT");
    println!("cargo::rerun-if-env-changed=ZELCAGE_PREBUILT_WEB_DIR");

    let out_dir = PathBuf::from(env::var_os("OUT_DIR").ok_or("OUT_DIR is not set")?);
    let generated_rs = out_dir.join("embedded_assets.rs");

    let skip_bundle = env::var("ZELCAGE_SKIP_BUNDLE")
        .is_ok_and(|v| matches!(v.trim(), "1" | "true" | "TRUE" | "yes" | "YES"));

    if !cfg!(feature = "bundle") || skip_bundle {
        write_stub(&generated_rs)?;
        return Ok(());
    }

    let manifest_dir =
        PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").ok_or("CARGO_MANIFEST_DIR is not set")?);
    let workspace_root = find_workspace_root(&manifest_dir);

    let wasm_path = resolve_or_build_wasm(&out_dir, workspace_root.as_deref())?;
    let init_path = resolve_or_build_init(&out_dir, workspace_root.as_deref())?;
    let web_dir = resolve_or_build_web(&out_dir, workspace_root.as_deref())?;

    let wasm_bytes = fs::read(&wasm_path)
        .map_err(|e| format!("read bundled wasm {}: {e}", wasm_path.display()))?;
    let init_bytes = fs::read(&init_path)
        .map_err(|e| format!("read bundled init {}: {e}", init_path.display()))?;
    let assets_hash = sha256_hex_prefix_16(&[&wasm_bytes, &init_bytes]);

    let mut web_files = BTreeMap::new();
    collect_web_files(&web_dir, &web_dir, &mut web_files)?;
    if !web_files.contains_key("index.html") {
        return Err(format!(
            "bundled web directory {} does not contain index.html",
            web_dir.display()
        )
        .into());
    }

    write_bundle_module(
        &generated_rs,
        &wasm_path,
        &init_path,
        &assets_hash,
        &web_files,
    )?;
    Ok(())
}

fn find_workspace_root(manifest_dir: &Path) -> Option<PathBuf> {
    let candidate = manifest_dir.parent()?.parent()?;
    let cargo_toml = candidate.join("Cargo.toml");
    let content = fs::read_to_string(&cargo_toml).ok()?;
    content
        .contains("[workspace]")
        .then(|| candidate.to_path_buf())
}

fn resolve_or_build_wasm(
    out_dir: &Path,
    workspace_root: Option<&Path>,
) -> Result<PathBuf, Box<dyn Error>> {
    if let Some(prebuilt) = env::var_os("ZELCAGE_PREBUILT_WASM") {
        let p = PathBuf::from(prebuilt);
        let canon = fs::canonicalize(&p)
            .map_err(|e| format!("ZELCAGE_PREBUILT_WASM {}: {e}", p.display()))?;
        println!("cargo::rerun-if-changed={}", canon.display());
        return Ok(canon);
    }

    let ws = workspace_root.ok_or(
        "workspace root not found; set ZELCAGE_PREBUILT_WASM or disable the `bundle` feature",
    )?;
    emit_rerun_paths(
        ws,
        &[
            "crates/zellij-bridge-plugin/Cargo.toml",
            "crates/zellij-bridge-plugin/src",
            "crates/protocol/Cargo.toml",
            "crates/protocol/src",
        ],
    );

    let cargo_bin = env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let target_dir = out_dir.join("target-wasm");
    let status = Command::new(cargo_bin)
        .arg("build")
        .arg("--manifest-path")
        .arg(ws.join("Cargo.toml"))
        .args([
            "-p",
            "zelcage-zellij-bridge-plugin",
            "--target",
            "wasm32-wasip1",
            "--profile",
            "release-wasm",
        ])
        .arg("--target-dir")
        .arg(&target_dir)
        .env_remove("RUSTFLAGS")
        .env_remove("CARGO_ENCODED_RUSTFLAGS")
        .status()
        .map_err(|e| format!("failed to spawn cargo for zellij-bridge-plugin: {e}"))?;

    if !status.success() {
        return Err(
            "building zelcage-zellij-bridge-plugin (wasm32-wasip1) failed; ensure `rustup target add wasm32-wasip1` is installed or set ZELCAGE_SKIP_BUNDLE=1"
                .into(),
        );
    }

    let artifact = target_dir.join("wasm32-wasip1/release-wasm/zellij-bridge-plugin.wasm");
    if !artifact.is_file() {
        return Err(format!("expected wasm artifact missing at {}", artifact.display()).into());
    }
    Ok(artifact)
}

fn resolve_or_build_init(
    out_dir: &Path,
    workspace_root: Option<&Path>,
) -> Result<PathBuf, Box<dyn Error>> {
    if let Some(prebuilt) = env::var_os("ZELCAGE_PREBUILT_INIT") {
        let p = PathBuf::from(prebuilt);
        let canon = fs::canonicalize(&p)
            .map_err(|e| format!("ZELCAGE_PREBUILT_INIT {}: {e}", p.display()))?;
        println!("cargo::rerun-if-changed={}", canon.display());
        return Ok(canon);
    }

    let ws = workspace_root.ok_or(
        "workspace root not found; set ZELCAGE_PREBUILT_INIT or disable the `bundle` feature",
    )?;
    emit_rerun_paths(
        ws,
        &[
            "crates/sandbox-runner/Cargo.toml",
            "crates/sandbox-runner/src",
            "crates/protocol/Cargo.toml",
            "crates/protocol/src",
        ],
    );

    let cargo_bin = env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let target_dir = out_dir.join("target-init");
    let status = Command::new(cargo_bin)
        .arg("build")
        .arg("--manifest-path")
        .arg(ws.join("Cargo.toml"))
        .args([
            "-p",
            "zelcage-sandbox-runner",
            "--bin",
            "zelcage-sandbox-init",
            "--release",
        ])
        .arg("--target-dir")
        .arg(&target_dir)
        .status()
        .map_err(|e| format!("failed to spawn cargo for zelcage-sandbox-init: {e}"))?;

    if !status.success() {
        return Err("building zelcage-sandbox-init failed".into());
    }

    let artifact = target_dir.join("release/zelcage-sandbox-init");
    if !artifact.is_file() {
        return Err(format!("expected init binary missing at {}", artifact.display()).into());
    }
    Ok(artifact)
}

fn resolve_or_build_web(
    out_dir: &Path,
    workspace_root: Option<&Path>,
) -> Result<PathBuf, Box<dyn Error>> {
    if let Some(prebuilt) = env::var_os("ZELCAGE_PREBUILT_WEB_DIR") {
        let p = PathBuf::from(prebuilt);
        let canon = fs::canonicalize(&p)
            .map_err(|e| format!("ZELCAGE_PREBUILT_WEB_DIR {}: {e}", p.display()))?;
        println!("cargo::rerun-if-changed={}", canon.display());
        return Ok(canon);
    }

    let ws = workspace_root.ok_or(
        "workspace root not found; set ZELCAGE_PREBUILT_WEB_DIR or disable the `bundle` feature",
    )?;
    let web_src_root = ws.join("web");
    emit_rerun_paths(
        ws,
        &[
            "web/index.html",
            "web/package.json",
            "web/pnpm-lock.yaml",
            "web/vite.config.ts",
            "web/src",
            "web/public",
        ],
    );

    if !web_src_root.join("node_modules").is_dir() {
        let status = Command::new("pnpm")
            .arg("--dir")
            .arg(&web_src_root)
            .args(["install", "--frozen-lockfile"])
            .status()
            .map_err(|e| {
                format!(
                    "failed to spawn `pnpm install`: {e} (install pnpm or set ZELCAGE_PREBUILT_WEB_DIR / ZELCAGE_SKIP_BUNDLE=1)"
                )
            })?;
        if !status.success() {
            return Err("`pnpm install --frozen-lockfile` failed".into());
        }
    }

    let web_out = out_dir.join("web-dist");
    let status = Command::new("pnpm")
        .arg("--dir")
        .arg(&web_src_root)
        .args(["exec", "vite", "build", "--outDir"])
        .arg(&web_out)
        .arg("--emptyOutDir")
        .status()
        .map_err(|e| {
            format!(
                "failed to spawn `pnpm exec vite build`: {e} (install pnpm or set ZELCAGE_PREBUILT_WEB_DIR / ZELCAGE_SKIP_BUNDLE=1)"
            )
        })?;

    if !status.success() {
        return Err("building web frontend via `vite build` failed".into());
    }
    Ok(web_out)
}

fn emit_rerun_paths(ws: &Path, rel_paths: &[&str]) {
    for rel in rel_paths {
        let full = ws.join(rel);
        if full.exists() {
            println!("cargo::rerun-if-changed={}", full.display());
        }
    }
}

fn collect_web_files(
    root: &Path,
    dir: &Path,
    out: &mut BTreeMap<String, PathBuf>,
) -> Result<(), Box<dyn Error>> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.is_dir() {
            collect_web_files(root, &path, out)?;
        } else if path.is_file() {
            let rel = path
                .strip_prefix(root)?
                .to_string_lossy()
                .replace('\\', "/");
            out.insert(rel, path);
        }
    }
    Ok(())
}

fn write_stub(dest: &Path) -> Result<(), Box<dyn Error>> {
    let stub = r#"pub const BUNDLED: bool = false;
pub const ASSETS_HASH: &str = "";
pub const PLUGIN_WASM: &[u8] = &[];
pub const SANDBOX_INIT: &[u8] = &[];
pub const WEB_FILES: &[(&str, &str, &[u8])] = &[];
"#;
    fs::write(dest, stub)?;
    Ok(())
}

fn write_bundle_module(
    dest: &Path,
    wasm_path: &Path,
    init_path: &Path,
    assets_hash: &str,
    web_files: &BTreeMap<String, PathBuf>,
) -> Result<(), Box<dyn Error>> {
    let mut code = String::with_capacity(4096);
    writeln!(code, "pub const BUNDLED: bool = true;")?;
    writeln!(code, "pub const ASSETS_HASH: &str = {assets_hash:?};")?;
    writeln!(
        code,
        "pub const PLUGIN_WASM: &[u8] = include_bytes!({:?});",
        wasm_path.to_string_lossy()
    )?;
    writeln!(
        code,
        "pub const SANDBOX_INIT: &[u8] = include_bytes!({:?});",
        init_path.to_string_lossy()
    )?;
    writeln!(code, "pub const WEB_FILES: &[(&str, &str, &[u8])] = &[")?;
    for (rel, path) in web_files {
        let mime = mime_for_path(rel);
        writeln!(
            code,
            "    ({rel:?}, {mime:?}, include_bytes!({:?})),",
            path.to_string_lossy()
        )?;
    }
    writeln!(code, "];")?;
    fs::write(dest, code)?;
    Ok(())
}

fn mime_for_path(rel: &str) -> &'static str {
    let ext = Path::new(rel)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("");
    match ext.to_ascii_lowercase().as_str() {
        "html" | "htm" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "webp" => "image/webp",
        "ico" => "image/x-icon",
        "json" | "map" => "application/json; charset=utf-8",
        "wasm" => "application/wasm",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "txt" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

/// Minimal FIPS 180-4 SHA-256 returning the first 16 lowercase hex chars (64 bits)
/// for deterministic content-addressed extraction paths.
#[allow(clippy::many_single_char_names, clippy::too_many_lines)]
fn sha256_hex_prefix_16(chunks: &[&[u8]]) -> String {
    const K: [u32; 64] = [
        0x428a_2f98,
        0x7137_4491,
        0xb5c0_fbcf,
        0xe9b5_dba5,
        0x3956_c25b,
        0x59f1_11f1,
        0x923f_82a4,
        0xab1c_5ed5,
        0xd807_aa98,
        0x1283_5b01,
        0x2431_85be,
        0x550c_7dc3,
        0x72be_5d74,
        0x80de_b1fe,
        0x9bdc_06a7,
        0xc19b_f174,
        0xe49b_69c1,
        0xefbe_4786,
        0x0fc1_9dc6,
        0x240c_a1cc,
        0x2de9_2c6f,
        0x4a74_84aa,
        0x5cb0_a9dc,
        0x76f9_88da,
        0x983e_5152,
        0xa831_c66d,
        0xb003_27c8,
        0xbf59_7fc7,
        0xc6e0_0bf3,
        0xd5a7_9147,
        0x06ca_6351,
        0x1429_2967,
        0x27b7_0a85,
        0x2e1b_2138,
        0x4d2c_6dfc,
        0x5338_0d13,
        0x650a_7354,
        0x766a_0abb,
        0x81c2_c92e,
        0x9272_2c85,
        0xa2bf_e8a1,
        0xa81a_664b,
        0xc24b_8b70,
        0xc76c_51a3,
        0xd192_e819,
        0xd699_0624,
        0xf40e_3585,
        0x106a_a070,
        0x19a4_c116,
        0x1e37_6c08,
        0x2748_774c,
        0x34b0_bcb5,
        0x391c_0cb3,
        0x4ed8_aa4a,
        0x5b9c_ca4f,
        0x682e_6ff3,
        0x748f_82ee,
        0x78a5_636f,
        0x84c8_7814,
        0x8cc7_0208,
        0x90be_fffa,
        0xa450_6ceb,
        0xbef9_a3f7,
        0xc671_78f2,
    ];

    let mut h: [u32; 8] = [
        0x6a09_e667,
        0xbb67_ae85,
        0x3c6e_f372,
        0xa54f_f53a,
        0x510e_527f,
        0x9b05_688c,
        0x1f83_d9ab,
        0x5be0_cd19,
    ];

    let mut total_len: u64 = 0;
    let mut buf = [0u8; 64];
    let mut buf_len = 0usize;

    let compress = |state: &mut [u32; 8], block: &[u8; 64]| {
        let mut w = [0u32; 64];
        for (i, chunk) in block.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes(*chunk);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = *state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        state[0] = state[0].wrapping_add(a);
        state[1] = state[1].wrapping_add(b);
        state[2] = state[2].wrapping_add(c);
        state[3] = state[3].wrapping_add(d);
        state[4] = state[4].wrapping_add(e);
        state[5] = state[5].wrapping_add(f);
        state[6] = state[6].wrapping_add(g);
        state[7] = state[7].wrapping_add(hh);
    };

    for chunk in chunks {
        total_len = total_len.saturating_add(chunk.len() as u64);
        let mut idx = 0;
        while idx < chunk.len() {
            let take = (64 - buf_len).min(chunk.len() - idx);
            buf[buf_len..buf_len + take].copy_from_slice(&chunk[idx..idx + take]);
            buf_len += take;
            idx += take;
            if buf_len == 64 {
                compress(&mut h, &buf);
                buf_len = 0;
            }
        }
    }

    buf[buf_len] = 0x80;
    buf_len += 1;
    if buf_len > 56 {
        buf[buf_len..64].fill(0);
        compress(&mut h, &buf);
        buf_len = 0;
    }
    buf[buf_len..56].fill(0);
    let bit_len = total_len.wrapping_mul(8);
    buf[56..64].copy_from_slice(&bit_len.to_be_bytes());
    compress(&mut h, &buf);

    format!("{:08x}{:08x}", h[0], h[1])
}
