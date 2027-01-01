//! Which commit this program is made from, for `jssdb version`.

use std::process::Command;

fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok().filter(|o| o.status.success())?;
    Some(String::from_utf8(out.stdout).ok()?.trim().to_string())
}

fn main() {
    // The sources, because "changed" depends on them, and what moves with every commit.
    println!("cargo::rerun-if-changed=..");
    println!("cargo::rerun-if-changed=../../Cargo.lock");
    for name in ["HEAD", "logs/HEAD"] {
        if let Some(path) = git(&["rev-parse", "--git-path", name]).filter(|p| std::path::Path::new(p).exists()) {
            println!("cargo::rerun-if-changed={path}");
        }
    }
    // Only in a checkout of JSSDB itself, not if its sources lie in a repository of something else.
    let own = git(&["ls-files", "build.rs"]).is_some_and(|f| !f.is_empty());
    let commit = own.then(|| git(&["log", "-1", "--format=%h, %cd", "--date=short", "--abbrev=10"])).flatten();
    let changed = git(&["status", "--porcelain", "--untracked-files=no", "--", "..", "../../Cargo.toml", "../../Cargo.lock"]);
    let build = match commit {
        Some(c) if changed.is_none_or(|c| !c.is_empty()) => format!("{c}, changed"),
        Some(c) => c,
        None => "unknown commit".into(),
    };
    println!("cargo::rustc-env=JSSDB_COMMIT={build}");
    println!("cargo::rustc-env=JSSDB_TARGET={}", std::env::var("TARGET").unwrap_or_default());
}
