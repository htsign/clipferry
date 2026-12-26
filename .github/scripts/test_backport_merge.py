import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).with_name("backport_merge.py")

CARGO_TOML = """[workspace]
members = ["crates/app", "crates/core"]

[workspace.package]
version = "{version}"

[workspace.dependencies]
bar = "1.0"
foo = "1.0"
"""

CARGO_LOCK = """version = 4

[[package]]
name = "bar"
version = "{bar}"
source = "registry+https://github.com/rust-lang/crates.io-index"

[[package]]
name = "foo"
version = "{foo}"
source = "registry+https://github.com/rust-lang/crates.io-index"

[[package]]
name = "sample-app"
version = "{version}"
dependencies = [
 "bar",
 "foo",
 "sample-core",
]

[[package]]
name = "sample-core"
version = "{version}"
"""

MAIN_RS = """fn main() {
    println!("hello");
}
"""


def cargo_lock(version, bar="1.0.0", foo="1.0.0"):
    return CARGO_LOCK.format(version=version, bar=bar, foo=foo)


def version_files(version, **locked):
    return {"Cargo.toml": CARGO_TOML.format(version=version), "Cargo.lock": cargo_lock(version, **locked)}


DEVELOP = {"src/app.rs": "// develop\n", **version_files("0.5.1")}
HOTFIX = {"src/main.rs": MAIN_RS.replace("hello", "hello, hotfix"), **version_files("0.5.1")}


def isolated_env():
    env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
    env["GIT_CONFIG_GLOBAL"] = os.devnull
    env["GIT_CONFIG_NOSYSTEM"] = "1"
    return env


class Repo:
    def __init__(self, path):
        self.path = Path(path)
        self.git("init", "--initial-branch=main")
        self.git("config", "user.name", "Test")
        self.git("config", "user.email", "test@example.com")
        self.set_version("0.5.0")
        self.write("src/main.rs", MAIN_RS)
        self.commit("Initial commit")

    def git(self, *args):
        result = subprocess.run(
            ["git", *args], cwd=self.path, env=isolated_env(), capture_output=True, text=True, check=True
        )
        return result.stdout.strip()

    def write(self, name, text):
        file = self.path / name
        file.parent.mkdir(parents=True, exist_ok=True)
        file.write_text(text, encoding="utf-8", newline="\n")

    def change(self, files):
        for name, text in files.items():
            if text is None:
                (self.path / name).unlink()
            else:
                self.write(name, text)

    def set_version(self, version):
        self.change(version_files(version))

    def commit(self, message):
        self.git("add", "--all")
        self.git("commit", "--message", message)

    def diverge(self, develop=DEVELOP, hotfix=HOTFIX):
        self.git("switch", "--create", "develop")
        self.change(develop)
        self.commit("Change on develop")
        self.git("switch", "main")
        self.change(hotfix)
        self.commit("Hotfix")
        self.git("switch", "--create", "backport", "develop")
        return self.head()

    def read(self, name):
        return (self.path / name).read_text(encoding="utf-8")

    def head(self):
        return self.git("rev-parse", "HEAD")

    def parents(self, ref="HEAD"):
        return self.git("rev-list", "--parents", "--max-count=1", ref).split()[1:]

    def has_ref(self, ref):
        result = subprocess.run(
            ["git", "rev-parse", "--quiet", "--verify", ref], cwd=self.path, env=isolated_env(), capture_output=True
        )
        return result.returncode == 0

    def run_script(self, *args):
        return subprocess.run(
            [sys.executable, str(SCRIPT), *args],
            cwd=self.path,
            env=isolated_env(),
            capture_output=True,
            text=True,
            timeout=60,
        )


class BackportMergeTest(unittest.TestCase):
    def setUp(self):
        self.repo = self.make_repo()

    def make_repo(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        return Repo(tmp.name)

    def assert_aborted(self, repo, result, head, code, *names):
        self.assertEqual(result.returncode, code, result.stderr)
        self.assertEqual(result.stdout, "")
        self.assertNotIn("Traceback", result.stderr)
        for name in names:
            self.assertIn(name, result.stderr)
        self.assertEqual(repo.head(), head)
        self.assertFalse(repo.has_ref("MERGE_HEAD"))
        self.assertEqual(repo.git("status", "--porcelain"), "")

    def test_exits_with_3_and_keeps_head_when_main_only_merged_develop(self):
        repo = self.repo
        repo.git("switch", "--create", "develop")
        repo.write("src/main.rs", MAIN_RS.replace("hello", "hello, develop"))
        repo.set_version("0.5.1")
        repo.commit("Change on develop")
        repo.git("switch", "main")
        repo.git("merge", "--no-ff", "--message", "Release", "develop")
        repo.git("switch", "--create", "backport", "develop")
        head = repo.head()

        result = repo.run_script("main")

        self.assertEqual(result.returncode, 3, result.stderr)
        self.assertEqual(repo.head(), head)
        self.assertEqual(result.stdout, "")

    def test_merges_main_with_develop_version_raised_by_the_hotfix_count(self):
        repo = self.repo
        repo.git("switch", "--create", "develop")
        repo.write("src/app.rs", "// first\n")
        repo.set_version("0.5.1")
        repo.commit("First change on develop")
        repo.write("src/app.rs", "// first\n// second\n")
        repo.set_version("0.5.2")
        repo.commit("Second change on develop")
        repo.git("switch", "main")
        repo.write("src/main.rs", MAIN_RS.replace("hello", "hello, hotfix"))
        repo.set_version("0.5.1")
        repo.commit("Hotfix")
        main = repo.head()
        repo.git("switch", "--create", "backport", "develop")
        head = repo.head()

        result = repo.run_script("main")

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout, "0.5.3\n")
        self.assertEqual(repo.parents(), [head, main])
        self.assertEqual(repo.read("Cargo.toml"), CARGO_TOML.format(version="0.5.3"))
        self.assertEqual(repo.read("Cargo.lock"), cargo_lock("0.5.3"))
        self.assertEqual(repo.read("src/main.rs"), MAIN_RS.replace("hello", "hello, hotfix"))
        self.assertEqual(repo.read("src/app.rs"), "// first\n// second\n")
        self.assertEqual(repo.git("status", "--porcelain"), "")

    def test_raises_the_version_even_when_develop_and_main_have_the_same_version(self):
        repo = self.repo
        repo.diverge(
            develop={**DEVELOP, **version_files("0.5.1")},
            hotfix={**HOTFIX, **version_files("0.5.1")},
        )

        result = repo.run_script("main")

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout, "0.5.2\n")
        self.assertEqual(repo.read("Cargo.toml"), CARGO_TOML.format(version="0.5.2"))
        self.assertEqual(repo.read("Cargo.lock"), cargo_lock("0.5.2"))

    def test_keeps_dependency_changes_from_both_sides_of_cargo_lock(self):
        repo = self.repo
        repo.diverge(
            develop=version_files("0.6.0", bar="1.1.0"),
            hotfix=version_files("0.5.1", foo="1.0.1"),
        )

        result = repo.run_script("main")

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout, "0.6.1\n")
        self.assertEqual(repo.read("Cargo.lock"), cargo_lock("0.6.1", bar="1.1.0", foo="1.0.1"))

    def test_exits_with_2_and_leaves_no_merge_when_changes_conflict_outside_the_version_lines(self):
        develop = version_files("0.5.2")
        hotfix = version_files("0.5.1")
        cases = [
            (
                "dependency line in Cargo.toml",
                {**develop, "Cargo.toml": develop["Cargo.toml"].replace('foo = "1.0"', 'foo = "1.1"')},
                {**hotfix, "Cargo.toml": hotfix["Cargo.toml"].replace('foo = "1.0"', 'foo = "1.2"')},
                ["Cargo.toml"],
            ),
            (
                "several files besides the version files",
                {
                    **develop,
                    "src/main.rs": MAIN_RS.replace("hello", "hello, develop"),
                    "src/lib.rs": "pub fn f() { /* develop */ }\n",
                },
                {
                    **hotfix,
                    "src/main.rs": MAIN_RS.replace("hello", "hello, hotfix"),
                    "src/lib.rs": "pub fn f() { /* hotfix */ }\n",
                },
                ["src/main.rs", "src/lib.rs"],
            ),
            ("Cargo.lock modified on develop and deleted on main", develop, {**hotfix, "Cargo.lock": None}, ["Cargo.lock"]),
        ]
        for name, develop_files, hotfix_files, conflicted in cases:
            with self.subTest(name):
                repo = self.make_repo()
                repo.write("src/lib.rs", "pub fn f() {}\n")
                repo.commit("Add lib.rs")
                head = repo.diverge(develop_files, hotfix_files)

                result = repo.run_script("main")

                self.assert_aborted(repo, result, head, 2, *conflicted)

    def test_exits_with_1_without_a_traceback_when_the_hotfix_raised_the_minor(self):
        repo = self.repo
        head = repo.diverge(hotfix={**HOTFIX, **version_files("0.6.0")})

        result = repo.run_script("main")

        self.assert_aborted(repo, result, head, 1)
        self.assertNotEqual(result.stderr, "")

    def test_exits_with_1_and_prints_usage_when_not_given_exactly_one_argument(self):
        cases = [
            ("no arguments", []),
            ("two arguments", ["main", "main"]),
        ]
        for name, args in cases:
            with self.subTest(name, args=args):
                repo = self.make_repo()
                head = repo.diverge()

                result = repo.run_script(*args)

                self.assertEqual(result.returncode, 1, result.stderr)
                self.assertEqual(result.stdout, "")
                self.assertIn("Usage", result.stderr)
                self.assertEqual(repo.head(), head)

    def test_exits_with_1_and_keeps_local_changes_when_git_merge_refuses_to_start(self):
        repo = self.repo
        head = repo.diverge(hotfix={"src/new.rs": "// hotfix\n", **version_files("0.5.1")})
        repo.write("src/new.rs", "local\n")

        result = repo.run_script("main")

        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertEqual(repo.head(), head)
        self.assertFalse(repo.has_ref("MERGE_HEAD"))
        self.assertEqual(result.stdout, "")
        self.assertNotIn("Traceback", result.stderr)
        self.assertIn("src/new.rs", result.stderr)
        self.assertNotIn("uncommitted changes", result.stderr)
        self.assertEqual(repo.read("src/new.rs"), "local\n")
        self.assertEqual(repo.git("status", "--porcelain"), "?? src/new.rs")

    def test_exits_with_1_when_there_are_multiple_merge_bases(self):
        repo = self.repo
        repo.git("switch", "--create", "develop")
        repo.write("src/app.rs", "// develop\n")
        repo.commit("Change on develop")
        develop = repo.head()
        repo.git("switch", "main")
        repo.write("src/lib.rs", "// main\n")
        repo.commit("Change on main")
        main = repo.head()
        repo.git("merge", "--no-ff", "--message", "Merge develop into main", develop)
        repo.git("switch", "develop")
        repo.git("merge", "--no-ff", "--message", "Merge main into develop", main)
        repo.set_version("0.5.2")
        repo.commit("Raise the version on develop")
        repo.git("switch", "main")
        repo.write("src/main.rs", MAIN_RS.replace("hello", "hello, hotfix"))
        repo.set_version("0.5.1")
        repo.commit("Hotfix")
        repo.git("switch", "--create", "backport", "develop")
        head = repo.head()
        self.assertGreaterEqual(len(repo.git("merge-base", "--all", "HEAD", "main").split()), 2)

        result = repo.run_script("main")

        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertEqual(repo.head(), head)
        self.assertEqual(result.stdout, "")
        self.assertNotIn("Traceback", result.stderr)
        self.assertIn("merge base", result.stderr)

    def test_exits_with_1_without_a_traceback_when_main_ref_does_not_exist(self):
        repo = self.repo
        repo.git("switch", "--create", "backport")
        head = repo.head()

        result = repo.run_script("no-such-ref")

        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertEqual(result.stdout, "")
        self.assertNotIn("Traceback", result.stderr)
        self.assertEqual(repo.head(), head)

    def test_exits_with_1_and_keeps_the_merge_in_progress_when_one_is_already_running(self):
        repo = self.repo
        repo.diverge()
        repo.git("switch", "--create", "other")
        repo.write("src/other.rs", "// other\n")
        repo.commit("Change on other")
        other = repo.head()
        repo.git("switch", "backport")
        repo.git("merge", "--no-ff", "--no-commit", "other")
        head = repo.head()

        result = repo.run_script("main")

        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertEqual(result.stdout, "")
        self.assertNotIn("Traceback", result.stderr)
        self.assertEqual(repo.head(), head)
        self.assertEqual(repo.git("rev-parse", "MERGE_HEAD"), other)

    def test_exits_with_1_and_leaves_no_merge_when_cargo_lock_of_main_is_unusable(self):
        without_members = (
            'version = 4\n\n[[package]]\nname = "bar"\nversion = "1.0.0"\n'
            'source = "registry+https://github.com/rust-lang/crates.io-index"\n'
        )
        cases = [
            ("deleted, unchanged on develop", {"src/app.rs": "// develop\n"}, None),
            ("without the workspace members", version_files("0.5.2"), without_members),
        ]
        for name, develop, main_lock in cases:
            with self.subTest(name):
                repo = self.make_repo()
                head = repo.diverge(develop, hotfix={**version_files("0.5.1"), "Cargo.lock": main_lock})

                result = repo.run_script("main")

                self.assert_aborted(repo, result, head, 1, "Cargo.lock")

    def test_exits_with_1_and_changes_nothing_when_tracked_files_have_uncommitted_changes(self):
        cases = [
            ("unstaged change", False),
            ("staged change", True),
        ]
        for name, staged in cases:
            with self.subTest(name):
                repo = self.make_repo()
                head = repo.diverge(develop={"src/app.rs": "// develop\n"})
                repo.write("src/app.rs", "// local\n")
                if staged:
                    repo.git("add", "src/app.rs")
                status = repo.git("status", "--porcelain")

                result = repo.run_script("main")

                self.assertEqual(result.returncode, 1, result.stderr)
                self.assertEqual(result.stdout, "")
                self.assertNotIn("Traceback", result.stderr)
                self.assertIn("uncommitted changes", result.stderr)
                self.assertIn("src/app.rs", result.stderr)
                self.assertEqual(repo.head(), head)
                self.assertFalse(repo.has_ref("MERGE_HEAD"))
                self.assertEqual(repo.read("src/app.rs"), "// local\n")
                self.assertEqual(repo.git("status", "--porcelain"), status)

    @unittest.skipIf(sys.platform == "win32", "the hooks are shell scripts, which git on Windows does not run as written here")
    def test_exits_with_1_and_aborts_the_merge_when_git_fails_after_starting_it(self):
        repo = self.repo
        head = repo.diverge()
        hooks = repo.path / ".git" / "hooks"
        hooks.mkdir(exist_ok=True)
        for name in ("pre-merge-commit", "pre-commit"):
            hook = hooks / name
            hook.write_text("#!/bin/sh\nexit 1\n", encoding="utf-8", newline="\n")
            hook.chmod(0o755)

        result = repo.run_script("main")

        self.assert_aborted(repo, result, head, 1)

    def test_creates_a_merge_commit_instead_of_fast_forwarding(self):
        repo = self.repo
        repo.git("switch", "--create", "develop")
        repo.git("switch", "main")
        repo.write("src/main.rs", MAIN_RS.replace("hello", "hello, hotfix"))
        repo.set_version("0.5.1")
        repo.commit("Hotfix")
        main = repo.head()
        repo.git("switch", "--create", "backport", "develop")
        head = repo.head()

        result = repo.run_script("main")

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout, "0.5.1\n")
        self.assertEqual(repo.parents(), [head, main])
        self.assertEqual(repo.read("Cargo.toml"), CARGO_TOML.format(version="0.5.1"))
        self.assertEqual(repo.read("Cargo.lock"), cargo_lock("0.5.1"))


if __name__ == "__main__":
    unittest.main()
