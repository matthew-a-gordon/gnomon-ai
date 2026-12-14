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

/// No run caches the build or its dependencies (ADR-0020). jdx/mise-action
/// caches its tools unless told not to. Mutations: give any workflow an
/// actions/cache step, or drop `cache: false` from any mise-action step.
#[test]
fn no_workflow_restores_or_saves_a_cache() {
    for entry in std::fs::read_dir(repo().join(".github/workflows")).unwrap() {
        let path = entry.unwrap().path();
        let workflow = std::fs::read_to_string(&path).unwrap();
        for command in commands(&workflow) {
            assert!(
                !command.contains("uses: actions/cache"),
                "{} caches: {command}",
                path.display()
            );
        }
        let lines: Vec<&str> = workflow.lines().map(str::trim).collect();
        for (at, line) in lines.iter().enumerate() {
            if !line
                .trim_start_matches("- ")
                .starts_with("uses: jdx/mise-action@")
            {
                continue;
            }
            let first = lines[..=at]
                .iter()
                .rposition(|l| l.starts_with("- "))
                .unwrap_or(at);
            let rest = lines[first + 1..]
                .iter()
                .take_while(|l| !l.starts_with("- "));
            let step: Vec<&str> = std::iter::once(lines[first]).chain(rest.copied()).collect();
            assert!(
                step.contains(&"cache: false"),
                "{}'s mise-action step caches: {step:?}",
                path.display()
            );
        }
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
