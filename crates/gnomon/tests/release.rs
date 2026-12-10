//! What every release artifact shares (#69): one version number across the
//! crates, the wheel, the npm packages and the server binary, and the range of
//! `gnomon.schema_version` the release accepts. No database is needed.

use std::path::{Path, PathBuf};

use gnomon::migrations::{ACCEPTED_SCHEMA_VERSIONS, MIGRATIONS, SCHEMA_VERSION};

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn read(path: &str) -> String {
    std::fs::read_to_string(repo().join(path)).unwrap_or_else(|e| panic!("read {path}: {e}"))
}

#[test]
fn every_crate_takes_the_workspace_version() {
    let workspace = read("Cargo.toml");
    assert!(
        workspace.contains(&format!("version = \"{}\"", gnomon::VERSION)),
        "the workspace sets the version"
    );
    for dir in std::fs::read_dir(repo().join("crates")).unwrap() {
        let manifest = dir.unwrap().path().join("Cargo.toml");
        let text = std::fs::read_to_string(&manifest).unwrap();
        assert!(
            text.contains("\nversion.workspace = true\n"),
            "{} sets its own version",
            manifest.display()
        );
    }
}

#[test]
fn the_wheel_takes_the_crate_version() {
    // maturin reads the version from Cargo.toml when pyproject.toml lists it
    // as dynamic.
    let pyproject = read("crates/gnomon-python/pyproject.toml");
    assert!(pyproject.contains("dynamic = [\"version\"]"), "{pyproject}");
    assert!(
        !pyproject.lines().any(|l| l.starts_with("version")),
        "pyproject.toml sets its own version"
    );
}

#[test]
fn the_npm_package_has_the_crate_version() {
    // `napi create-npm-dirs` copies it into each platform package.
    let package: serde_json::Value =
        serde_json::from_str(&read("crates/gnomon-node/package.json")).unwrap();
    assert_eq!(package["version"], gnomon::VERSION);
}

#[test]
fn the_accepted_schema_versions_end_at_the_last_migration_file() {
    assert_eq!(*ACCEPTED_SCHEMA_VERSIONS.end(), SCHEMA_VERSION);
    assert!(ACCEPTED_SCHEMA_VERSIONS.start() <= ACCEPTED_SCHEMA_VERSIONS.end());
    assert!(
        MIGRATIONS
            .iter()
            .any(|m| m.version == *ACCEPTED_SCHEMA_VERSIONS.start())
    );
}

// Apache-2.0 asks that every copy carry the licence text, so each artifact
// ships the root LICENSE (docs/releasing.md). The wheel takes it from a copy
// beside pyproject.toml, since maturin includes only licence files in the
// project's directory. scripts/pack-npm.sh, scripts/smoke/image.sh and
// scripts/smoke/run.sh check the built npm tarballs, image and wheel.

#[test]
fn the_root_licence_is_the_apache_2_text() {
    let licence = read("LICENSE");
    for line in [
        "Apache License",
        "Version 2.0, January 2004",
        "END OF TERMS AND CONDITIONS",
    ] {
        assert!(licence.contains(line), "LICENSE lacks {line:?}");
    }
}

#[test]
fn the_wheel_ships_the_root_licence() {
    assert_eq!(
        read("crates/gnomon-python/LICENSE"),
        read("LICENSE"),
        "crates/gnomon-python/LICENSE differs from the root LICENSE"
    );
}

#[test]
fn every_image_build_context_holds_the_licence() {
    for workflow in [
        ".github/workflows/packages.yml",
        ".github/workflows/release.yml",
    ] {
        let text = read(workflow);
        let contexts = text.matches("mkdir context").count();
        assert!(contexts > 0, "{workflow} lays out no build context");
        assert_eq!(
            text.matches("LICENSE context/").count(),
            contexts,
            "{workflow} lays out a build context without LICENSE"
        );
    }
}

#[test]
fn the_github_release_attaches_the_licence_under_its_checksums() {
    let release = read(".github/workflows/release.yml");
    let sums = release
        .lines()
        .find(|l| l.contains("sha256sum"))
        .expect("release.yml writes SHA256SUMS");
    assert!(
        sums.contains("LICENSE"),
        "SHA256SUMS leaves out LICENSE: {sums}"
    );
    // The command runs on to the first line that does not end in a backslash.
    let start = release
        .find("gh release create")
        .expect("release.yml creates the release");
    let command: String = release[start..]
        .lines()
        .scan(true, |more, line| {
            let this = more.then_some(line);
            *more = line.trim_end().ends_with('\\');
            this
        })
        .collect();
    assert!(
        command.contains("LICENSE"),
        "the release leaves out LICENSE: {command}"
    );
}
