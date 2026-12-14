//! Every j8 crate ships at one version, and they require each other at exactly that version, so a fresh resolve
//! of any j8 release cannot mix in sub-crates of another (as a partly published release once allowed).

use std::fs;
use std::path::Path;

fn manifest(path: &Path) -> String {
    fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// The lines of a `[section]` of a manifest.
fn section<'a>(text: &'a str, name: &str) -> impl Iterator<Item = &'a str> {
    let header = format!("[{name}]");
    text.lines().skip_while(move |l| l.trim() != header).skip(1).take_while(|l| !l.trim_start().starts_with('['))
}

fn quoted_after<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let rest = &line[line.find(key)? + key.len()..];
    let rest = rest.trim_start().strip_prefix('=')?.trim_start().strip_prefix('"')?;
    Some(&rest[..rest.find('"')?])
}

fn is_j8_dep(line: &str) -> bool {
    let name = line.split(['=', '.', ' ']).next().unwrap_or_default();
    name.starts_with("j8") && name.chars().all(|c| c.is_ascii_alphanumeric())
}

#[test]
fn j8_crates_share_one_exactly_pinned_version() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let workspace = manifest(&root.join("Cargo.toml"));
    let version = section(&workspace, "workspace.package").find_map(|l| l.trim().starts_with("version").then(|| quoted_after(l, "version")).flatten()).expect("[workspace.package] version");

    let mut problems = Vec::new();
    let mut pinned = 0;
    for line in section(&workspace, "workspace.dependencies").filter(|l| is_j8_dep(l)) {
        pinned += 1;
        let exact = format!("={version}");
        if quoted_after(line, "version") != Some(exact.as_str()) || !line.contains("path") {
            problems.push(format!("Cargo.toml [workspace.dependencies]: `{line}` should be {{ version = \"{exact}\", path = ... }}"));
        }
    }
    assert!(pinned > 0, "no j8 crates in [workspace.dependencies]");

    let mut manifests = vec![root.join("Cargo.toml")];
    let mut crates: Vec<_> = fs::read_dir(root.join("crates")).expect("crates/").map(|e| e.expect("crates/ entry").path().join("Cargo.toml")).filter(|p| p.exists()).collect();
    crates.sort();
    manifests.extend(crates);
    for path in &manifests {
        let text = manifest(path);
        let shown = path.strip_prefix(root).unwrap_or(path).display().to_string();
        if !section(&text, "package").any(|l| l.trim().replace(' ', "") == "version.workspace=true") {
            problems.push(format!("{shown}: [package] should have version.workspace = true"));
        }
        for table in ["dependencies", "dev-dependencies", "build-dependencies"] {
            for line in section(&text, table).filter(|l| is_j8_dep(l)) {
                if !line.replace(' ', "").contains("workspace=true") && !line.contains(".workspace") {
                    problems.push(format!("{shown} [{table}]: `{line}` should inherit the workspace pin"));
                }
            }
        }
    }
    assert!(problems.is_empty(), "j8 versions disagree:\n{}", problems.join("\n"));
}
