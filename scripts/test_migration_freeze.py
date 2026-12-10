"""Tests of scripts/check-migration-freeze.sh on throwaway git repositories (#272).
Run: python3 scripts/test_migration_freeze.py"""
import subprocess
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).with_name("check-migration-freeze.sh")
MIGRATIONS = "crates/gnomon/migrations"


class Repo:
    def __init__(self, path):
        self.path = Path(path)
        self.git("init", "-q", "-b", "main")
        self.git("config", "user.email", "test@example.invalid")
        self.git("config", "user.name", "test")
        self.git("config", "commit.gpgsign", "false")
        self.git("config", "tag.gpgsign", "false")

    def git(self, *args):
        subprocess.run(["git", *args], cwd=self.path, check=True, capture_output=True)

    def write(self, name, sql):
        folder = self.path / MIGRATIONS
        folder.mkdir(parents=True, exist_ok=True)
        (folder / name).write_text(sql)

    def commit(self, tag=None):
        self.git("add", "-A")
        self.git("commit", "-q", "--allow-empty", "-m", "change")
        if tag:
            self.git("tag", tag)

    def check(self, path=None):
        return subprocess.run(["bash", str(SCRIPT), str(path or self.path)], capture_output=True, text=True)


class MigrationFreeze(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.repo = Repo(self.dir.name)
        self.repo.write("0001_schema.sql", "create schema gnomon;\n")
        self.repo.write("0002_kinds.sql", "create table gnomon.kind ();\n")

    def tearDown(self):
        self.dir.cleanup()

    def assertPasses(self):
        run = self.repo.check()
        self.assertEqual(run.returncode, 0, run.stdout + run.stderr)
        return run

    def assertFails(self, *words):
        # Exit 1 is a released file that changed. A git error exits otherwise.
        run = self.repo.check()
        self.assertEqual(run.returncode, 1, run.stdout + run.stderr)
        for word in words:
            self.assertIn(word, run.stderr)
        return run

    def test_with_no_version_tag_the_files_may_still_change(self):
        self.repo.commit(tag="nightly")
        self.repo.write("0001_schema.sql", "create schema gnomon_renamed;\n")
        self.repo.commit()
        self.assertIn("not frozen", self.assertPasses().stdout)

    def test_an_edited_released_file_fails_naming_the_file_and_the_tag(self):
        self.repo.commit(tag="v0.1.0")
        self.repo.write("0002_kinds.sql", "create table gnomon.kind (id int);\n")
        self.repo.commit()
        run = self.assertFails(f"{MIGRATIONS}/0002_kinds.sql", "v0.1.0", "changed")
        self.assertNotIn("0001_schema.sql", run.stderr)

    def test_a_deleted_released_file_fails_naming_the_file_and_the_tag(self):
        self.repo.commit(tag="v0.1.0")
        self.repo.git("rm", "-q", f"{MIGRATIONS}/0002_kinds.sql")
        self.repo.commit()
        self.assertFails(f"{MIGRATIONS}/0002_kinds.sql", "v0.1.0", "deleted")

    def test_a_renumbered_released_file_fails_naming_the_file_and_the_tag(self):
        self.repo.commit(tag="v0.1.0")
        self.repo.git("mv", f"{MIGRATIONS}/0002_kinds.sql", f"{MIGRATIONS}/0003_kinds.sql")
        self.repo.commit()
        run = self.assertFails(f"{MIGRATIONS}/0002_kinds.sql", "v0.1.0", "renumbered")
        self.assertIn(f"{MIGRATIONS}/0003_kinds.sql", run.stderr)

    def test_unchanged_released_files_pass(self):
        self.repo.commit(tag="v0.1.0")
        (self.repo.path / "README.md").write_text("a later change\n")
        self.repo.commit()
        self.assertIn("2 migration files that v* tags released are unchanged (latest: v0.1.0)", self.assertPasses().stdout)

    def test_a_new_higher_numbered_file_after_the_tag_passes(self):
        self.repo.commit(tag="v0.1.0")
        self.repo.write("0003_search.sql", "create table gnomon.search ();\n")
        self.repo.commit()
        self.assertPasses()

    def test_a_pre_release_tag_freezes_the_files(self):
        self.repo.commit(tag="v0.1.0-rc.1")
        self.repo.write("0001_schema.sql", "create schema gnomon_renamed;\n")
        self.repo.commit()
        self.assertFails(f"{MIGRATIONS}/0001_schema.sql", "v0.1.0-rc.1", "changed")

    def test_the_newest_tag_freezes_the_files_it_added(self):
        self.repo.commit(tag="v0.1.0")
        self.repo.write("0003_search.sql", "create table gnomon.search ();\n")
        self.repo.commit(tag="v0.2.0")
        self.repo.write("0003_search.sql", "create table gnomon.search (id int);\n")
        self.repo.commit()
        self.assertFails(f"{MIGRATIONS}/0003_search.sql", "v0.2.0", "changed")

    def test_a_tag_the_commit_does_not_descend_from_freezes_nothing(self):
        self.repo.commit()
        self.repo.git("switch", "-q", "-c", "elsewhere")
        self.repo.commit(tag="v9.0.0")
        self.repo.git("switch", "-q", "main")
        self.repo.write("0002_kinds.sql", "create table gnomon.kind (id int);\n")
        self.repo.commit()
        self.assertPasses()

    def test_a_tag_on_a_merged_branch_does_not_hide_a_later_tag(self):
        # git describe would name v0.1.1, the tag on the merge's first parent.
        self.repo.commit(tag="v0.1.0")
        self.repo.git("switch", "-q", "-c", "hotfix")
        self.repo.commit(tag="v0.1.1")
        self.repo.git("switch", "-q", "main")
        self.repo.write("0003_search.sql", "create table gnomon.search ();\n")
        self.repo.commit(tag="v0.2.0")
        self.repo.git("switch", "-q", "hotfix")
        self.repo.git("merge", "-q", "--no-edit", "main")
        self.repo.write("0003_search.sql", "create table gnomon.search (id int);\n")
        self.repo.commit()
        self.assertFails(f"{MIGRATIONS}/0003_search.sql", "v0.2.0", "changed")

    def test_a_file_is_named_once_with_the_tag_that_froze_it(self):
        self.repo.commit(tag="v0.1.0-rc.1")
        self.repo.commit(tag="v0.1.0")
        self.repo.commit(tag="v0.1.1")
        self.repo.write("0001_schema.sql", "create schema gnomon_renamed;\n")
        self.repo.commit()
        run = self.assertFails("was released in v0.1.0-rc.1 ")
        self.assertEqual(run.stderr.count("0001_schema.sql"), 1, run.stderr)

    def test_a_subdirectory_checks_its_whole_repository(self):
        self.repo.commit(tag="v0.1.0")
        self.repo.write("0002_kinds.sql", "create table gnomon.kind (id int);\n")
        self.repo.commit()
        run = self.repo.check(self.repo.path / "crates")
        self.assertEqual(run.returncode, 1, run.stdout + run.stderr)
        self.assertIn(f"{MIGRATIONS}/0002_kinds.sql", run.stderr)

    def test_a_path_outside_any_repository_fails(self):
        with tempfile.TemporaryDirectory() as elsewhere:
            run = self.repo.check(elsewhere)
        self.assertEqual(run.returncode, 128, run.stdout + run.stderr)
        self.assertIn("not a git repository", run.stderr)


if __name__ == "__main__":
    unittest.main()
