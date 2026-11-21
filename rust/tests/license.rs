// SPDX-License-Identifier: Apache-2.0
// Copyright © 2026 NullSablex and the Hoxorion contributors

//! The package's licensing, held as a contract: the licence file is there, every manifest
//! names the licence and the holders, and every source file opens with its SPDX identifier
//! and holders. Nothing reaches a release without them.

use std::fs;
use std::path::{Path, PathBuf};

const LICENSE: &str = "Apache-2.0";
const HOLDERS: &str = "NullSablex and the Hoxorion contributors";
/// Files written by hand: Rust, C and C++, and Pawn scripts and includes.
const SOURCES: [&str; 7] = ["rs", "c", "h", "cpp", "hpp", "pwn", "inc"];

/// Every file under the package that `wanted` picks; build output
/// and hidden folders are not the package's sources.
fn files(folder: &Path, wanted: &dyn Fn(&Path) -> bool, found: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(folder).unwrap().flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if path.is_dir() {
            if name != "target" && !name.starts_with('.') {
                files(&path, wanted, found);
            }
        } else if wanted(&path) {
            found.push(path);
        }
    }
}

/// The repository: the crate lives in `rust/`, beside the C and C++ headers it is the same
/// contract as, and those are held to the same licensing.
fn root() -> &'static Path {
    Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/.."))
}

#[test]
fn the_licence_file_is_there() {
    let text = fs::read_to_string(root().join("LICENSE")).expect("a LICENSE file");
    let title = if LICENSE == "MPL-2.0" {
        "Mozilla Public License Version 2.0"
    } else {
        "Apache License"
    };
    assert!(text.contains(title), "LICENSE is not the {LICENSE} text");
}

#[test]
fn every_manifest_names_the_licence_and_the_holders() {
    let mut manifests = Vec::new();
    files(
        root(),
        &|path| path.file_name().is_some_and(|name| name == "Cargo.toml"),
        &mut manifests,
    );
    assert!(!manifests.is_empty(), "the scan found the manifests");
    for manifest in &manifests {
        let text = fs::read_to_string(manifest).unwrap();
        let has = |line: &str| text.lines().any(|l| l.trim() == line);
        assert!(
            has(&format!("license = \"{LICENSE}\"")),
            "{} does not say license = \"{LICENSE}\"",
            manifest.display()
        );
        assert!(
            has(&format!("authors = [\"{HOLDERS}\"]")),
            "{} does not say authors = [\"{HOLDERS}\"]",
            manifest.display()
        );
    }
}

#[test]
fn every_source_file_carries_the_license_header() {
    let mut sources = Vec::new();
    let wanted = |path: &Path| {
        path.extension()
            .is_some_and(|extension| SOURCES.iter().any(|s| extension == *s))
    };
    files(root(), &wanted, &mut sources);
    assert!(!sources.is_empty(), "the scan found the sources");
    let missing: Vec<_> = sources
        .iter()
        .filter(|file| {
            let text = fs::read_to_string(file).unwrap();
            let mut lines = text.lines();
            let spdx = lines.next() == Some(&format!("// SPDX-License-Identifier: {LICENSE}"));
            // The year is the one the file was written in, so any year is accepted.
            let holders = lines.next().is_some_and(|line| {
                line.strip_prefix("// Copyright © ")
                    .and_then(|rest| rest.split_once(' '))
                    .is_some_and(|(years, who)| {
                        years.chars().all(|c| c.is_ascii_digit() || c == '-') && who == HOLDERS
                    })
            });
            !(spdx && holders)
        })
        .collect();
    assert!(
        missing.is_empty(),
        "without the license header: {missing:?}"
    );
}
