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
SYSTEM_TOOLS = ("bash", "dirname", "pwd", "env")


class CheckGateTest(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.root = Path(self._tmp.name) / "repo"
        self.bin = Path(self._tmp.name) / "bin"
        self.bin.mkdir()

        for name in SYSTEM_TOOLS:
            found = shutil.which(name)
            if found:
                (self.bin / name).symlink_to(found)
        (self.bin / "python3").symlink_to(sys.executable)

        for rel in (
            "tools/check",
            "tools/check_docs.py",
            "tools/check_service_crates.py",
            "tools/.npmrc",
            "tools/package.json",
            "tools/package-lock.json",
            ".markdownlint-cli2.jsonc",
        ):
            dest = self.root / rel
            dest.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(REPO_ROOT / rel, dest)

        self.write(
            "tools/tests/test_smoke.py",
            "import unittest\nclass Smoke(unittest.TestCase):\n    def test_ok(self): pass\n",
        )
        self.write(
            "README.md",
            "---\ntitle: Test\ndescription: Synthetic workspace\n---\n\n## Overview\n\nClean paragraph.\n",
        )
        self.write("proxy/tests/__init__.py", "")
        self.write(
            "proxy/tests/test_smoke.py",
            "import unittest\nclass Smoke(unittest.TestCase):\n    def test_ok(self): pass\n",
        )
        self.write("evals/tests/__init__.py", "")
        self.write(
            "evals/tests/test_smoke.py",
            "import unittest\nclass Smoke(unittest.TestCase):\n    def test_ok(self): pass\n",
        )
        self.write("service/Cargo.toml", '[workspace]\nmembers = ["crates/*"]\n')
        self.cargo_log = self.add_cargo_stub()
        self.write("webapp/.npmrc", "registry=https://packagefeedproxy.microsoft.io/npm/\n")
        self.write("webapp/package.json", '{"engines": {"node": "26.13.1"}}\n')
        self.write("webapp/package-lock.json", '{"name": "writer-webapp", "lockfileVersion": 3}\n')

    def tearDown(self):
        self._tmp.cleanup()

    def write(self, rel, text):
        path = self.root / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding="utf-8")
        return path

    def write_exec(self, path, body):
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(body, encoding="utf-8")
        path.chmod(path.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)

    def add_node_stub(self, version="26.13.1"):
        self.write_exec(self.bin / "node", f"#!/usr/bin/env bash\necho {version}\n")

    def add_npm_stub(self, lint_rc=0, lint_stderr="", npm_rc=0, fail_script="", fail_rc=1):
        log = self.root / "npm-calls.log"
        self.write_exec(
            self.bin / "npm",
            f"""#!/usr/bin/env python3
import os, pathlib, stat, sys
with open({str(log)!r}, "a", encoding="utf-8") as fh:
    fh.write(os.getcwd() + "|" + " ".join(sys.argv[1:]) + "\\n")
if sys.argv[1:3] == ["run", {fail_script!r}]:
    sys.stderr.write("npm run " + sys.argv[2] + " simulated failure\\n")
    sys.exit({fail_rc})
if sys.argv[1:2] == ["run"]:
    sys.exit(0)
if len(sys.argv) < 2 or sys.argv[1] != "ci":
    sys.stderr.write(f"expected 'npm ci' or 'npm run', got {{sys.argv[1:]}}\\n")
    sys.exit(1)
if {npm_rc} != 0:
    sys.stderr.write("npm ci simulated failure\\n")
    sys.exit({npm_rc})
bin_dir = pathlib.Path("node_modules/.bin")
bin_dir.mkdir(parents=True, exist_ok=True)
cli = bin_dir / "markdownlint-cli2"
cli.write_text(
    "#!/usr/bin/env python3\\nimport sys\\n"
    + (f"sys.stderr.write({lint_stderr!r} + '\\\\n')\\n" if {bool(lint_stderr)!r} else "")
    + f"sys.exit({lint_rc})\\n",
    encoding="utf-8",
)
cli.chmod(cli.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)
vite = bin_dir / "vite"
vite.write_text("#!/usr/bin/env bash\\nexit 0\\n", encoding="utf-8")
vite.chmod(vite.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)
""",
        )
        return log

    def default_cargo_metadata(self):
        service_root = (self.root / "service").resolve()
        kit_manifest = service_root / "crates" / "writer-kit" / "Cargo.toml"
        return {
            "workspace_root": str(service_root),
            "workspace_members": ["path+file:///writer-kit#0.1.0"],
            "packages": [
                {
                    "id": "path+file:///writer-kit#0.1.0",
                    "name": "writer-kit",
                    "manifest_path": str(kit_manifest),
                    "publish": [],
                    "metadata": {"writer": {"kind": "kit"}},
                    "targets": [{"name": "writer_kit", "kind": ["lib"]}],
                    "dependencies": [],
                }
            ],
        }

    def add_cargo_stub(self, fail_subcommand="", metadata_payload=None):
        log = self.root / "cargo-calls.log"
        payload_json = json.dumps(
            self.default_cargo_metadata() if metadata_payload is None else metadata_payload
        )
        self.write_exec(
            self.bin / "cargo",
            f"""#!/usr/bin/env python3
import os, sys
with open({str(log)!r}, "a", encoding="utf-8") as fh:
    fh.write(f"{{os.getcwd()}}|{{os.environ.get('UPDATE_OPENAPI', '<unset>')}}|{{' '.join(sys.argv[1:])}}\\n")
if sys.argv[1:2] == [{fail_subcommand!r}]:
    sys.stderr.write("cargo " + sys.argv[1] + " simulated failure\\n")
    sys.exit(101)
if sys.argv[1:2] == ["metadata"]:
    sys.stdout.write({payload_json!r})
""",
        )
        return log

    def run_check(self, *args, **extra_env):
        env = dict(os.environ, PATH=str(self.bin))
        env.pop("CI", None)
        env.update(extra_env)
        return subprocess.run(
            [str(self.root / "tools/check"), *args],
            cwd=self.root,
            env=env,
            capture_output=True,
            text=True,
        )

    def npm_calls(self, log, folder):
        prefix = str((self.root / folder).resolve()) + "|"
        return [line[len(prefix) :] for line in log.read_text(encoding="utf-8").splitlines() if line.startswith(prefix)]

    def test_missing_node_exits_2_and_names_pinned_version(self):
        res = self.run_check()
        self.assertEqual(res.returncode, 2)
        self.assertIn("Node.js 26.13.1 (node), the version webapp/package.json engines.node pins", res.stderr)
        self.assertIn("found none", res.stderr)
        self.assertEqual(res.stdout, "")

    def test_node_other_than_webapp_pin_exits_2_and_names_both_versions(self):
        self.add_node_stub("26.12.0")
        self.add_npm_stub()
        res = self.run_check()
        self.assertEqual(res.returncode, 2)
        self.assertIn("Node.js 26.13.1", res.stderr)
        self.assertIn("found 26.12.0", res.stderr)

    def test_missing_webapp_node_pin_exits_2(self):
        self.add_node_stub()
        self.add_npm_stub()
        (self.root / "webapp/package.json").unlink()
        res = self.run_check()
        self.assertEqual(res.returncode, 2)
        self.assertIn("webapp/package.json must pin the Node.js version in engines.node", res.stderr)

    def test_missing_npm_exits_2_and_names_prerequisite(self):
        self.add_node_stub()
        res = self.run_check()
        self.assertEqual(res.returncode, 2)
        self.assertIn("npm must be on PATH", res.stderr)

    def test_npm_ci_runs_in_tools_when_needed_and_skips_when_stamp_matches(self):
        self.add_node_stub()
        log = self.add_npm_stub()

        first = self.run_check()
        self.assertEqual(first.returncode, 0, first.stderr)
        self.assertEqual(self.npm_calls(log, "tools"), ["ci --include=dev --no-audit --no-fund"])

        second = self.run_check()
        self.assertEqual(second.returncode, 0, second.stderr)
        self.assertEqual(len(self.npm_calls(log, "tools")), 1)

        lock_path = self.root / "tools/package-lock.json"
        lock_path.write_text(lock_path.read_text(encoding="utf-8") + "\n", encoding="utf-8")
        third = self.run_check()
        self.assertEqual(third.returncode, 0, third.stderr)
        self.assertEqual(len(self.npm_calls(log, "tools")), 2)

    def test_failed_npm_ci_fails_docs_without_writing_stamp_and_stops_webapp(self):
        self.add_node_stub()
        log = self.add_npm_stub(npm_rc=1)
        res = self.run_check()
        self.assertEqual(res.returncode, 1)
        self.assertFalse((self.root / "tools/node_modules/.lock-stamp").exists())
        self.assertFalse((self.root / "webapp/node_modules/.lock-stamp").exists())
        self.assertIn("FAILED phases: docs webapp\n", res.stderr)
        self.assertEqual(
            self.npm_calls(log, "webapp"),
            ["ci --include=dev --no-audit --no-fund", "run e2e:browsers", "run e2e"],
        )

    def test_npm_ci_runs_in_webapp_when_needed_and_skips_when_stamp_matches(self):
        self.add_node_stub()
        log = self.add_npm_stub()

        first = self.run_check()
        self.assertEqual(first.returncode, 0, first.stderr)
        ci_calls = lambda: [c for c in self.npm_calls(log, "webapp") if c.startswith("ci ")]
        self.assertEqual(ci_calls(), ["ci --include=dev --no-audit --no-fund"])

        # Re-running with unchanged lockfile and platform skips npm ci.
        second = self.run_check()
        self.assertEqual(second.returncode, 0, second.stderr)
        self.assertEqual(len(ci_calls()), 1)

        # Changing the lockfile invalidates the stamp and re-runs npm ci.
        lock_path = self.root / "webapp/package-lock.json"
        lock_path.write_text(lock_path.read_text(encoding="utf-8") + "\n", encoding="utf-8")
        third = self.run_check()
        self.assertEqual(third.returncode, 0, third.stderr)
        self.assertEqual(len(ci_calls()), 2)

        # A stamp recorded on another OS/arch forces a fresh install.
        (self.root / "webapp/node_modules/.lock-stamp").write_text("other-platform-stamp\n", encoding="utf-8")
        fourth = self.run_check()
        self.assertEqual(fourth.returncode, 0, fourth.stderr)
        self.assertEqual(len(ci_calls()), 3)

    def test_ci_always_runs_npm_ci_even_when_stamps_match(self):
        self.add_node_stub()
        log = self.add_npm_stub()

        first = self.run_check()
        self.assertEqual(first.returncode, 0, first.stderr)
        self.assertEqual(
            [c for c in self.npm_calls(log, "tools") if c.startswith("ci ")],
            ["ci --include=dev --no-audit --no-fund"],
        )
        self.assertEqual(
            [c for c in self.npm_calls(log, "webapp") if c.startswith("ci ")],
            ["ci --include=dev --no-audit --no-fund"],
        )

        # In CI, both tools/ and webapp/ run a clean npm ci despite matching stamps.
        ci_run = self.run_check(CI="true")
        self.assertEqual(ci_run.returncode, 0, ci_run.stderr)
        self.assertEqual(len([c for c in self.npm_calls(log, "tools") if c.startswith("ci ")]), 2)
        self.assertEqual(len([c for c in self.npm_calls(log, "webapp") if c.startswith("ci ")]), 2)

    def test_markdownlint_failure_fails_docs_phase_with_exit_1(self):
        self.add_node_stub()
        self.add_npm_stub(lint_rc=1, lint_stderr="README.md:7:18 error MD009/no-trailing-spaces")
        res = self.run_check()
        self.assertEqual(res.returncode, 1)
        self.assertIn("README.md:7:18", res.stderr)
        self.assertIn("FAILED phases: docs", res.stderr)

    def test_missing_cargo_exits_2_and_names_prerequisite(self):
        self.add_node_stub()
        self.add_npm_stub()
        (self.bin / "cargo").unlink()
        res = self.run_check()
        self.assertEqual(res.returncode, 2)
        self.assertIn("cargo (installed with rustup) must be on PATH", res.stderr)
        self.assertEqual(res.stdout, "")

    def test_service_phase_checks_workspace_in_service_without_update_openapi(self):
        self.add_node_stub()
        self.add_npm_stub()
        res = self.run_check(UPDATE_OPENAPI="1")
        self.assertEqual(res.returncode, 0, res.stderr)
        self.assertIn("<== service: passed", res.stdout)
        repo = str(self.root.resolve())
        service = str((self.root / "service").resolve())
        self.assertEqual(
            self.cargo_log.read_text(encoding="utf-8").splitlines(),
            [
                f"{repo}|<unset>|metadata --no-deps --format-version 1 --manifest-path service/Cargo.toml",
                f"{service}|<unset>|fmt --all --check",
                f"{service}|<unset>|clippy --workspace --all-targets --locked -- -D warnings",
                f"{service}|<unset>|build --workspace --all-targets --locked",
                f"{service}|<unset>|test --workspace --locked",
            ],
        )

    def test_crate_layering_violation_fails_service_phase_with_exit_1_and_runs_the_rest(self):
        self.add_node_stub()
        self.add_npm_stub()
        bad_metadata = self.default_cargo_metadata()
        bad_metadata["packages"][0]["metadata"] = {}
        self.add_cargo_stub(metadata_payload=bad_metadata)
        res = self.run_check("--phase", "service")
        self.assertEqual(res.returncode, 1)
        self.assertIn("writer-kit", res.stderr)
        self.assertIn("[package.metadata.writer].kind", res.stderr)
        self.assertIn("FAILED phases: service", res.stderr)
        self.assertEqual(len(self.cargo_log.read_text(encoding="utf-8").splitlines()), 5)

    def test_failing_cargo_step_fails_service_phase_with_exit_1_and_runs_the_rest(self):
        self.add_node_stub()
        self.add_npm_stub()
        self.add_cargo_stub(fail_subcommand="fmt")
        res = self.run_check()
        self.assertEqual(res.returncode, 1)
        self.assertIn("cargo fmt simulated failure", res.stderr)
        self.assertIn("FAILED phases: service", res.stderr)
        self.assertEqual(len(self.cargo_log.read_text(encoding="utf-8").splitlines()), 5)

    def test_proxy_phase_runs_offline_tests_after_service_and_fails_with_exit_1(self):
        self.add_node_stub()
        self.add_npm_stub()
        res = self.run_check()
        self.assertEqual(res.returncode, 0, res.stderr)
        self.assertLess(res.stdout.index("<== service: passed"), res.stdout.index("<== proxy: passed"))
        self.assertLess(res.stdout.index("<== proxy: passed"), res.stdout.index("<== evals: passed"))
        self.write(
            "proxy/tests/test_smoke.py",
            "import unittest\nclass Smoke(unittest.TestCase):\n    def test_bad(self): self.fail('broken proxy core')\n",
        )
        res = self.run_check()
        self.assertEqual(res.returncode, 1)
        self.assertIn("broken proxy core", res.stderr)
        self.assertIn("FAILED phases: proxy", res.stderr)

    def test_evals_phase_runs_harness_tests_after_service_and_fails_with_exit_1(self):
        self.add_node_stub()
        self.add_npm_stub()
        res = self.run_check()
        self.assertEqual(res.returncode, 0, res.stderr)
        self.assertLess(res.stdout.index("<== service: passed"), res.stdout.index("<== evals: passed"))
        self.assertLess(res.stdout.index("<== evals: passed"), res.stdout.index("<== webapp: passed"))
        self.write(
            "evals/tests/test_smoke.py",
            "import unittest\nclass Smoke(unittest.TestCase):\n    def test_bad(self): self.fail('broken harness')\n",
        )
        res = self.run_check()
        self.assertEqual(res.returncode, 1)
        self.assertIn("broken harness", res.stderr)
        self.assertIn("FAILED phases: evals", res.stderr)

    def test_webapp_phase_installs_then_runs_every_check_in_webapp_after_service(self):
        self.add_node_stub()
        log = self.add_npm_stub()
        res = self.run_check()
        self.assertEqual(res.returncode, 0, res.stderr)
        self.assertLess(res.stdout.index("<== service: passed"), res.stdout.index("<== webapp: passed"))
        self.assertEqual(
            self.npm_calls(log, "webapp"),
            [
                "ci --include=dev --no-audit --no-fund",
                "run api:check",
                "run format:check",
                "run lint",
                "run typecheck",
                "run test",
                "run build",
                "run budget",
                "run e2e:browsers",
                "run e2e",
            ],
        )
        self.assertLess(res.stdout.index("<== webapp: passed"), res.stdout.index("<== browser: passed"))

    def test_stale_client_fails_webapp_phase_with_exit_1_and_runs_the_rest(self):
        self.add_node_stub()
        log = self.add_npm_stub(fail_script="api:check")
        res = self.run_check()
        self.assertEqual(res.returncode, 1)
        self.assertIn("npm run api:check simulated failure", res.stderr)
        self.assertIn("FAILED phases: webapp", res.stderr)
        self.assertEqual(len(self.npm_calls(log, "webapp")), 10)

    def test_browsers_that_cannot_launch_exit_2_without_running_browser_tests(self):
        self.add_node_stub()
        log = self.add_npm_stub(fail_script="e2e:browsers", fail_rc=2)
        res = self.run_check()
        self.assertEqual(res.returncode, 2)
        self.assertIn("<== browser: PREREQUISITE MISSING", res.stderr)
        self.assertIn("check: prerequisite missing in phases: browser", res.stderr)
        self.assertNotIn("FAILED phases", res.stderr)
        self.assertEqual(self.npm_calls(log, "webapp")[-1], "run e2e:browsers")

    def test_failing_browser_test_fails_browser_phase_with_exit_1(self):
        self.add_node_stub()
        self.add_npm_stub(fail_script="e2e")
        res = self.run_check()
        self.assertEqual(res.returncode, 1)
        self.assertIn("npm run e2e simulated failure", res.stderr)
        self.assertIn("FAILED phases: browser", res.stderr)

    def test_failed_phase_with_missing_prerequisite_exits_1_and_reports_both(self):
        self.add_node_stub()
        self.add_npm_stub(fail_script="e2e:browsers", fail_rc=2)
        self.add_cargo_stub(fail_subcommand="fmt")
        res = self.run_check()
        self.assertEqual(res.returncode, 1)
        self.assertIn("FAILED phases: service", res.stderr)
        self.assertIn("prerequisite missing in phases: browser", res.stderr)

    def test_skip_browser_runs_all_core_phases_in_order_and_skips_browser(self):
        self.add_node_stub()
        log = self.add_npm_stub()
        res = self.run_check("--skip", "browser")
        self.assertEqual(res.returncode, 0, res.stderr)
        for phase in ("tools", "docs", "service", "proxy", "evals", "webapp"):
            self.assertIn(f"<== {phase}: passed", res.stdout)
        self.assertNotIn("==> browser", res.stdout)
        self.assertIn("check: selected phases passed (tools docs service proxy evals webapp)", res.stdout)
        self.assertEqual(
            self.npm_calls(log, "webapp"),
            [
                "ci --include=dev --no-audit --no-fund",
                "run api:check",
                "run format:check",
                "run lint",
                "run typecheck",
                "run test",
                "run build",
                "run budget",
            ],
        )

    def test_phase_browser_standalone_installs_webapp_and_runs_only_browser(self):
        self.add_node_stub()
        log = self.add_npm_stub()
        res = self.run_check("--phase", "browser")
        self.assertEqual(res.returncode, 0, res.stderr)
        self.assertIn("==> browser", res.stdout)
        self.assertIn("<== browser: passed", res.stdout)
        self.assertNotIn("==> webapp", res.stdout)
        self.assertNotIn("==> service", res.stdout)
        self.assertEqual(
            self.npm_calls(log, "webapp"),
            [
                "ci --include=dev --no-audit --no-fund",
                "run e2e:browsers",
                "run e2e",
            ],
        )

    def test_phase_browser_with_prebuilt_server_bin_does_not_require_cargo(self):
        self.add_node_stub()
        self.add_npm_stub()
        (self.bin / "cargo").unlink()
        res = self.run_check("--phase=browser", WRITER_E2E_SERVER_BIN="/tmp/writer-server")
        self.assertEqual(res.returncode, 0, res.stderr)
        self.assertIn("<== browser: passed", res.stdout)

    def test_phase_selection_preserves_canonical_order_and_deduplicates(self):
        self.add_node_stub()
        self.add_npm_stub()
        res = self.run_check("--phase", "evals,tools", "--phase=proxy,tools", "--skip=proxy")
        self.assertEqual(res.returncode, 0, res.stderr)
        self.assertLess(res.stdout.index("==> tools"), res.stdout.index("==> evals"))
        self.assertEqual(res.stdout.count("==> tools"), 1)
        self.assertNotIn("==> proxy", res.stdout)
        self.assertNotIn("==> docs", res.stdout)

    def test_python_only_phases_do_not_require_node_or_cargo(self):
        (self.bin / "cargo").unlink()
        res = self.run_check("--phase", "tools,proxy,evals")
        self.assertEqual(res.returncode, 0, res.stderr)
        for phase in ("tools", "proxy", "evals"):
            self.assertIn(f"<== {phase}: passed", res.stdout)

    def test_help_exits_0_and_lists_phase_options(self):
        res = self.run_check("--help")
        self.assertEqual(res.returncode, 0, res.stderr)
        self.assertIn("--phase", res.stdout)
        self.assertIn("--skip", res.stdout)
        self.assertIn("WRITER_E2E_TARGETS", res.stdout)
        self.assertIn("WRITER_E2E_SERVER_BIN", res.stdout)

    def test_phase_and_skip_usage_errors_exit_2(self):
        self.add_node_stub()
        self.add_npm_stub()
        cases = [
            ("--unknown", "unknown argument: --unknown"),
            ("tools", "unknown argument: tools"),
            ("--phase", "--phase requires an argument"),
            ("--skip", "--skip requires an argument"),
            ("--phase=", "--phase requires a non-empty phase name"),
            ("--skip=", "--skip requires a non-empty phase name"),
            ("--phase", "tools,,docs", "empty phase name"),
            ("--phase", ",tools", "empty phase name"),
            ("--phase", "tools,", "empty phase name"),
            ("--skip", "browser,", "empty phase name"),
            ("--phase", "bogus", "unknown phase 'bogus'"),
            ("--skip", "bogus", "unknown phase 'bogus'"),
            ("--phase", "browser", "--skip", "browser", "no phases selected"),
        ]
        for case in cases:
            *args, expected = case
            with self.subTest(args=args):
                res = self.run_check(*args)
                self.assertEqual(res.returncode, 2)
                self.assertIn(expected, res.stderr)
                self.assertIn("Usage: tools/check", res.stderr)


if __name__ == "__main__":
    unittest.main()
