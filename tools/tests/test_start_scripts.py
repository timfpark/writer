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
SYSTEM_TOOLS = ("bash", "cat", "dirname", "pwd", "env")


class StartScriptsTest(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.root = Path(self._tmp.name).resolve() / "repo"
        self.bin = Path(self._tmp.name).resolve() / "bin"
        self.home = Path(self._tmp.name).resolve() / "home"
        self.bin.mkdir()

        for name in SYSTEM_TOOLS:
            found = shutil.which(name)
            if found:
                (self.bin / name).symlink_to(found)
        (self.bin / "python3").symlink_to(sys.executable)

        (self.root / "tools").mkdir(parents=True)
        for script in ("start-server", "start-webapp"):
            shutil.copy2(REPO_ROOT / "tools" / script, self.root / "tools" / script)

        (self.root / "service").mkdir()
        (self.root / "service/Cargo.toml").write_text("[workspace]\n", encoding="utf-8")
        (self.root / "webapp").mkdir()
        (self.root / "webapp/package.json").write_text(
            json.dumps({"engines": {"node": "26.13.1"}}) + "\n",
            encoding="utf-8",
        )

    def tearDown(self):
        self._tmp.cleanup()

    def write_exec(self, path, body):
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(body, encoding="utf-8")
        path.chmod(path.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)

    def add_cargo_stub(self, exit_code=0):
        log = self.root / "cargo-calls.jsonl"
        self.write_exec(
            self.bin / "cargo",
            f"""#!/usr/bin/env python3
import json, os, sys
entry = {{
    "cwd": os.getcwd(),
    "args": sys.argv[1:],
    "WRITER_PORT": os.environ.get("WRITER_PORT"),
    "WRITER_STORAGE": os.environ.get("WRITER_STORAGE"),
    "WRITER_DATA_DIR": os.environ.get("WRITER_DATA_DIR"),
    "WRITER_PAIR_WRITER": os.environ.get("WRITER_PAIR_WRITER"),
    "WRITER_PROXY_URL": os.environ.get("WRITER_PROXY_URL"),
    "WRITER_PROXY_API_KEY": os.environ.get("WRITER_PROXY_API_KEY"),
    "LITELLM_MASTER_KEY": os.environ.get("LITELLM_MASTER_KEY"),
    "AZURE_SUBSCRIPTION_ID": os.environ.get("AZURE_SUBSCRIPTION_ID"),
}}
with open({str(log)!r}, "a", encoding="utf-8") as fh:
    fh.write(json.dumps(entry) + "\\n")
sys.exit({exit_code})
""",
        )
        return log

    def add_node_stub(self, version="26.13.1"):
        self.write_exec(
            self.bin / "node",
            f"""#!/usr/bin/env python3
import json, pathlib, sys
if sys.argv[1:2] == ["-p"]:
    print({version!r})
    sys.exit(0)
if sys.argv[1:2] == ["-e"] and len(sys.argv) >= 4:
    data = json.loads(pathlib.Path(sys.argv[3]).read_text(encoding="utf-8"))
    pin = (data.get("engines") or {{}}).get("node")
    if not isinstance(pin, str) or not pin:
        sys.exit(1)
    sys.stdout.write(pin)
    sys.exit(0)
sys.exit(1)
""",
        )

    def add_npm_stub(self, ci_rc=0, dev_rc=0):
        log = self.root / "npm-calls.jsonl"
        self.write_exec(
            self.bin / "npm",
            f"""#!/usr/bin/env python3
import json, os, sys
entry = {{
    "cwd": os.getcwd(),
    "args": sys.argv[1:],
    "WRITER_SERVICE_PORT": os.environ.get("WRITER_SERVICE_PORT"),
}}
with open({str(log)!r}, "a", encoding="utf-8") as fh:
    fh.write(json.dumps(entry) + "\\n")
if sys.argv[1:2] == ["ci"]:
    sys.exit({ci_rc})
if sys.argv[1:3] == ["run", "dev"]:
    sys.exit({dev_rc})
sys.stderr.write(f"unexpected npm invocation: {{sys.argv[1:]}}\\n")
sys.exit(1)
""",
        )
        return log

    def run_script(self, name, *args, cwd=None, env_override=None):
        env = {"PATH": str(self.bin), "HOME": str(self.home)}
        if env_override:
            for key, value in env_override.items():
                if value is None:
                    env.pop(key, None)
                else:
                    env[key] = value
        return subprocess.run(
            [str(self.root / "tools" / name), *args],
            cwd=cwd or self.root,
            env=env,
            capture_output=True,
            text=True,
        )

    def read_jsonl(self, path):
        return [json.loads(line) for line in path.read_text(encoding="utf-8").splitlines()]

    def test_start_server_help_usage_and_port_validation(self):
        self.add_cargo_stub()

        help_res = self.run_script("start-server", "--help", env_override={"HOME": None})
        self.assertEqual(help_res.returncode, 0, help_res.stderr)
        self.assertIn("Usage:", help_res.stdout)
        self.assertIn("WRITER_STORAGE", help_res.stdout)
        self.assertIn("$HOME/Library/Application Support/Writer-sqlite", help_res.stdout)

        bad_arg = self.run_script("start-server", "--bogus")
        self.assertEqual(bad_arg.returncode, 2)
        self.assertIn("unexpected argument: --bogus", bad_arg.stderr)

        missing_val = self.run_script("start-server", "--port")
        self.assertEqual(missing_val.returncode, 2)
        self.assertIn("missing value for --port", missing_val.stderr)

        for bad in ("0", "65536", "abc", "", "99999999999999999999"):
            flag_res = self.run_script("start-server", f"--port={bad}")
            self.assertEqual(flag_res.returncode, 2, bad)
            self.assertIn("invalid --port", flag_res.stderr)

            env_res = self.run_script("start-server", env_override={"WRITER_PORT": bad})
            self.assertEqual(env_res.returncode, 2, bad)
            self.assertIn("invalid WRITER_PORT", env_res.stderr)

    def test_start_server_prerequisites_and_manifest_checks(self):
        missing_cargo = self.run_script("start-server")
        self.assertEqual(missing_cargo.returncode, 2)
        self.assertIn("cargo", missing_cargo.stderr)

        self.add_cargo_stub()
        missing_home = self.run_script("start-server", env_override={"HOME": None})
        self.assertEqual(missing_home.returncode, 2)
        self.assertIn("HOME", missing_home.stderr)

        (self.root / "service/Cargo.toml").unlink()
        missing_manifest = self.run_script("start-server")
        self.assertEqual(missing_manifest.returncode, 1)
        self.assertIn("Cargo.toml", missing_manifest.stderr)

    def test_start_server_defaults_and_port_overrides(self):
        cargo_log = self.add_cargo_stub()
        expected_service = str((self.root / "service").resolve())
        default_data_dir = f"{self.home}/Library/Application Support/Writer-sqlite"

        res_default = self.run_script(
            "start-server",
            cwd=self.root / "tools",
            env_override={"WRITER_PAIR_WRITER": "scripted"},
        )
        self.assertEqual(res_default.returncode, 0, res_default.stderr)

        res_env = self.run_script(
            "start-server",
            env_override={
                "WRITER_PORT": "9000",
                "WRITER_STORAGE": "filesystem",
                "WRITER_DATA_DIR": "/tmp/custom-writer",
                "HOME": None,
            },
        )
        self.assertEqual(res_env.returncode, 0, res_env.stderr)

        res_flag = self.run_script(
            "start-server",
            "--port",
            "9001",
            env_override={"WRITER_PORT": "invalid", "WRITER_STORAGE": ""},
        )
        self.assertEqual(res_flag.returncode, 0, res_flag.stderr)

        res_short = self.run_script("start-server", "-p", "09002")
        self.assertEqual(res_short.returncode, 0, res_short.stderr)

        calls = self.read_jsonl(cargo_log)
        self.assertEqual(
            calls,
            [
                {
                    "cwd": expected_service,
                    "args": ["run", "-p", "writer-server", "--release"],
                    "WRITER_PORT": "8889",
                    "WRITER_STORAGE": "sqlite",
                    "WRITER_DATA_DIR": default_data_dir,
                    "WRITER_PAIR_WRITER": "scripted",
                    "WRITER_PROXY_URL": None,
                    "WRITER_PROXY_API_KEY": None,
                    "LITELLM_MASTER_KEY": None,
                    "AZURE_SUBSCRIPTION_ID": None,
                },
                {
                    "cwd": expected_service,
                    "args": ["run", "-p", "writer-server", "--release"],
                    "WRITER_PORT": "9000",
                    "WRITER_STORAGE": "filesystem",
                    "WRITER_DATA_DIR": "/tmp/custom-writer",
                    "WRITER_PAIR_WRITER": None,
                    "WRITER_PROXY_URL": None,
                    "WRITER_PROXY_API_KEY": None,
                    "LITELLM_MASTER_KEY": None,
                    "AZURE_SUBSCRIPTION_ID": None,
                },
                {
                    "cwd": expected_service,
                    "args": ["run", "-p", "writer-server", "--release"],
                    "WRITER_PORT": "9001",
                    "WRITER_STORAGE": "sqlite",
                    "WRITER_DATA_DIR": default_data_dir,
                    "WRITER_PAIR_WRITER": None,
                    "WRITER_PROXY_URL": None,
                    "WRITER_PROXY_API_KEY": None,
                    "LITELLM_MASTER_KEY": None,
                    "AZURE_SUBSCRIPTION_ID": None,
                },
                {
                    "cwd": expected_service,
                    "args": ["run", "-p", "writer-server", "--release"],
                    "WRITER_PORT": "9002",
                    "WRITER_STORAGE": "sqlite",
                    "WRITER_DATA_DIR": default_data_dir,
                    "WRITER_PAIR_WRITER": None,
                    "WRITER_PROXY_URL": None,
                    "WRITER_PROXY_API_KEY": None,
                    "LITELLM_MASTER_KEY": None,
                    "AZURE_SUBSCRIPTION_ID": None,
                },
            ],
        )

    def test_start_server_proxy_env_autoload_overrides_and_errors(self):
        cargo_log = self.add_cargo_stub()
        proxy_env = self.root / ".local/proxy/.env"
        proxy_env.parent.mkdir(parents=True)

        # Placeholder key is ignored without exporting partial proxy config.
        proxy_env.write_text(
            "LITELLM_MASTER_KEY=sk-writer-replace-with-local-random-key\n",
            encoding="utf-8",
        )
        res_placeholder = self.run_script("start-server")
        self.assertEqual(res_placeholder.returncode, 0, res_placeholder.stderr)

        # Real key auto-loads URL (with default port 4100) and API key without leaking other vars.
        proxy_env.write_text(
            "LITELLM_MASTER_KEY='sk-writer-test-key'\n"
            "AZURE_SUBSCRIPTION_ID=00000000-0000-0000-0000-000000000000\n",
            encoding="utf-8",
        )
        res_auto = self.run_script("start-server")
        self.assertEqual(res_auto.returncode, 0, res_auto.stderr)

        # Explicit WRITER_PROXY_URL keeps the override and still loads WRITER_PROXY_API_KEY.
        res_url_override = self.run_script(
            "start-server",
            env_override={"WRITER_PROXY_URL": "http://host.docker.internal:4100"},
        )
        self.assertEqual(res_url_override.returncode, 0, res_url_override.stderr)

        # Explicit empty WRITER_PROXY_URL or WRITER_PROXY_ENV_FILE disables auto-loading.
        res_disable_url = self.run_script(
            "start-server",
            env_override={"WRITER_PROXY_URL": ""},
        )
        self.assertEqual(res_disable_url.returncode, 0, res_disable_url.stderr)

        res_disable_file = self.run_script(
            "start-server",
            env_override={"WRITER_PROXY_ENV_FILE": ""},
        )
        self.assertEqual(res_disable_file.returncode, 0, res_disable_file.stderr)

        # Custom WRITER_PROXY_ENV_FILE with custom WRITER_PROXY_PORT.
        custom_env = self.root / "interactive.env"
        custom_env.write_text(
            "LITELLM_MASTER_KEY=sk-writer-custom\nWRITER_PROXY_PORT=4199\n",
            encoding="utf-8",
        )
        res_custom = self.run_script(
            "start-server",
            env_override={"WRITER_PROXY_ENV_FILE": "interactive.env"},
        )
        self.assertEqual(res_custom.returncode, 0, res_custom.stderr)

        calls = self.read_jsonl(cargo_log)
        self.assertEqual(
            [
                (
                    c["WRITER_PROXY_URL"],
                    c["WRITER_PROXY_API_KEY"],
                    c["LITELLM_MASTER_KEY"],
                    c["AZURE_SUBSCRIPTION_ID"],
                )
                for c in calls
            ],
            [
                (None, None, None, None),
                ("http://127.0.0.1:4100", "sk-writer-test-key", None, None),
                ("http://host.docker.internal:4100", "sk-writer-test-key", None, None),
                ("", None, None, None),
                (None, None, None, None),
                ("http://127.0.0.1:4199", "sk-writer-custom", None, None),
            ],
        )

        # Explicit missing WRITER_PROXY_ENV_FILE exits 2 naming the file.
        res_missing = self.run_script(
            "start-server",
            env_override={"WRITER_PROXY_ENV_FILE": str(self.root / "missing.env")},
        )
        self.assertEqual(res_missing.returncode, 2)
        self.assertIn("missing.env", res_missing.stderr)

        # Invalid WRITER_PROXY_PORT in proxy env exits 2 naming the setting.
        proxy_env.write_text(
            "LITELLM_MASTER_KEY=sk-writer-test-key\nWRITER_PROXY_PORT=99999\n",
            encoding="utf-8",
        )
        res_bad_port = self.run_script("start-server")
        self.assertEqual(res_bad_port.returncode, 2)
        self.assertIn("WRITER_PROXY_PORT", res_bad_port.stderr)

    def test_start_webapp_help_usage_and_port_validation(self):
        self.add_node_stub()
        self.add_npm_stub()

        help_res = self.run_script("start-webapp", "--help")
        self.assertEqual(help_res.returncode, 0, help_res.stderr)
        self.assertIn("Usage:", help_res.stdout)

        bad_arg = self.run_script("start-webapp", "extra")
        self.assertEqual(bad_arg.returncode, 2)
        self.assertIn("unexpected argument: extra", bad_arg.stderr)

        for flag in ("-p", "--port", "-s", "--service-port"):
            missing = self.run_script("start-webapp", flag)
            self.assertEqual(missing.returncode, 2, flag)
            self.assertIn(f"missing value for {flag}", missing.stderr)

        for bad in ("0", "65536", "notaport", ""):
            res1 = self.run_script("start-webapp", f"--port={bad}")
            self.assertEqual(res1.returncode, 2, bad)
            self.assertIn("invalid --port", res1.stderr)

            res2 = self.run_script("start-webapp", env_override={"WRITER_WEBAPP_PORT": bad})
            self.assertEqual(res2.returncode, 2, bad)
            self.assertIn("invalid WRITER_WEBAPP_PORT", res2.stderr)

            res3 = self.run_script("start-webapp", f"--service-port={bad}")
            self.assertEqual(res3.returncode, 2, bad)
            self.assertIn("invalid --service-port", res3.stderr)

            res4 = self.run_script("start-webapp", env_override={"WRITER_SERVICE_PORT": bad})
            self.assertEqual(res4.returncode, 2, bad)
            self.assertIn("invalid WRITER_SERVICE_PORT", res4.stderr)

    def test_start_webapp_prerequisites_and_node_version_check(self):
        missing_node = self.run_script("start-webapp")
        self.assertEqual(missing_node.returncode, 2)
        self.assertIn("node must be on PATH", missing_node.stderr)

        self.add_node_stub()
        missing_npm = self.run_script("start-webapp")
        self.assertEqual(missing_npm.returncode, 2)
        self.assertIn("npm must be on PATH", missing_npm.stderr)

        self.add_npm_stub()
        self.add_node_stub("24.0.0")
        wrong_node = self.run_script("start-webapp")
        self.assertEqual(wrong_node.returncode, 2)
        self.assertIn("Node.js 26.13.1", wrong_node.stderr)
        self.assertIn("found 24.0.0", wrong_node.stderr)

        self.add_node_stub("26.13.1")
        (self.root / "webapp/package.json").write_text("{}\n", encoding="utf-8")
        missing_pin = self.run_script("start-webapp")
        self.assertEqual(missing_pin.returncode, 2)
        self.assertIn("engines.node", missing_pin.stderr)

        (self.root / "webapp/package.json").unlink()
        missing_manifest = self.run_script("start-webapp")
        self.assertEqual(missing_manifest.returncode, 1)
        self.assertIn("package.json", missing_manifest.stderr)

    def test_start_webapp_defaults_overrides_and_ci_failure_stops_dev(self):
        self.add_node_stub()
        npm_log = self.add_npm_stub()
        expected_webapp = str((self.root / "webapp").resolve())

        res_default = self.run_script("start-webapp", cwd=self.root / "tools")
        self.assertEqual(res_default.returncode, 0, res_default.stderr)

        res_env = self.run_script(
            "start-webapp",
            env_override={"WRITER_SERVICE_PORT": "8890", "WRITER_WEBAPP_PORT": "5182"},
        )
        self.assertEqual(res_env.returncode, 0, res_env.stderr)

        res_flags = self.run_script(
            "start-webapp",
            "--service-port",
            "8891",
            "-p",
            "5183",
            env_override={"WRITER_SERVICE_PORT": "bad", "WRITER_WEBAPP_PORT": "bad"},
        )
        self.assertEqual(res_flags.returncode, 0, res_flags.stderr)

        calls = self.read_jsonl(npm_log)
        self.assertEqual(
            calls,
            [
                {
                    "cwd": expected_webapp,
                    "args": ["ci", "--include=dev", "--no-audit", "--no-fund"],
                    "WRITER_SERVICE_PORT": None,
                },
                {
                    "cwd": expected_webapp,
                    "args": ["run", "dev", "--", "--port", "5181"],
                    "WRITER_SERVICE_PORT": "8889",
                },
                {
                    "cwd": expected_webapp,
                    "args": ["ci", "--include=dev", "--no-audit", "--no-fund"],
                    "WRITER_SERVICE_PORT": "8890",
                },
                {
                    "cwd": expected_webapp,
                    "args": ["run", "dev", "--", "--port", "5182"],
                    "WRITER_SERVICE_PORT": "8890",
                },
                {
                    "cwd": expected_webapp,
                    "args": ["ci", "--include=dev", "--no-audit", "--no-fund"],
                    "WRITER_SERVICE_PORT": "bad",
                },
                {
                    "cwd": expected_webapp,
                    "args": ["run", "dev", "--", "--port", "5183"],
                    "WRITER_SERVICE_PORT": "8891",
                },
            ],
        )

        # A failing npm ci stops before starting the dev server.
        npm_log.unlink()
        self.add_npm_stub(ci_rc=1)
        res_fail = self.run_script("start-webapp")
        self.assertEqual(res_fail.returncode, 1)
        self.assertEqual(len(self.read_jsonl(npm_log)), 1)


if __name__ == "__main__":
    unittest.main()
