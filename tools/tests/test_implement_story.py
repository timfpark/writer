import json
import os
import shutil
import stat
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


class ImplementStoryTest(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.base = Path(self._tmp.name).resolve()
        self.origin = self.base / "origin.git"
        self.repo = self.base / "writer"
        self.bin = self.base / "bin"
        self.bin.mkdir()

        for tool in ("bash", "cat", "dirname", "pwd", "basename", "env", "mktemp", "rm", "git"):
            found = shutil.which(tool)
            if found:
                (self.bin / tool).symlink_to(found)
        (self.bin / "python3").symlink_to(sys.executable)

        self.git(["init", "--bare", "-b", "main", str(self.origin)])
        self.git(["init", "-b", "main", str(self.repo)])
        self.git(["remote", "add", "origin", str(self.origin)], cwd=self.repo)

        (self.repo / "tools").mkdir()
        shutil.copy2(REPO_ROOT / "tools/implement-story", self.repo / "tools/implement-story")
        (self.repo / "service").mkdir()
        (self.repo / "service/Cargo.toml").write_text("[workspace]\n", encoding="utf-8")
        (self.repo / "docs/backlog").mkdir(parents=True)
        (self.repo / "docs/backlog/0099-demo-story.md").write_text(
            "---\ntitle: Demo\ndescription: Synthetic story\n---\n",
            encoding="utf-8",
        )

        self.git(
            [
                "add",
                "tools/implement-story",
                "service/Cargo.toml",
                "docs/backlog/0099-demo-story.md",
            ],
            cwd=self.repo,
        )
        self.git(["commit", "-m", "initial commit"], cwd=self.repo)
        self.git(["push", "-u", "origin", "main"], cwd=self.repo)
        self.git(["remote", "set-head", "origin", "main"], cwd=self.repo)

        self.cargo_log = self.add_cargo_stub()
        self.gh_log = self.add_gh_stub()

    def tearDown(self):
        self._tmp.cleanup()

    def write_exec(self, path, body):
        path.write_text(body, encoding="utf-8")
        path.chmod(path.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)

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

    def add_cargo_stub(self):
        log = self.base / "cargo-calls.log"
        self.write_exec(
            self.bin / "cargo",
            f"""#!/usr/bin/env python3
import os, sys
with open({str(log)!r}, "a", encoding="utf-8") as fh:
    fh.write(os.getcwd() + "|" + " ".join(sys.argv[1:]) + "\\n")
""",
        )
        return log

    def add_gh_stub(
        self,
        existing_pr_url="",
        created_pr_url="https://github.com/example/writer/pull/123",
        create_exit_code=0,
    ):
        log = self.base / "gh-calls.jsonl"
        self.write_exec(
            self.bin / "gh",
            f"""#!/usr/bin/env python3
import json, os, sys

args = sys.argv[1:]
with open({str(log)!r}, "a", encoding="utf-8") as fh:
    fh.write(
        json.dumps(
            {{
                "args": args,
                "cwd": os.getcwd(),
                "env": {{
                    k: os.environ.get(k)
                    for k in ("GH_TOKEN", "GITHUB_TOKEN")
                }},
            }}
        )
        + "\\n"
    )

if args[:2] == ["pr", "list"]:
    existing = {existing_pr_url!r}
    if existing:
        print(existing)
    sys.exit(0)
if args[:2] == ["pr", "create"]:
    if {create_exit_code!r} != 0:
        sys.stderr.write("gh: simulated failure\\n")
        sys.exit({create_exit_code!r})
    print({created_pr_url!r})
    sys.exit(0)
sys.stderr.write(f"unexpected gh invocation: {{args}}\\n")
sys.exit(1)
""",
        )
        return log

    def add_copilot_stub(
        self,
        advance_main=False,
        skip_delete=False,
        empty_review=False,
        implement_message="feat: implement demo story\n\n- Implement the synthetic demo feature.\n- Retire the backlog story.",
    ):
        log = self.base / "copilot-calls.jsonl"
        self.write_exec(
            self.bin / "copilot",
            f"""#!/usr/bin/env python3
import json, os, pathlib, re, subprocess, sys

args = sys.argv[1:]
model = args[args.index("--model") + 1]
prompt = args[-1]
with open({str(log)!r}, "a", encoding="utf-8") as fh:
    fh.write(
        json.dumps(
            {{
                "model": model,
                "args": args,
                "cwd": os.getcwd(),
                "env": {{
                    k: os.environ.get(k)
                    for k in (
                        "COPILOT_ALLOW_ALL",
                        "GH_TOKEN",
                        "GITHUB_TOKEN",
                        "COPILOT_GITHUB_TOKEN",
                    )
                }},
            }}
        )
        + "\\n"
    )

def run_git(cmd, cwd=None):
    subprocess.run(["git", *cmd], cwd=cwd, check=True)

if prompt.startswith("Implement the backlog story"):
    pathlib.Path("feature.txt").write_text("implemented\\n", encoding="utf-8")
    if not {skip_delete!r}:
        pathlib.Path("docs/backlog/0099-demo-story.md").unlink()
    run_git(["add", "-A"])
    run_git(["commit", "-m", {implement_message!r}])
elif prompt.startswith("Review the changes"):
    match = re.search(r"plain text in (\\S+),", prompt)
    assert match, f"could not find feedback file in prompt: {{prompt}}"
    if not {empty_review!r}:
        pathlib.Path(match.group(1)).write_text("Looks good with one minor suggestion.\\n", encoding="utf-8")
elif prompt.startswith("Assess the code review feedback"):
    feature = pathlib.Path("feature.txt")
    feature.write_text(feature.read_text(encoding="utf-8") + "polished\\n", encoding="utf-8")
    run_git(["add", "feature.txt"])
    run_git(["commit", "-m", "refactor: address review feedback\\n\\nTighten implementation after review."])
    if {advance_main!r}:
        main_repo = {str(self.repo)!r}
        (pathlib.Path(main_repo) / "upstream.txt").write_text("main moved\\n", encoding="utf-8")
        run_git(["add", "upstream.txt"], cwd=main_repo)
        run_git(["commit", "-m", "chore: advance main"], cwd=main_repo)
        run_git(["push", "origin", "main"], cwd=main_repo)
elif prompt.startswith("Merge origin/main"):
    run_git(["merge", "--no-edit", "origin/main"])
else:
    sys.stderr.write(f"unexpected prompt: {{prompt}}\\n")
    sys.exit(1)
""",
        )
        return log

    def run_script(self, *args, cwd=None, script_path=None, env_override=None):
        env = dict(os.environ, PATH=str(self.bin), **GIT_ENV)
        if env_override:
            env.update(env_override)
        return subprocess.run(
            [str(script_path or (self.repo / "tools/implement-story")), *args],
            cwd=self.repo if cwd is None else cwd,
            env=env,
            capture_output=True,
            text=True,
        )

    def create_implemented_branch(
        self,
        create_worktree=True,
        delete_story=True,
        commit_message="feat: implement demo story\n\nManual implementation details.",
    ):
        wt_path = self.base / "writer-0099-demo-story"
        if create_worktree:
            self.git(
                ["worktree", "add", "--no-track", "-b", "0099-demo-story", str(wt_path), "origin/main"],
                cwd=self.repo,
            )
            work_dir = wt_path
        else:
            self.git(["checkout", "-b", "0099-demo-story", "origin/main"], cwd=self.repo)
            work_dir = self.repo

        (work_dir / "feature.txt").write_text("implemented manually\n", encoding="utf-8")
        if delete_story:
            (work_dir / "docs/backlog/0099-demo-story.md").unlink()
        self.git(["add", "-A"], cwd=work_dir)
        self.git(["commit", "-m", commit_message], cwd=work_dir)

        if not create_worktree:
            self.git(["checkout", "main"], cwd=self.repo)
        return wt_path

    def test_help_usage_and_prerequisites(self):
        self.add_copilot_stub()
        help_res = self.run_script("--help")
        self.assertEqual(help_res.returncode, 0, help_res.stderr)
        self.assertIn("Usage:", help_res.stdout)

        self.assertEqual(self.run_script().returncode, 2)
        self.assertEqual(self.run_script("--flag").returncode, 2)
        self.assertEqual(self.run_script("--skip-implement").returncode, 2)
        self.assertEqual(
            self.run_script("docs/backlog/0099-demo-story.md", "extra.md").returncode,
            2,
        )
        self.assertEqual(
            self.run_script("", "docs/backlog/0099-demo-story.md").returncode,
            2,
        )

        bad_branch = self.run_script("docs/backlog/bad..story.md")
        self.assertEqual(bad_branch.returncode, 2)
        self.assertIn("not a valid branch name", bad_branch.stderr)

        (self.bin / "gh").unlink()
        missing_gh = self.run_script("docs/backlog/0099-demo-story.md")
        self.assertEqual(missing_gh.returncode, 2)
        self.assertIn("gh", missing_gh.stderr)

        self.gh_log = self.add_gh_stub()
        (self.bin / "copilot").unlink()
        missing_copilot = self.run_script("docs/backlog/0099-demo-story.md")
        self.assertEqual(missing_copilot.returncode, 2)
        self.assertIn("copilot", missing_copilot.stderr)

        self.add_copilot_stub()
        (self.bin / "cargo").unlink()
        missing_cargo = self.run_script("docs/backlog/0099-demo-story.md")
        self.assertEqual(missing_cargo.returncode, 2)
        self.assertIn("cargo", missing_cargo.stderr)

    def test_rejects_missing_or_external_story(self):
        self.add_copilot_stub()
        missing = self.run_script("docs/backlog/0000-missing.md")
        self.assertEqual(missing.returncode, 1)
        self.assertIn("story not found on origin/main", missing.stderr)

        outside = self.base / "outside.md"
        outside.write_text("outside\n", encoding="utf-8")
        ext = self.run_script(str(outside))
        self.assertEqual(ext.returncode, 1)
        self.assertIn("outside the repository", ext.stderr)

    def test_full_workflow_uses_expected_models_service_manifest_and_pushes(self):
        copilot_log = self.add_copilot_stub(advance_main=True)
        res = self.run_script(
            "docs/backlog/0099-demo-story.md",
            env_override={
                "GH_TOKEN": "synthetic-repo-token",
                "GITHUB_TOKEN": "synthetic-github-token",
                "COPILOT_GITHUB_TOKEN": "synthetic-copilot-token",
            },
        )
        self.assertEqual(res.returncode, 0, res.stderr + res.stdout)

        wt_path = self.base / "writer-0099-demo-story"
        self.assertTrue(wt_path.is_dir())
        self.assertIn(
            f"Pushed 0099-demo-story from {wt_path}. Pull request: https://github.com/example/writer/pull/123",
            res.stdout,
        )

        calls = [
            json.loads(line)
            for line in copilot_log.read_text(encoding="utf-8").splitlines()
        ]
        self.assertEqual(
            [c["model"] for c in calls],
            ["gemini-4-neon", "claude-opus-5.5", "gemini-4-neon", "gemini-4-neon"],
        )
        for call in calls:
            self.assertEqual(call["env"]["COPILOT_ALLOW_ALL"], "true")
            self.assertIsNone(call["env"]["GH_TOKEN"])
            self.assertIsNone(call["env"]["GITHUB_TOKEN"])
            self.assertEqual(
                call["env"]["COPILOT_GITHUB_TOKEN"], "synthetic-copilot-token"
            )
        self.assertIn("--no-ask-user", calls[3]["args"])
        self.assertIn("--trust-folder", calls[3]["args"])
        self.assertIn("-p", calls[3]["args"])

        gh_calls = [
            json.loads(line)
            for line in self.gh_log.read_text(encoding="utf-8").splitlines()
        ]
        self.assertEqual(len(gh_calls), 2)
        self.assertEqual(gh_calls[0]["cwd"], str(wt_path))
        self.assertEqual(
            gh_calls[0]["args"],
            [
                "pr",
                "list",
                "--head",
                "0099-demo-story",
                "--base",
                "main",
                "--state",
                "open",
                "--json",
                "url",
                "--jq",
                ".[0].url // empty",
            ],
        )
        self.assertEqual(gh_calls[1]["cwd"], str(wt_path))
        self.assertEqual(
            gh_calls[1]["args"],
            [
                "pr",
                "create",
                "--base",
                "main",
                "--head",
                "0099-demo-story",
                "--title=feat: implement demo story",
                "--body=- Implement the synthetic demo feature.\n- Retire the backlog story.",
            ],
        )
        for gh_call in gh_calls:
            self.assertEqual(gh_call["env"]["GH_TOKEN"], "synthetic-repo-token")
            self.assertEqual(gh_call["env"]["GITHUB_TOKEN"], "synthetic-github-token")

        cargo_calls = self.cargo_log.read_text(encoding="utf-8").splitlines()
        expected_manifest = f"{wt_path}/service/Cargo.toml"
        self.assertEqual(
            cargo_calls,
            [
                f"{wt_path}|clean --manifest-path {expected_manifest}",
                f"{wt_path}|clean --manifest-path {expected_manifest}",
            ],
        )

        # Verify the branch was pushed to origin and includes the upstream main commit.
        remote_ref = self.git(
            ["ls-remote", "--heads", str(self.origin), "0099-demo-story"]
        ).stdout.strip()
        self.assertNotEqual(remote_ref, "")
        self.assertTrue((wt_path / "upstream.txt").is_file())

    def test_fails_when_story_not_deleted_or_review_empty(self):
        self.add_copilot_stub(skip_delete=True)
        res = self.run_script("docs/backlog/0099-demo-story.md")
        self.assertEqual(res.returncode, 1)
        self.assertIn("implementation did not delete docs/backlog/0099-demo-story.md", res.stderr)

        # Clean up worktree and branch before checking empty review failure.
        wt_path = self.base / "writer-0099-demo-story"
        self.git(["worktree", "remove", "--force", str(wt_path)], cwd=self.repo)
        self.git(["branch", "-D", "0099-demo-story"], cwd=self.repo)

        self.add_copilot_stub(empty_review=True)
        res2 = self.run_script("docs/backlog/0099-demo-story.md")
        self.assertEqual(res2.returncode, 1)
        self.assertIn("code review produced no feedback", res2.stderr)

    def test_skip_implement_reuses_existing_worktree_from_main_or_worktree(self):
        base_sha = self.git(["rev-parse", "origin/main"], cwd=self.repo).stdout.strip()
        wt_path = self.create_implemented_branch(create_worktree=True)
        copilot_log = self.add_copilot_stub(advance_main=True)

        # Invoke from inside the sibling worktree with the flag after the path.
        res = self.run_script(
            "docs/backlog/0099-demo-story.md",
            "--skip-implement",
            cwd=wt_path,
            script_path=wt_path / "tools/implement-story",
        )
        self.assertEqual(res.returncode, 0, res.stderr + res.stdout)
        self.assertIn(f"Using existing worktree {wt_path} on branch 0099-demo-story", res.stdout)
        self.assertIn(f"Pushed 0099-demo-story from {wt_path}", res.stdout)

        calls = [
            json.loads(line)
            for line in copilot_log.read_text(encoding="utf-8").splitlines()
        ]
        self.assertEqual(
            [c["model"] for c in calls],
            ["claude-opus-5.5", "gemini-4-neon", "gemini-4-neon"],
        )
        self.assertTrue(calls[0]["args"][-1].startswith("Review the changes"))
        self.assertIn(f"git show {base_sha}:docs/backlog/0099-demo-story.md", calls[0]["args"][-1])
        self.assertEqual(calls[0]["cwd"], str(wt_path))
        self.assertTrue((wt_path / "upstream.txt").is_file())

        remote_ref = self.git(
            ["ls-remote", "--heads", str(self.origin), "0099-demo-story"]
        ).stdout.strip()
        self.assertNotEqual(remote_ref, "")

        gh_calls = [
            json.loads(line)
            for line in self.gh_log.read_text(encoding="utf-8").splitlines()
        ]
        self.assertEqual(len(gh_calls), 2)
        self.assertEqual(
            gh_calls[1]["args"],
            [
                "pr",
                "create",
                "--base",
                "main",
                "--head",
                "0099-demo-story",
                "--title=feat: implement demo story",
                "--body=Manual implementation details.",
            ],
        )

    def test_skip_implement_creates_worktree_for_existing_branch_not_checked_out(self):
        wt_path = self.create_implemented_branch(create_worktree=False)
        copilot_log = self.add_copilot_stub(advance_main=False)

        res = self.run_script("--skip-implement", "docs/backlog/0099-demo-story.md")
        self.assertEqual(res.returncode, 0, res.stderr + res.stdout)
        self.assertTrue(wt_path.is_dir())
        self.assertIn(f"Creating worktree {wt_path} for existing branch 0099-demo-story", res.stdout)

        calls = [
            json.loads(line)
            for line in copilot_log.read_text(encoding="utf-8").splitlines()
        ]
        self.assertEqual([c["model"] for c in calls], ["claude-opus-5.5", "gemini-4-neon"])
        self.assertEqual(calls[0]["cwd"], str(wt_path))

    def test_skip_implement_validates_branch_and_worktree_preconditions(self):
        copilot_log = self.add_copilot_stub()

        missing_branch = self.run_script("--skip-implement", "docs/backlog/0099-demo-story.md")
        self.assertEqual(missing_branch.returncode, 1)
        self.assertIn("branch does not exist: 0099-demo-story", missing_branch.stderr)

        # Branch exists with no commits ahead of origin/main.
        self.git(["branch", "0099-demo-story", "origin/main"], cwd=self.repo)
        no_commits = self.run_script("--skip-implement", "docs/backlog/0099-demo-story.md")
        self.assertEqual(no_commits.returncode, 1)
        self.assertIn("has no commits ahead of origin/main", no_commits.stderr)
        self.git(["branch", "-D", "0099-demo-story"], cwd=self.repo)

        # Branch has a commit ahead of origin/main, but still contains the story document.
        self.create_implemented_branch(create_worktree=False, delete_story=False)
        still_present = self.run_script("--skip-implement", "docs/backlog/0099-demo-story.md")
        self.assertEqual(still_present.returncode, 1)
        self.assertIn("still contains docs/backlog/0099-demo-story.md", still_present.stderr)
        self.assertFalse((self.base / "writer-0099-demo-story").exists())
        self.git(["branch", "-D", "0099-demo-story"], cwd=self.repo)

        # Existing worktree with uncommitted changes (even before any commits) reports dirty first.
        wt_path = self.base / "writer-0099-demo-story"
        self.git(
            ["worktree", "add", "--no-track", "-b", "0099-demo-story", str(wt_path), "origin/main"],
            cwd=self.repo,
        )
        (wt_path / "dirty.txt").write_text("uncommitted\n", encoding="utf-8")
        dirty = self.run_script("--skip-implement", "docs/backlog/0099-demo-story.md")
        self.assertEqual(dirty.returncode, 1)
        self.assertIn("uncommitted changes", dirty.stderr)
        self.assertFalse(copilot_log.exists())
        self.assertFalse(self.cargo_log.exists())

    def test_pr_creation_handles_empty_body_existing_pr_and_gh_error(self):
        # Empty commit body passes --body= without prompting.
        self.add_copilot_stub(implement_message="feat: subject only")
        res = self.run_script("docs/backlog/0099-demo-story.md")
        self.assertEqual(res.returncode, 0, res.stderr + res.stdout)
        gh_calls = [
            json.loads(line)
            for line in self.gh_log.read_text(encoding="utf-8").splitlines()
        ]
        self.assertEqual(
            gh_calls[1]["args"],
            [
                "pr",
                "create",
                "--base",
                "main",
                "--head",
                "0099-demo-story",
                "--title=feat: subject only",
                "--body=",
            ],
        )

        # Re-running with --skip-implement when an open PR already exists skips gh pr create.
        self.gh_log.unlink()
        self.gh_log = self.add_gh_stub(
            existing_pr_url="https://github.com/example/writer/pull/77"
        )
        res_existing = self.run_script("--skip-implement", "docs/backlog/0099-demo-story.md")
        self.assertEqual(res_existing.returncode, 0, res_existing.stderr + res_existing.stdout)
        self.assertIn("Pull request already exists for 0099-demo-story", res_existing.stdout)
        self.assertIn("Pull request: https://github.com/example/writer/pull/77", res_existing.stdout)
        gh_calls_existing = [
            json.loads(line)
            for line in self.gh_log.read_text(encoding="utf-8").splitlines()
        ]
        self.assertEqual(len(gh_calls_existing), 1)
        self.assertEqual(gh_calls_existing[0]["args"][:2], ["pr", "list"])

        # A gh pr create failure (even with gh exit code 4) fails the script with exit code 1.
        self.gh_log.unlink()
        self.gh_log = self.add_gh_stub(create_exit_code=4)
        res_fail = self.run_script("--skip-implement", "docs/backlog/0099-demo-story.md")
        self.assertEqual(res_fail.returncode, 1)
        self.assertIn("could not create pull request for 0099-demo-story", res_fail.stderr)


if __name__ == "__main__":
    unittest.main()
