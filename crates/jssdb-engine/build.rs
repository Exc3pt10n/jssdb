//! Gives every build of the query engine an identity, so that measured times are not
//! used for other code. The version number would not do: it rarely changes, and a debug
//! build has the same one.

use std::path::Path;
use std::process::Command;

/// The crates that decide how long a query takes, or what a fingerprint means.
const CRATES: [&str; 8] = ["types", "jqir", "storage", "execution", "optimizer", "jit", "gpu", "engine"];
/// Build settings that change the machine code.
const SETTINGS: [&str; 6] =
    ["PROFILE", "OPT_LEVEL", "TARGET", "CARGO_ENCODED_RUSTFLAGS", "CARGO_CFG_TARGET_FEATURE", "CARGO_CFG_DEBUG_ASSERTIONS"];

/// FNV-1a, with a separator so that moving a byte to the next part changes the hash.
fn add(hash: &mut u64, part: &[u8]) {
    for b in part.iter().chain(&[0xff]) {
        *hash = (*hash ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3);
    }
}

/// A file, or all files below a directory. One that is missing counts as empty.
fn add_path(hash: &mut u64, path: &Path) {
    if let Ok(entries) = std::fs::read_dir(path) {
        let mut paths: Vec<_> = entries.flatten().map(|e| e.path()).collect();
        paths.sort();
        paths.iter().for_each(|p| add_path(hash, p));
    } else {
        add(hash, path.file_name().unwrap_or_default().as_encoded_bytes());
        add(hash, &std::fs::read(path).unwrap_or_default());
    }
}

fn main() {
    let manifest = std::env::var("CARGO_MANIFEST_DIR").expect("set by cargo");
    let crates = Path::new(&manifest).parent().expect("the engine is one of several crates");
    let mut inputs = vec![crates.join("../Cargo.toml"), crates.join("../Cargo.lock")];
    for c in CRATES {
        let dir = crates.join(format!("jssdb-{c}"));
        inputs.extend([dir.join("Cargo.toml"), dir.join("src")]);
    }
    let mut hash = 0xcbf2_9ce4_8422_2325;
    for path in inputs.iter().filter(|p| p.exists()) {
        println!("cargo::rerun-if-changed={}", path.display());
        add_path(&mut hash, path);
    }
    for name in SETTINGS {
        add(&mut hash, std::env::var(name).unwrap_or_default().as_bytes());
    }
    let rustc = std::env::var_os("RUSTC").and_then(|r| Command::new(r).arg("-vV").output().ok());
    add(&mut hash, &rustc.map(|o| o.stdout).unwrap_or_default());
    println!("cargo::rustc-env=JSSDB_BUILD_ID={hash:016x}");
}
