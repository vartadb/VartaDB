use std::path::{Path, PathBuf};
use std::process::Command;

fn is_full_hex_sha(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn git_cmd(manifest_dir: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .current_dir(manifest_dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .args(args)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let trimmed = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed)
    }
}

fn emit_git_rerun_hints(manifest_dir: &Path) {
    if let Some(head_path) = git_cmd(
        manifest_dir,
        &["rev-parse", "--path-format=absolute", "--git-path", "HEAD"],
    ) {
        println!("cargo:rerun-if-changed={head_path}");
    }
    // When HEAD is a symbolic ref (e.g. refs/heads/branch), committing advances the ref file
    // rather than HEAD itself; watch both the loose ref and packed-refs so Cargo cannot serve
    // a stale VARTA_ENGINE_COMMIT after a commit on the same branch.
    if let Some(sym_ref) = git_cmd(manifest_dir, &["rev-parse", "--symbolic-full-name", "HEAD"]) {
        if sym_ref.starts_with("refs/") {
            if let Some(ref_path) = git_cmd(
                manifest_dir,
                &[
                    "rev-parse",
                    "--path-format=absolute",
                    "--git-path",
                    &sym_ref,
                ],
            ) {
                if Path::new(&ref_path).exists() {
                    println!("cargo:rerun-if-changed={ref_path}");
                }
            }
        }
    }
    if let Some(packed_refs) = git_cmd(
        manifest_dir,
        &[
            "rev-parse",
            "--path-format=absolute",
            "--git-path",
            "packed-refs",
        ],
    ) {
        if Path::new(&packed_refs).exists() {
            println!("cargo:rerun-if-changed={packed_refs}");
        }
    }
}

fn detect_git_commit(manifest_dir: &Path) -> String {
    let Some(toplevel) = git_cmd(manifest_dir, &["rev-parse", "--show-toplevel"]) else {
        return "unknown".to_string();
    };
    let canon_manifest = manifest_dir
        .canonicalize()
        .unwrap_or_else(|_| manifest_dir.to_path_buf());
    let canon_top = Path::new(&toplevel)
        .canonicalize()
        .unwrap_or_else(|_| PathBuf::from(&toplevel));
    if !canon_manifest.starts_with(&canon_top) {
        return "unknown".to_string();
    }
    match git_cmd(manifest_dir, &["rev-parse", "HEAD"]) {
        Some(raw) => {
            let trimmed = raw.to_ascii_lowercase();
            if is_full_hex_sha(&trimmed) {
                trimmed
            } else {
                "unknown".to_string()
            }
        }
        None => "unknown".to_string(),
    }
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let manifest_dir = std::env::var_os("CARGO_MANIFEST_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    emit_git_rerun_hints(&manifest_dir);
    let commit = detect_git_commit(&manifest_dir);
    println!("cargo:rustc-env=VARTA_ENGINE_COMMIT={commit}");
}
