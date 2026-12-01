//! Project policy checks.
//!
//! The compiler enforces the no-`unsafe` rule through the `[lints.rust]`
//! table in Cargo.toml and `#![forbid(unsafe_code)]` in src/lib.rs. These
//! tests make sure those guards are not removed or weakened by accident.
//! Lifting the policy is an explicit maintainer decision: update this file
//! in the same change.

use std::path::Path;

fn read(relative: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(relative);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// Lines that are not comments, with whitespace removed (so formatting
/// changes do not matter).
fn code_lines(text: &str) -> Vec<String> {
    text.lines()
        .map(|l| l.split('#').next().unwrap_or("").split("//").next().unwrap_or(""))
        .map(|l| l.chars().filter(|c| !c.is_whitespace()).collect::<String>())
        .filter(|l| !l.is_empty())
        .collect()
}

#[test]
fn cargo_toml_forbids_unsafe_code_for_all_targets() {
    let manifest = read("Cargo.toml");
    let lines = code_lines(&manifest);
    let section = lines
        .iter()
        .position(|l| l == "[lints.rust]")
        .expect("Cargo.toml must contain a [lints.rust] section");
    let in_section = lines[section + 1..].iter().take_while(|l| !l.starts_with('['));
    let setting: Vec<_> = in_section.filter(|l| l.starts_with("unsafe_code=")).collect();
    assert_eq!(
        setting,
        [&"unsafe_code=\"forbid\"".to_owned()],
        "Cargo.toml must set `unsafe_code = \"forbid\"` under [lints.rust]"
    );
}

#[test]
fn library_root_forbids_unsafe_code() {
    let lib = read("src/lib.rs");
    let has_forbid = lib
        .lines()
        .map(|l| l.chars().filter(|c| !c.is_whitespace()).collect::<String>())
        .any(|l| l == "#![forbid(unsafe_code)]");
    assert!(has_forbid, "src/lib.rs must keep `#![forbid(unsafe_code)]`");
}
