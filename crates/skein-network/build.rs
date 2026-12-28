//! Embed the verified Wintun runtime into Windows binaries so a single
//! `skein-agent.exe` can enable the virtual LAN without shipping a sidecar DLL.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

const WINTUN_MARKER: &[u8] = b"SKEIN-WINTUN-EMBEDDED-V1\n";

fn is_pe_dll(bytes: &[u8]) -> bool {
    if bytes.len() < 64 || &bytes[..2] != b"MZ" {
        return false;
    }
    let offset = u32::from_le_bytes([bytes[0x3c], bytes[0x3d], bytes[0x3e], bytes[0x3f]]) as usize;
    offset
        .checked_add(6)
        .is_some_and(|end| end <= bytes.len() && &bytes[offset..offset + 4] == b"PE\0\0")
}

fn candidate_paths(manifest_dir: &Path) -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(explicit) = env::var_os("SKEIN_WINTUN_DLL").filter(|value| !value.is_empty()) {
        candidates.push(PathBuf::from(explicit));
    }
    if let Some(workspace_root) = manifest_dir.parent().and_then(Path::parent) {
        candidates.push(
            workspace_root
                .join("crates")
                .join("skein-gui")
                .join("tauri-resources")
                .join("wintun.dll"),
        );
        candidates.push(
            workspace_root
                .join("crates")
                .join("skein-network")
                .join("assets")
                .join("wintun.dll"),
        );
        candidates.push(
            workspace_root
                .join("deploy")
                .join("windows")
                .join("wintun.dll"),
        );
    }
    candidates
}

fn locate_wintun(manifest_dir: &Path) -> Option<PathBuf> {
    let candidates = candidate_paths(manifest_dir);
    for candidate in &candidates {
        println!("cargo:rerun-if-changed={}", candidate.display());
    }
    if let Some(explicit) = env::var_os("SKEIN_WINTUN_DLL").filter(|value| !value.is_empty()) {
        let path = PathBuf::from(explicit);
        if !path.is_file() {
            panic!(
                "SKEIN_WINTUN_DLL points to a missing file: {}",
                path.display()
            );
        }
        return Some(path);
    }
    candidates.into_iter().find(|path| path.is_file())
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=SKEIN_WINTUN_DLL");

    let manifest_dir = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("manifest dir"));
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR"));
    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let profile = env::var("PROFILE").unwrap_or_default();
    let generated = out_dir.join("wintun_embedded.rs");

    if target_os != "windows" {
        fs::write(
            &generated,
            "pub const WINTUN_EMBEDDED: bool = false;\npub const WINTUN_BLOB: &[u8] = &[];\n",
        )
        .expect("write non-Windows Wintun stub");
        return;
    }

    match locate_wintun(&manifest_dir) {
        Some(path) => {
            let bytes = fs::read(&path).unwrap_or_else(|error| {
                panic!("cannot read wintun.dll {}: {error}", path.display())
            });
            if !is_pe_dll(&bytes) {
                panic!(
                    "wintun.dll {} is not a valid Windows PE DLL",
                    path.display()
                );
            }
            let mut blob = Vec::with_capacity(WINTUN_MARKER.len() + bytes.len());
            blob.extend_from_slice(WINTUN_MARKER);
            blob.extend_from_slice(&bytes);
            fs::write(out_dir.join("wintun_blob.bin"), blob).expect("write embedded Wintun blob");
            fs::write(
                &generated,
                "pub const WINTUN_EMBEDDED: bool = true;\npub const WINTUN_BLOB: &[u8] = include_bytes!(\"wintun_blob.bin\");\n",
            )
            .expect("write embedded Wintun source");
        }
        None if profile == "release" => {
            panic!(
                "wintun.dll is required for Windows release builds so skein-agent.exe is self-contained; run scripts/fetch-wintun.ps1 or set SKEIN_WINTUN_DLL"
            );
        }
        None => {
            println!(
                "cargo:warning=wintun.dll was not staged; this debug build does not embed Wintun and Windows export/TUN will fail until scripts/fetch-wintun.ps1 is run"
            );
            fs::write(
                &generated,
                "pub const WINTUN_EMBEDDED: bool = false;\npub const WINTUN_BLOB: &[u8] = &[];\n",
            )
            .expect("write empty Wintun source");
        }
    }
}
