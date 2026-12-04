"""Writes the release notes of a version tag to standard output (#69).

    python3 scripts/release-notes.py <tag> <gnomon binary>

The notes name the range of `gnomon.schema_version` the release accepts, as
`<gnomon binary> --version` prints it, and list the migration files the
release adds: those under crates/gnomon/migrations at <tag> that the previous
version tag (the newest `v*` tag reachable from <tag>'s parent) did not hold.
A first release adds every file. The release workflow runs it with the Linux
x64 server binary it built. Tests: python3 scripts/test_release_notes.py
"""

import re
import subprocess
import sys

MIGRATIONS = "crates/gnomon/migrations"


def git(*args, cwd=None):
    return subprocess.run(["git", *args], cwd=cwd, check=True, capture_output=True, text=True).stdout


def previous_tag(tag, cwd=None):
    """The newest version tag reachable from `tag`'s parent, or None."""
    try:
        git("rev-parse", "--verify", "--quiet", f"{tag}^", cwd=cwd)
    except subprocess.CalledProcessError:
        return None
    tags = git("tag", "--merged", f"{tag}^", "--sort=-v:refname", "--list", "v*", cwd=cwd).split()
    return tags[0] if tags else None


def migrations_at(ref, cwd=None):
    names = git("ls-tree", "--name-only", f"{ref}:{MIGRATIONS}", cwd=cwd).split()
    return {n for n in names if n.endswith(".sql")}


def added_migrations(tag, cwd=None):
    now = migrations_at(tag, cwd)
    before = previous_tag(tag, cwd)
    return sorted(now - migrations_at(before, cwd)) if before else sorted(now)


def schema_versions(version_line):
    """(release, oldest, newest) from `gnomon --version`."""
    m = re.fullmatch(r"gnomon (\S+) \(gnomon\.schema_version (\d+) to (\d+)\)\s*", version_line)
    if not m:
        raise ValueError(f"not a gnomon --version line: {version_line!r}")
    return m.group(1), int(m.group(2)), int(m.group(3))


def notes(tag, version_line, cwd=None):
    release, oldest, newest = schema_versions(version_line)
    if tag != f"v{release}":
        raise ValueError(f"tag {tag} does not name the release {release}")
    accepts = f"version {oldest}" if oldest == newest else f"versions {oldest} to {newest}"
    lines = [
        f"gnomon {release} runs against `gnomon.schema_version` {accepts}.",
        "",
        "## Migrations this release adds",
        "",
    ]
    added = added_migrations(tag, cwd)
    if added:
        lines.append(
            f"Copy these files from `{MIGRATIONS}` into your migration chain and apply them in order (ADR-0006):"
        )
        lines.append("")
        lines.extend(f"- `{name}`" for name in added)
    else:
        lines.append("This release adds no migration files.")
    return "\n".join(lines) + "\n"


def main(argv):
    if len(argv) != 3:
        sys.exit(__doc__)
    tag, binary = argv[1], argv[2]
    version_line = subprocess.run([binary, "--version"], check=True, capture_output=True, text=True).stdout
    sys.stdout.write(notes(tag, version_line))


if __name__ == "__main__":
    main(sys.argv)
