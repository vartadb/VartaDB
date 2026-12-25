use std::process::Command;

fn is_full_hex_sha(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn detect_git_commit() -> String {
    let out = Command::new("git").args(["rev-parse", "HEAD"]).output();
    match out {
        Ok(o) if o.status.success() => {
            let trimmed = String::from_utf8_lossy(&o.stdout)
                .trim()
                .to_ascii_lowercase();
            if is_full_hex_sha(&trimmed) {
                trimmed
            } else {
                "unknown".to_string()
            }
        }
        _ => "unknown".to_string(),
    }
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if let Ok(head_out) = Command::new("git")
        .args(["rev-parse", "--git-path", "HEAD"])
        .output()
    {
        if head_out.status.success() {
            let head_path = String::from_utf8_lossy(&head_out.stdout).trim().to_string();
            if !head_path.is_empty() {
                println!("cargo:rerun-if-changed={head_path}");
            }
        }
    }
    let commit = detect_git_commit();
    println!("cargo:rustc-env=VARTA_ENGINE_COMMIT={commit}");
}
