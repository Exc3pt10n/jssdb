//! The handbook in docs/handbuch: its commands run, one after the other, on the example that the
//! installer brings along, its files are written into it, and the lines it shows must come out.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn copy(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for e in fs::read_dir(from).unwrap().map(Result::unwrap) {
        let to = to.join(e.file_name());
        if e.path().is_dir() { copy(&e.path(), &to) } else { let _ = fs::copy(e.path(), to).unwrap(); }
    }
}

struct Temp(PathBuf);

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Whether the parts of `line` around each `…` stand in `out` in this order.
fn shows(out: &str, line: &str) -> bool {
    let mut rest = out;
    line.split('…').all(|part| rest.find(part.trim_end()).map(|at| rest = &rest[at + part.trim_end().len()..]).is_some())
}

#[test]
fn commands_in_the_handbook_do_what_it_says() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    // Not below the build directory: as administrator the platform refuses folders in those of others.
    let dir = Temp(std::env::temp_dir().join(format!("jssdb-handbook-{}", std::process::id())));
    copy(&root.join("packaging/windows/beispiel"), &dir.0.join("JSSDB-Beispiel"));
    let mut ran = 0;
    // The third part begins where the second one ends.
    for (page, project) in [("berichte-und-planung.md", "JSSDB-Beispiel"), ("bauen-mit-aica.md", "JSSDB-Beispiel"), ("betreiben.md", "JSSDB-Beispiel"), ("versionen.md", "JSSDB-Beispiel"), ("eigenes-projekt.md", "wohnen")] {
        let project = dir.0.join(project);
        let text = fs::read_to_string(root.join("docs/handbuch").join(page)).unwrap().replace("\r\n", "\n");
        let mut lines = text.lines();
        let mut file = None;
        while let Some(line) = lines.next() {
            let note = |what: &str| line.strip_prefix(what).and_then(|l| l.strip_suffix(" -->"));
            if let Some(names) = note("<!-- löschen: ") {
                names.split(' ').for_each(|n| fs::remove_file(project.join(n)).unwrap());
            } else if let Some(name) = note("<!-- datei: ") {
                file = Some(dir.0.join(name));
            }
            let Some(kind) = line.strip_prefix("```").filter(|k| !k.is_empty()) else { continue };
            let block: Vec<&str> = lines.by_ref().take_while(|l| *l != "```").collect();
            match kind {
                "yaml" | "sql" => {
                    let name = block[0].trim_start_matches(['#', '-', ' ']);
                    let to = project.join(name);
                    fs::create_dir_all(to.parent().unwrap()).unwrap();
                    fs::write(to, block.join("\n") + "\n").unwrap();
                }
                "csv" => {
                    let to = file.take().unwrap();
                    fs::create_dir_all(to.parent().unwrap()).unwrap();
                    fs::write(to, block.join("\n") + "\n").unwrap();
                }
                "console" => {
                    for step in block.join("\n").split("$ ").skip(1) {
                        let (command, want) = step.split_once('\n').unwrap();
                        // Runs until somebody stops it.
                        if command.starts_with("jssdb app starten") {
                            continue;
                        }
                        let args = command.strip_prefix("jssdb ").unwrap().split(' ');
                        let out = Command::new(env!("CARGO_BIN_EXE_jssdb")).args(args).current_dir(&dir.0).output().unwrap();
                        let shown = String::from_utf8_lossy(&out.stdout).replace("\r\n", "\n").replace('\\', "/");
                        assert!(out.status.success(), "{page}: {command}\n{shown}{}", String::from_utf8_lossy(&out.stderr));
                        let mut rest = &shown[..];
                        for line in want.lines() {
                            let at = rest.lines().position(|l| shows(l, line)).unwrap_or_else(|| panic!("{page}: '{command}' does not show\n{line}\nbut\n{shown}"));
                            rest = rest.splitn(at + 2, '\n').last().unwrap_or("");
                        }
                        ran += 1;
                    }
                }
                _ => assert_eq!(kind, "sh", "{page}"),
            }
        }
    }
    assert!(ran > 15, "{ran}");
}

#[test]
fn links_in_the_handbook_lead_somewhere() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/handbuch");
    // As GitHub names them.
    let anchor = |heading: &str| heading.trim_start_matches('#').trim().to_lowercase().chars()
        .filter(|c| c.is_alphanumeric() || " -_".contains(*c)).map(|c| if c == ' ' { '-' } else { c }).collect::<String>();
    let pages = fs::read_dir(&dir).unwrap().map(|e| e.unwrap().path()).filter(|p| p.extension().is_some_and(|e| e == "md"));
    for page in pages {
        let text = fs::read_to_string(&page).unwrap();
        for link in text.split("](").skip(1).filter_map(|l| l.split(')').next()).filter(|l| !l.starts_with("http")) {
            let (file, at) = link.split_once('#').map_or((link, None), |(f, a)| (f, Some(a)));
            let to = if file.is_empty() { page.clone() } else { dir.join(file) };
            assert!(to.exists(), "{}: {link}", page.display());
            if let Some(at) = at {
                let there = fs::read_to_string(&to).unwrap();
                assert!(there.lines().any(|l| l.starts_with('#') && anchor(l) == at), "{}: {link}", page.display());
            }
        }
    }
}
