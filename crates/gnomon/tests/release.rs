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

// Apache-2.0 asks that every copy carry the licence text, and the licences of
// the crates compiled in ask for their notices, so each artifact ships the
// root LICENSE and THIRD-PARTY-NOTICES (docs/releasing.md). The wheel takes
// them from copies beside pyproject.toml, since maturin includes only licence
// files in the project's directory. scripts/notices/generate.sh --check, in
// the lint job, keeps THIRD-PARTY-NOTICES in step with Cargo.lock.
// scripts/pack-npm.sh, scripts/smoke/image.sh and scripts/smoke/run.sh check
// the built npm tarballs, image and wheel.

/// The files every artifact ships beside the code.
const SHIPPED: [&str; 2] = ["LICENSE", "THIRD-PARTY-NOTICES"];

#[test]
fn the_root_licence_names_its_holder_and_is_the_apache_2_text() {
    let licence = read("LICENSE");
    for line in [
        "Copyright 2026 Matt Gordon",
        "Apache License",
        "Version 2.0, January 2004",
        "END OF TERMS AND CONDITIONS",
    ] {
        assert!(licence.contains(line), "LICENSE lacks {line:?}");
    }
}

#[test]
fn the_wheel_ships_the_root_licence_and_notices() {
    for file in SHIPPED {
        assert_eq!(
            read(&format!("crates/gnomon-python/{file}")),
            read(file),
            "crates/gnomon-python/{file} differs from the root {file}"
        );
    }
}

#[test]
fn every_image_build_context_holds_the_licence_and_notices() {
    for workflow in [
        ".github/workflows/packages.yml",
        ".github/workflows/release.yml",
    ] {
        let commands = commands(&read(workflow));
        let contexts = commands.iter().filter(|c| *c == "mkdir context").count();
        assert!(contexts > 0, "{workflow} lays out no build context");
        for file in SHIPPED {
            let copy = format!("cp {file} context/{file}");
            assert_eq!(
                commands.iter().filter(|c| **c == copy).count(),
                contexts,
                "{workflow} lays out a build context without {file}"
            );
        }
    }
}

#[test]
fn the_github_release_attaches_the_licence_and_notices_under_its_checksums() {
    let commands = commands(&read(".github/workflows/release.yml"));
    let sums = commands
        .iter()
        .find(|c| c.contains("sha256sum"))
        .expect("release.yml writes SHA256SUMS");
    let create = commands
        .iter()
        .find(|c| c.starts_with("gh release create"))
        .expect("release.yml creates the release");
    for file in SHIPPED {
        assert!(
            sums.split_whitespace().any(|w| w == file),
            "SHA256SUMS leaves out {file}: {sums}"
        );
        let asset = format!("server/{file}");
        assert!(
            create.split_whitespace().any(|w| w == asset),
            "the release leaves out {file}: {create}"
        );
    }
}

// A migration file that a v* tag released never changes (ADR-0006, #272).
// scripts/check-migration-freeze.sh enforces it from every v* tag the commit
// descends from, and passes when it finds none, so the lint job's
// checkout must fetch the tags and the history down to them: a shallow clone
// would pass by seeing no tag.

#[test]
fn the_lint_job_refuses_a_change_to_a_released_migration_file() {
    let lint = job(&read(".github/workflows/ci.yml"), "lint");
    let commands = commands(&lint);
    for command in [
        "run: python3 scripts/test_migration_freeze.py",
        "run: scripts/check-migration-freeze.sh",
    ] {
        assert!(
            commands.iter().any(|c| c == command),
            "the lint job does not {command}"
        );
    }
}

#[test]
fn the_lint_job_checks_out_the_tags_and_their_history() {
    let lint = job(&read(".github/workflows/ci.yml"), "lint");
    let lines: Vec<&str> = lint.lines().map(str::trim).collect();
    let step = lines
        .iter()
        .position(|l| l.starts_with("- uses: actions/checkout@"))
        .expect("the lint job checks nothing out");
    // The checkout step's lines, up to the next step.
    let checkout: Vec<&str> = lines[step + 1..]
        .iter()
        .copied()
        .take_while(|l| !l.starts_with("- "))
        .collect();
    for option in ["fetch-depth: 0", "fetch-tags: true"] {
        assert!(
            checkout.contains(&option),
            "the lint job's checkout lacks {option}: {checkout:?}"
        );
    }
}

// The lean job checks every proof of the Lean reference model and runs the
// Erasure property test against it (ADR-0031, #339). elan reaches CI only
// through scripts/install-elan.sh, which checks a pinned SHA-256 before it runs
// anything, as scripts/install-cargo-deny.sh does (ADR-0020). The toolchain and
// the Lake build come from a cache keyed on the toolchain pin and the Lake
// manifest. Every job that runs the Erasure property test builds the oracle the
// same way, the mutants job included.

/// The paths and key of the Lean cache, one line each as `ci.yml` writes them.
const LEAN_CACHE: [&str; 4] = [
    "~/.elan/toolchains",
    "lean/.lake",
    "key: lean-${{ runner.os }}-${{ hashFiles('lean/lean-toolchain', 'lean/lake-manifest.json') }}",
    "uses: actions/cache/restore@",
];

/// The commands that build the Lean oracle, in the order a job runs them.
const LEAN_BUILD: [&str; 2] = ["run: scripts/install-elan.sh", "run: lake build --wfail"];

#[test]
fn the_elan_install_script_checks_the_pinned_checksum_before_it_runs_anything() {
    let script = read("scripts/install-elan.sh");
    let lines: Vec<&str> = script.lines().map(str::trim).collect();
    let line = |needle: &str| {
        lines
            .iter()
            .position(|l| l.contains(needle))
            .unwrap_or_else(|| panic!("scripts/install-elan.sh has no line with {needle}"))
    };
    let check = line(r#"sha256sum --check --strict "$OLDPWD/.github/elan.sha256""#);
    for later in ["tar --extract", "elan-init\" -y", "toolchain install"] {
        assert!(
            check < line(later),
            "scripts/install-elan.sh runs {later} before it checks the checksum"
        );
    }
    assert!(
        script.starts_with("#!/usr/bin/env bash") && script.contains("set -euo pipefail"),
        "a failed checksum must stop scripts/install-elan.sh"
    );

    // The checksum file names the archive the script downloads.
    let sums = read(".github/elan.sha256");
    let archive = sums
        .split_whitespace()
        .nth(1)
        .expect(".github/elan.sha256 names an archive");
    let name = archive.strip_suffix(".tar.gz").expect("a .tar.gz archive");
    let target = name.strip_prefix("elan-").expect("an elan archive");
    assert!(
        lines.contains(&format!("TARGET={target}").as_str())
            && lines.contains(&r#"NAME="elan-$TARGET""#)
            && script.contains(r#"/$NAME.tar.gz""#),
        "scripts/install-elan.sh downloads another archive than {archive}"
    );
}

#[test]
fn the_lean_job_installs_elan_through_the_checksum_script_and_fails_on_a_sorry() {
    let lean = job(&read(".github/workflows/ci.yml"), "lean");
    let commands = commands(&lean);
    let position = |command: &str| {
        commands
            .iter()
            .position(|c| c == command)
            .unwrap_or_else(|| panic!("the lean job does not {command}"))
    };
    // lake build only warns on a `sorry`, so --wfail makes it fail. The axiom
    // check fails on one too, as sorryAx.
    let order = [
        LEAN_BUILD[0],
        LEAN_BUILD[1],
        "run: scripts/check-lean-axioms.sh",
        "run: cargo nextest run -p gnomon --test erase_oracle",
    ];
    for pair in order.windows(2) {
        assert!(
            position(pair[0]) < position(pair[1]),
            "the lean job does not {} before it does {}",
            pair[0],
            pair[1]
        );
    }
    assert!(
        !lean.contains("elan-init.sh") && !lean.contains("curl"),
        "the lean job installs elan around the checksum script"
    );
}

#[test]
fn the_lean_job_caches_the_toolchain_keyed_on_the_pin_and_the_manifest() {
    let lean = job(&read(".github/workflows/ci.yml"), "lean");
    let lines: Vec<&str> = lean.lines().map(str::trim).collect();
    let restore = step(&lines, LEAN_CACHE[3]);
    for line in &LEAN_CACHE[..3] {
        assert!(
            restore.contains(line),
            "the lean job's cache restore lacks {line}: {restore:?}"
        );
    }
    let save = step(&lines, "uses: actions/cache/save@");
    for line in &LEAN_CACHE[..3] {
        assert!(
            save.contains(line),
            "the lean job's cache save lacks {line}: {save:?}"
        );
    }
    let at = |needle: &str| lines.iter().position(|l| l.contains(needle)).unwrap();
    assert!(
        at(LEAN_CACHE[3]) < at(LEAN_BUILD[0]),
        "the lean job installs the toolchain before it restores the cache"
    );
    assert!(
        at(LEAN_BUILD[1]) < at("uses: actions/cache/save@"),
        "the lean job saves the cache before it has built the model"
    );
}

#[test]
fn every_job_that_runs_the_erasure_property_test_builds_the_lean_oracle() {
    let workflow = read(".github/workflows/ci.yml");
    let mut runners = Vec::new();
    for name in jobs(&workflow) {
        let body = steps_of(&workflow, &name);
        let commands = commands(&body);
        let runs_it = commands.iter().any(|c| {
            c.contains("cargo nextest run --workspace")
                || c.contains("--test erase_oracle")
                || c.contains("scripts/mutants.py --in-diff") && c.contains(" -- ")
        });
        if !runs_it {
            continue;
        }
        runners.push(name.clone());
        let lines: Vec<&str> = body.lines().map(str::trim).collect();
        let restore = step(&lines, LEAN_CACHE[3]);
        for line in &LEAN_CACHE[..3] {
            assert!(
                restore.contains(line),
                "the {name} job's Lean cache lacks {line}: {restore:?}"
            );
        }
        let test = commands
            .iter()
            .position(|c| {
                c.contains("cargo nextest run")
                    || c.contains("scripts/mutants.py --in-diff") && c.contains(" -- ")
            })
            .unwrap();
        let mut last = 0;
        for command in LEAN_BUILD {
            let at = commands
                .iter()
                .position(|c| c == command)
                .unwrap_or_else(|| panic!("the {name} job does not {command}"));
            assert!(
                last <= at && at < test,
                "the {name} job does not {command} in order before its tests"
            );
            last = at;
        }
    }
    for name in ["test-pg17", "test-supabase", "mutants", "lean"] {
        assert!(
            runners.contains(&name.to_string()),
            "the {name} job no longer runs the Erasure property test: {runners:?}"
        );
    }
}

/// The names of a workflow's jobs.
fn jobs(workflow: &str) -> Vec<String> {
    workflow
        .lines()
        .skip_while(|l| *l != "jobs:")
        .filter_map(|l| l.strip_prefix("  ")?.strip_suffix(':'))
        .filter(|n| !n.starts_with([' ', '#']))
        .map(str::to_string)
        .collect()
}

/// One job of a workflow, with steps that an alias names (`steps: *anchor`)
/// replaced by the job that holds the anchor.
fn steps_of(workflow: &str, name: &str) -> String {
    let body = job(workflow, name);
    let alias = body.lines().find_map(|l| l.trim().strip_prefix("steps: *"));
    match alias {
        Some(anchor) => {
            let holder = jobs(workflow)
                .into_iter()
                .find(|j| job(workflow, j).contains(&format!("steps: &{anchor}")))
                .unwrap_or_else(|| panic!("no job holds the steps {anchor}"));
            job(workflow, &holder)
        }
        None => body,
    }
}

/// The trimmed lines of the first step that has a line starting with `start`,
/// up to the next step.
fn step<'a>(lines: &[&'a str], start: &str) -> Vec<&'a str> {
    let at = lines
        .iter()
        .position(|l| l.trim_start_matches("- ").starts_with(start))
        .unwrap_or_else(|| panic!("no step has {start}"));
    let first = lines[..=at]
        .iter()
        .rposition(|l| l.starts_with("- "))
        .unwrap_or(at);
    let rest = lines[first + 1..]
        .iter()
        .copied()
        .take_while(|l| !l.starts_with("- "));
    std::iter::once(lines[first]).chain(rest).collect()
}

/// One job of a workflow: its key's line and every line indented under it.
fn job(workflow: &str, name: &str) -> String {
    let key = format!("  {name}:");
    let mut lines = workflow.lines().skip_while(|l| *l != key);
    let first = lines
        .next()
        .unwrap_or_else(|| panic!("the workflow has no job {name}"));
    let body = lines.take_while(|l| l.is_empty() || l.starts_with("   "));
    std::iter::once(first)
        .chain(body)
        .map(|l| format!("{l}\n"))
        .collect()
}

/// The shell commands of a workflow, one per entry: comment lines left out,
/// each line trimmed, and a line that ends in a backslash joined to the next.
fn commands(workflow: &str) -> Vec<String> {
    let mut commands = Vec::new();
    let mut pending = String::new();
    for line in workflow.lines().map(str::trim) {
        if line.starts_with('#') {
            continue;
        }
        match line.strip_suffix('\\') {
            Some(start) => pending.push_str(start),
            None => {
                pending.push_str(line);
                commands.push(std::mem::take(&mut pending));
            }
        }
    }
    commands
}
