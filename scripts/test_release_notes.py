"""Tests of scripts/release-notes.py on throwaway git repositories (#69). Run: python3 scripts/test_release_notes.py"""
import importlib.util
import subprocess
import tempfile
import unittest
from pathlib import Path

spec = importlib.util.spec_from_file_location("release_notes", Path(__file__).with_name("release-notes.py"))
rn = importlib.util.module_from_spec(spec)
spec.loader.exec_module(rn)


class Repo:
    def __init__(self, path):
        self.path = Path(path)
        self.git("init", "-q", "-b", "main")
        self.git("config", "user.email", "test@example.invalid")
        self.git("config", "user.name", "test")

    def git(self, *args):
        subprocess.run(["git", *args], cwd=self.path, check=True, capture_output=True)

    def commit(self, *migrations, tag=None):
        folder = self.path / rn.MIGRATIONS
        folder.mkdir(parents=True, exist_ok=True)
        for name in migrations:
            (folder / name).write_text("select 1;\n")
        (self.path / "other.txt").write_text(str(len(list(folder.iterdir()))) + repr(tag))
        self.git("add", "-A")
        self.git("commit", "-q", "-m", "change")
        if tag:
            self.git("tag", tag)


class ReleaseNotes(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.repo = Repo(self.dir.name)

    def tearDown(self):
        self.dir.cleanup()

    def test_a_first_release_lists_every_migration_file(self):
        self.repo.commit("0001_schema.sql", "0002_kinds.sql", tag="v0.1.0")
        text = rn.notes("v0.1.0", "gnomon 0.1.0 (gnomon.schema_version 2 to 2)\n", cwd=self.dir.name)
        self.assertIn("runs against `gnomon.schema_version` version 2.", text)
        self.assertIn("- `0001_schema.sql`\n- `0002_kinds.sql`\n", text)

    def test_a_later_release_lists_only_the_files_added_since_the_previous_tag(self):
        self.repo.commit("0001_schema.sql", tag="v0.1.0")
        self.repo.commit("0002_kinds.sql")
        self.repo.commit("0003_search.sql", tag="v0.2.0")
        text = rn.notes("v0.2.0", "gnomon 0.2.0 (gnomon.schema_version 2 to 3)", cwd=self.dir.name)
        self.assertIn("versions 2 to 3", text)
        self.assertIn("- `0002_kinds.sql`\n- `0003_search.sql`\n", text)
        self.assertNotIn("0001_schema", text)

    def test_a_release_with_no_new_file_says_so(self):
        self.repo.commit("0001_schema.sql", tag="v0.1.0")
        self.repo.commit(tag="v0.1.1")
        text = rn.notes("v0.1.1", "gnomon 0.1.1 (gnomon.schema_version 1 to 1)", cwd=self.dir.name)
        self.assertIn("This release adds no migration files.", text)

    def test_a_tag_that_does_not_name_the_binary_release_is_refused(self):
        self.repo.commit("0001_schema.sql", tag="v0.2.0")
        with self.assertRaisesRegex(ValueError, "does not name the release"):
            rn.notes("v0.2.0", "gnomon 0.1.0 (gnomon.schema_version 1 to 1)", cwd=self.dir.name)

    def test_a_version_line_without_the_schema_range_is_refused(self):
        with self.assertRaisesRegex(ValueError, "not a gnomon --version line"):
            rn.schema_versions("gnomon 0.1.0")


if __name__ == "__main__":
    unittest.main()
