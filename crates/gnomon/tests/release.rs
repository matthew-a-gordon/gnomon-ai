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
    let checkout = step(&lines, "uses: actions/checkout@");
    for option in ["fetch-depth: 0", "fetch-tags: true"] {
        assert!(
            checkout.contains(&option),
            "the lint job's checkout lacks {option}: {checkout:?}"
        );
    }
}

// The lean job checks every proof of the Lean reference model and runs the
// Erasure property test against it (ADR-0031, #339). elan and the Lean
// toolchain reach CI only through scripts/install-elan.sh, which checks each
// archive against a pinned SHA-256 before it extracts or runs anything, which
// mise cannot do for the toolchain (ADR-0031). The toolchain archive and the
// Lake build come from a cache keyed on the toolchain pin and the Lake
// manifest, which lean-cache.yml seeds on main. Every job that runs the Erasure
// property test builds the oracle the same way, the mutants job included.

/// The paths and key of the Lean cache, one line each as the workflows write
/// them. A restore finds only what a save with the same paths and key stored.
const LEAN_CACHE: [&str; 3] = [
    "~/.cache/gnomon-lean",
    "lean/.lake",
    "key: lean-${{ runner.os }}-${{ hashFiles('lean/lean-toolchain', 'lean/lake-manifest.json') }}",
];
const LEAN_RESTORE: &str = "uses: actions/cache/restore@";
const LEAN_SAVE: &str = "uses: actions/cache/save@";
const INSTALL_ELAN: &str = "run: scripts/install-elan.sh";
const BUILD_LEAN: &str = "run: lake build --wfail";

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
    // Both archives are checked before anything in either is extracted or runs.
    let checks = [
        line(r#"sha256sum --check --strict "$OLDPWD/.github/elan.sha256""#),
        line(r#"sha256sum --check --strict "$OLDPWD/.github/lean-toolchain.sha256""#),
    ];
    for later in [
        "tar --extract --gzip",
        "elan-init\" -y",
        "tar --extract --zstd",
    ] {
        assert!(
            checks.iter().all(|&check| check < line(later)),
            "scripts/install-elan.sh runs {later} before it checks both checksums"
        );
    }
    assert!(
        script.starts_with("#!/usr/bin/env bash") && script.contains("set -euo pipefail"),
        "a failed checksum must stop scripts/install-elan.sh"
    );
    // elan would download the toolchain with no pinned checksum.
    assert!(
        !script.contains("toolchain install"),
        "scripts/install-elan.sh lets elan download the toolchain"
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

    // The toolchain's checksum file names the release archive of the version
    // lean/lean-toolchain pins, so a new pin changes the checksum with it.
    let pin = read("lean/lean-toolchain");
    let version = pin
        .trim()
        .strip_prefix("leanprover/lean4:v")
        .expect("lean/lean-toolchain pins a leanprover/lean4 release");
    let sums = read(".github/lean-toolchain.sha256");
    let [digest, archive] = sums.split_whitespace().collect::<Vec<_>>()[..] else {
        panic!(".github/lean-toolchain.sha256 is not one digest and one archive: {sums:?}");
    };
    assert_eq!(
        archive,
        format!("lean-{version}-linux.tar.zst"),
        ".github/lean-toolchain.sha256 names another archive than the pinned toolchain's"
    );
    assert!(
        digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit()),
        ".github/lean-toolchain.sha256 holds no SHA-256: {digest}"
    );
    assert!(
        script.contains(r#"LEAN="lean-${BASH_REMATCH[1]}-linux""#)
            && script.contains(
                "https://github.com/leanprover/lean4/releases/download/v${BASH_REMATCH[1]}/\
                 $LEAN.tar.zst"
            ),
        "scripts/install-elan.sh downloads another toolchain archive than {archive}"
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
        INSTALL_ELAN,
        BUILD_LEAN,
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
    assert_lean_cache(&lines, LEAN_RESTORE, "lean");
    assert_lean_cache(&lines, LEAN_SAVE, "lean");
    let at = |needle: &str| lines.iter().position(|l| l.contains(needle)).unwrap();
    assert!(
        at(BUILD_LEAN) < at(LEAN_SAVE),
        "the lean job saves the cache before it has built the model"
    );
}

#[test]
fn every_job_that_runs_the_erasure_property_test_builds_the_lean_oracle() {
    // The whole suite, the test binary alone, or cargo-mutants on any test file.
    let runs_the_test = |c: &String| {
        c.contains("cargo nextest run --workspace")
            || c.contains("cargo nextest run -p gnomon --test erase_oracle")
            || c.contains("scripts/mutants.py --in-diff") && c.contains(" -- ")
    };
    let workflow = read(".github/workflows/ci.yml");
    let mut runners = Vec::new();
    for name in jobs(&workflow) {
        let body = steps_of(&workflow, &name);
        let commands = commands(&body);
        let Some(test) = commands.iter().position(runs_the_test) else {
            continue;
        };
        let lines: Vec<&str> = body.lines().map(str::trim).collect();
        assert_lean_cache(&lines, LEAN_RESTORE, &name);
        let at = |needle: &str| {
            commands
                .iter()
                .position(|c| c.contains(needle))
                .unwrap_or_else(|| panic!("the {name} job does not {needle}"))
        };
        // Restored first, elan downloads no toolchain.
        let order = [at(LEAN_RESTORE), at(INSTALL_ELAN), at(BUILD_LEAN), test];
        assert!(
            order.is_sorted(),
            "the {name} job does not restore the Lean cache, {INSTALL_ELAN} and {BUILD_LEAN} \
             in that order before its tests: {order:?}"
        );
        runners.push(name);
    }
    for name in ["test-pg17", "test-supabase", "mutants", "lean"] {
        assert!(
            runners.iter().any(|r| r == name),
            "the {name} job no longer runs the Erasure property test: {runners:?}"
        );
    }
}

#[test]
fn the_lean_cache_workflow_seeds_the_lean_jobs_cache_on_main() {
    let ci = job(&read(".github/workflows/ci.yml"), "lean");
    let ci: Vec<&str> = ci.lines().map(str::trim).collect();
    let workflow = read(".github/workflows/lean-cache.yml");
    let seed = job(&workflow, "lean-cache");
    let lines: Vec<&str> = seed.lines().map(str::trim).collect();
    // The same restore and save steps, paths, key and condition included, so
    // a pull request restores what this saves. Comments may differ.
    let settings = |lines: &[&str], uses: &str| -> Vec<String> {
        step(lines, uses)
            .into_iter()
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .map(str::to_string)
            .collect()
    };
    for uses in [LEAN_RESTORE, LEAN_SAVE] {
        assert_lean_cache(&lines, uses, "lean-cache");
        assert_eq!(
            settings(&lines, uses),
            settings(&ci, uses),
            "lean-cache.yml's {uses} step differs from the lean job's"
        );
    }
    let commands = commands(&seed);
    let at = |needle: &str| {
        commands
            .iter()
            .position(|c| c.contains(needle))
            .unwrap_or_else(|| panic!("lean-cache.yml does not {needle}"))
    };
    let order = [
        at(LEAN_RESTORE),
        at(INSTALL_ELAN),
        at(BUILD_LEAN),
        at(LEAN_SAVE),
    ];
    assert!(
        order.is_sorted(),
        "lean-cache.yml does not restore, {INSTALL_ELAN}, {BUILD_LEAN} and save in that \
         order: {order:?}"
    );
    assert!(
        !seed.contains("elan-init.sh") && !seed.contains("curl"),
        "lean-cache.yml installs elan around the checksum script"
    );

    // Weekly, on a push to main that changes the key's files, and on demand,
    // with a token that only reads.
    let top: Vec<&str> = workflow
        .lines()
        .take_while(|l| *l != "jobs:")
        .map(str::trim)
        .collect();
    for line in [
        "schedule:",
        "push:",
        "branches: [main]",
        "- lean/lean-toolchain",
        "- lean/lake-manifest.json",
        "workflow_dispatch:",
        "contents: read",
    ] {
        assert!(
            top.contains(&line),
            "lean-cache.yml's triggers or permissions lack {line}: {top:?}"
        );
    }
    assert!(
        top.iter().any(|l| l.starts_with("- cron: ")),
        "lean-cache.yml has no schedule"
    );
    assert!(
        !workflow.contains(": write"),
        "lean-cache.yml's token can write"
    );
}

/// Asserts that the step of a job's `lines` that `uses` the cache action has
/// the Lean cache's paths and key.
fn assert_lean_cache(lines: &[&str], uses: &str, job: &str) {
    let step = step(lines, uses);
    for line in LEAN_CACHE {
        assert!(
            step.contains(&line),
            "the {job} job's {uses} step lacks {line}: {step:?}"
        );
    }
}

/// mise.toml is where a tool version is chosen (ADR-0020). These files cannot
/// read it and state a version again. Mutations: change the version in any one.
#[test]
fn every_copy_of_a_tool_version_matches_mise_toml() {
    let mise: toml::Table = read("mise.toml").parse().expect("mise.toml is TOML");
    let tool = |name: &str| &mise["tools"][name];
    let pin = |name: &str| tool(name).as_str().expect(name).to_string();
    let supabase = pin("supabase");
    let elan = pin("github:leanprover/elan");
    for (file, line) in [
        (
            "crates/gnomon/tests/support/mod.rs",
            format!("pub const SUPABASE_CLI: &str = \"supabase@{supabase}\";"),
        ),
        (
            "crates/gnomon/tests/support/supabase/run-lane-3.sh",
            format!("cli=(npx --yes supabase@{supabase})"),
        ),
        (
            "crates/gnomon/tests/support/pooler/run-lane-4.sh",
            format!("cli=(npx --yes supabase@{supabase})"),
        ),
        ("scripts/install-elan.sh", format!("VERSION={elan}")),
    ] {
        assert!(
            read(file).lines().any(|l| l.trim() == line),
            "{file} lacks `{line}`, the version mise.toml pins"
        );
    }

    // One tool through two backends, for the two architectures.
    assert_eq!(
        tool("github:sourcefrog/cargo-mutants")["version"],
        tool("cargo:cargo-mutants")["version"]
    );
}

/// Each workflow names the mise it installs with, which mise.toml cannot choose.
/// Mutations: change MISE_VERSION in one workflow.
#[test]
fn the_workflows_install_with_one_mise_version() {
    let version = |file: &str| {
        read(file)
            .lines()
            .find_map(|l| l.trim().strip_prefix("MISE_VERSION: "))
            .unwrap_or_else(|| panic!("{file} sets no MISE_VERSION"))
            .to_string()
    };
    let ci = version(".github/workflows/ci.yml");
    assert_eq!(version(".github/workflows/packages.yml"), ci);
    assert_eq!(version(".github/workflows/advisories.yml"), ci);
}

/// The oldest Python and Node the packages support are declared in their
/// manifests, and the tests that run on them state them again. Mutations:
/// change the floor in any one.
#[test]
fn the_tests_of_the_oldest_supported_runtimes_name_the_manifests_floors() {
    let floor = |file: &str, prefix: &str| {
        read(file)
            .lines()
            .find_map(|l| l.trim().strip_prefix(prefix))
            .and_then(|rest| rest.split('"').next())
            .unwrap_or_else(|| panic!("{file} declares no floor"))
            .to_string()
    };
    let python = floor(
        "crates/gnomon-python/pyproject.toml",
        "requires-python = \">=",
    );
    let node = floor("crates/gnomon-node/package.json", "\"node\": \">=");
    let node_major = node.split('.').next().unwrap();
    for (file, text) in [
        (
            ".github/workflows/packages.yml",
            format!("nodejs{node_major} nodejs{node_major}-npm "),
        ),
        ("mise.toml", format!("UV_PYTHON = \"{python}\"")),
        (
            ".github/workflows/ci.yml",
            format!("UV_PYTHON: \"{python}\""),
        ),
        (
            ".github/workflows/packages.yml",
            format!("SMOKE_PYTHON_VERSION: \"{python}\""),
        ),
        ("scripts/test-python.sh", format!("--python {python} ")),
        ("mise.toml", format!("tools = {{ node = \"{node}\" }}")),
    ] {
        assert!(read(file).contains(&text), "{file} lacks `{text}`");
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
