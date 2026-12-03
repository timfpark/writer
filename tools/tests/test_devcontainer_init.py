import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent.parent
GIT_ENV = {
    "GIT_AUTHOR_NAME": "Test User",
    "GIT_AUTHOR_EMAIL": "test@example.com",
    "GIT_COMMITTER_NAME": "Test User",
    "GIT_COMMITTER_EMAIL": "test@example.com",
    "GIT_CONFIG_GLOBAL": os.devnull,
    "GIT_CONFIG_NOSYSTEM": "1",
}


class DevcontainerInitTest(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.base = Path(self._tmp.name).resolve()
        self.repo = self.base / "writer"
        self.git(["init", "-b", "main", str(self.repo)])

        dc = self.repo / ".devcontainer"
        dc.mkdir()
        for name in ("init-host.sh", "init-container.sh"):
            shutil.copy2(REPO_ROOT / ".devcontainer" / name, dc / name)

        (self.repo / ".gitignore").write_text(".local/\nnode_modules/\ntarget/\n", encoding="utf-8")
        (self.repo / "README.md").write_text(
            "---\ntitle: Test\ndescription: Synthetic workspace\n---\n\n## Overview\n\nClean.\n",
            encoding="utf-8",
        )
        self.git(
            ["add", ".gitignore", "README.md", ".devcontainer/init-host.sh", ".devcontainer/init-container.sh"],
            cwd=self.repo,
        )
        self.git(["commit", "-m", "initial commit"], cwd=self.repo)

    def tearDown(self):
        self._tmp.cleanup()

    def git(self, args, cwd=None, check=True):
        env = dict(os.environ, **GIT_ENV)
        return subprocess.run(
            ["git", *args],
            cwd=self.base if cwd is None else cwd,
            env=env,
            capture_output=True,
            text=True,
            check=check,
        )

    def run_sh(self, script_path, cwd=None, extra_env=None):
        env = dict(os.environ, **GIT_ENV)
        env["GIT_CONFIG_GLOBAL"] = str(self.base / "gitconfig")
        if extra_env:
            env.update(extra_env)
        return subprocess.run(
            ["sh", str(script_path)],
            cwd=cwd or script_path.parent.parent,
            env=env,
            capture_output=True,
            text=True,
        )

    def test_init_host_main_checkout_creates_placeholder_and_preserves_host_node_modules(self):
        marker = self.repo / "webapp/node_modules/host-marker"
        marker.parent.mkdir(parents=True)
        marker.write_text("darwin-binary\n", encoding="utf-8")

        res = self.run_sh(self.repo / ".devcontainer/init-host.sh")
        self.assertEqual(res.returncode, 0, res.stderr)

        git_common = self.repo / ".local/devcontainer/git-common"
        self.assertTrue(git_common.is_dir())
        self.assertFalse(git_common.is_symlink())
        self.assertTrue((self.repo / "tools/node_modules").is_dir())
        self.assertEqual(marker.read_text(encoding="utf-8"), "darwin-binary\n")

    def test_init_host_worktree_symlinks_common_git_dir_idempotently(self):
        wt = self.base / "writer-feat-demo"
        self.git(
            ["-c", "worktree.useRelativePaths=true", "worktree", "add", "-b", "feat-demo", str(wt), "HEAD"],
            cwd=self.repo,
        )

        first = self.run_sh(wt / ".devcontainer/init-host.sh")
        self.assertEqual(first.returncode, 0, first.stderr)
        git_common = wt / ".local/devcontainer/git-common"
        self.assertTrue(git_common.is_symlink())
        self.assertEqual(git_common.resolve(), (self.repo / ".git").resolve())

        # Re-running is idempotent and leaves parent .git intact.
        second = self.run_sh(wt / ".devcontainer/init-host.sh")
        self.assertEqual(second.returncode, 0, second.stderr)
        self.assertTrue(git_common.is_symlink())
        self.assertTrue((self.repo / ".git/HEAD").is_file())

    def test_init_container_wires_worktree_git_and_creates_cargo_target_dir(self):
        wt = self.base / "writer-feat-demo"
        self.git(
            ["-c", "worktree.useRelativePaths=true", "worktree", "add", "-b", "feat-demo", str(wt), "HEAD"],
            cwd=self.repo,
        )

        # Simulate the container's /workspaces layout where only the worktree
        # and the mounted common .git dir exist at /workspaces/.writer-git-common/.git.
        workspaces = self.base / "workspaces"
        workspaces.mkdir()
        sim_wt = workspaces / "writer-feat-demo"
        shutil.copytree(wt, sim_wt)
        sim_common = workspaces / ".writer-git-common/.git"
        sim_common.parent.mkdir(parents=True)
        shutil.copytree(self.repo / ".git", sim_common)

        cargo_target = self.base / "container-cargo-target"
        res = self.run_sh(
            sim_wt / ".devcontainer/init-container.sh",
            extra_env={"CARGO_TARGET_DIR": str(cargo_target)},
        )
        self.assertEqual(res.returncode, 0, res.stderr)
        self.assertTrue(cargo_target.is_dir())

        linked_parent_git = workspaces / "writer/.git"
        self.assertTrue(linked_parent_git.is_symlink())
        self.assertEqual(linked_parent_git.resolve(), sim_common.resolve())

        # Git commands and git ls-files now work inside the simulated worktree container.
        head = self.git(["rev-parse", "HEAD"], cwd=sim_wt).stdout.strip()
        expected_head = self.git(["rev-parse", "HEAD"], cwd=self.repo).stdout.strip()
        self.assertEqual(head, expected_head)
        status = self.git(["status", "--porcelain"], cwd=sim_wt)
        self.assertEqual(status.returncode, 0, status.stderr)
        files = self.git(["ls-files", "--", "*.md"], cwd=sim_wt).stdout.splitlines()
        self.assertIn("README.md", files)

    def test_init_container_skips_symlink_when_common_dir_already_mounted_natively(self):
        wt = self.base / "writer-feat-native"
        self.git(
            ["-c", "worktree.useRelativePaths=true", "worktree", "add", "-b", "feat-native", str(wt), "HEAD"],
            cwd=self.repo,
        )

        workspaces = self.base / "workspaces-native"
        workspaces.mkdir()
        sim_wt = workspaces / "writer-feat-native"
        shutil.copytree(wt, sim_wt)
        # Native mount already placed ../writer/.git directly.
        native_git = workspaces / "writer/.git"
        shutil.copytree(self.repo / ".git", native_git)
        sim_common = workspaces / ".writer-git-common/.git"
        shutil.copytree(self.repo / ".git", sim_common)

        res = self.run_sh(sim_wt / ".devcontainer/init-container.sh")
        self.assertEqual(res.returncode, 0, res.stderr)
        self.assertFalse(native_git.is_symlink())
        self.assertTrue(native_git.is_dir())

    def test_init_container_main_checkout_does_not_create_sibling_symlinks(self):
        workspaces = self.base / "workspaces-main"
        workspaces.mkdir()
        sim_main = workspaces / "writer"
        shutil.copytree(self.repo, sim_main)
        empty_common = workspaces / ".writer-git-common/.git"
        empty_common.mkdir(parents=True)

        res = self.run_sh(sim_main / ".devcontainer/init-container.sh")
        self.assertEqual(res.returncode, 0, res.stderr)
        self.assertEqual(res.stderr, "")
        self.assertFalse((sim_main / ".git").is_symlink())
        self.assertTrue((sim_main / ".git").is_dir())

    def test_init_host_warns_when_linked_worktree_cannot_resolve_common_dir(self):
        broken_wt = self.base / "writer-broken"
        shutil.copytree(self.repo, broken_wt, ignore=shutil.ignore_patterns(".git"))
        (broken_wt / ".git").write_text("gitdir: ../missing/.git/worktrees/broken\n", encoding="utf-8")

        res = self.run_sh(broken_wt / ".devcontainer/init-host.sh")
        self.assertEqual(res.returncode, 0, res.stderr)
        self.assertIn("init-host: warning:", res.stderr)
        git_common = broken_wt / ".local/devcontainer/git-common"
        self.assertTrue(git_common.is_dir())
        self.assertFalse(git_common.is_symlink())

    def test_init_container_warns_when_common_mount_is_missing_for_worktree(self):
        wt = self.base / "writer-feat-unmounted"
        self.git(
            ["-c", "worktree.useRelativePaths=true", "worktree", "add", "-b", "feat-unmounted", str(wt), "HEAD"],
            cwd=self.repo,
        )

        workspaces = self.base / "workspaces-unmounted"
        workspaces.mkdir()
        sim_wt = workspaces / "writer-feat-unmounted"
        shutil.copytree(wt, sim_wt)
        empty_common = workspaces / ".writer-git-common/.git"
        empty_common.mkdir(parents=True)

        res = self.run_sh(sim_wt / ".devcontainer/init-container.sh")
        self.assertEqual(res.returncode, 0, res.stderr)
        self.assertIn("init-container: warning:", res.stderr)
        self.assertFalse((workspaces / "writer/.git").exists())


if __name__ == "__main__":
    unittest.main()
