//! Guards the documented install commands: every `.ps1` call inside a code block must bypass
//! the Windows default (Restricted) execution policy for that process, and every
//! `scripts\*.ps1` a document references must exist in the repository.

use std::path::{Path, PathBuf};

const DOCS: [&str; 3] = ["README.md", "README.ko.md", "AGENTS.md"];
const BYPASS: &str = "-ExecutionPolicy Bypass -File";

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("<repo>/crates/pb-proto sits two levels below the repo root")
        .to_path_buf()
}

/// Shell-ish token split, good enough for the command lines these docs contain.
fn tokens(line: &str) -> Vec<&str> {
    line.split_whitespace()
        .map(|t| t.trim_matches(|c| matches!(c, '`' | '(' | ')' | '"' | '\'' | ',')))
        .collect()
}

fn code_block_lines(markdown: &str) -> Vec<(usize, &str)> {
    let mut lines = Vec::new();
    let mut in_block = false;
    for (idx, line) in markdown.lines().enumerate() {
        if line.trim_start().starts_with("```") {
            in_block = !in_block;
            continue;
        }
        if in_block {
            lines.push((idx + 1, line));
        }
    }
    lines
}

/// True when the command line invokes a PowerShell script, e.g. `.\scripts\install.ps1`.
fn invokes_ps1(line: &str) -> bool {
    tokens(line)
        .into_iter()
        .any(|t| t.to_ascii_lowercase().ends_with(".ps1"))
}

/// Normalizes a repo-relative `scripts\...ps1` reference, e.g. `.\scripts\install.ps1`.
fn scripts_path(token: &str) -> Option<String> {
    if !token.to_ascii_lowercase().ends_with(".ps1") {
        return None;
    }
    let normalized = token.replace('\\', "/");
    let rest = normalized.strip_prefix("./").unwrap_or(&normalized);
    rest.strip_prefix("scripts/")
        .map(|name| format!("scripts/{name}"))
}

#[test]
fn documented_ps1_commands_bypass_execution_policy_and_scripts_exist() {
    let root = repo_root();
    let mut unrestricted = Vec::new();
    let mut missing = Vec::new();

    for doc in DOCS {
        let path = root.join(doc);
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|err| panic!("cannot read {}: {err}", path.display()));

        let mut commands = 0usize;
        for (lineno, line) in code_block_lines(&text) {
            if !invokes_ps1(line) {
                continue;
            }
            commands += 1;
            if !line.contains(BYPASS) {
                unrestricted.push(format!("{doc}:{lineno}: {}", line.trim()));
            }
        }
        assert!(commands > 0, "{doc} documents no .ps1 command at all");

        for (idx, line) in text.lines().enumerate() {
            for token in tokens(line) {
                let Some(reference) = scripts_path(token) else {
                    continue;
                };
                if !root.join(&reference).is_file() {
                    missing.push(format!("{doc}:{}: {reference}", idx + 1));
                }
            }
        }
    }

    assert!(
        unrestricted.is_empty(),
        "documented .ps1 commands must pass `{BYPASS}`:\n{}",
        unrestricted.join("\n")
    );
    assert!(
        missing.is_empty(),
        "documented scripts do not exist:\n{}",
        missing.join("\n")
    );
}
