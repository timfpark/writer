import os
import re
import sqlite3
import subprocess
import sys
import tempfile
import unittest
import urllib.parse
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent.parent
BACKUP_SCRIPT = REPO_ROOT / "tools" / "backup-db"
BACKUP_NAME_RE = re.compile(r"^writer-backup-\d{4}-\d{2}-\d{2}-\d{6}(?:-\d+)?\.db$")


class BackupDbTest(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.root = Path(self._tmp.name).resolve()
        self.home = self.root / "home"
        self.default_data_dir = self.home / "Library" / "Application Support" / "Writer-sqlite"

    def tearDown(self):
        self._tmp.cleanup()

    def run_backup(self, *args, env_override=None):
        env = {"PATH": os.environ.get("PATH", ""), "HOME": str(self.home)}
        if env_override:
            for key, value in env_override.items():
                if value is None:
                    env.pop(key, None)
                else:
                    env[key] = value
        return subprocess.run(
            [str(BACKUP_SCRIPT), *args],
            cwd=self.root,
            env=env,
            capture_output=True,
            text=True,
        )

    def create_wal_db(self, data_dir: Path, rows: list[str]) -> sqlite3.Connection:
        data_dir.mkdir(parents=True, exist_ok=True)
        conn = sqlite3.connect(data_dir / "writer.db")
        conn.execute("PRAGMA journal_mode=WAL")
        conn.execute("PRAGMA synchronous=FULL")
        conn.execute("CREATE TABLE documents (id INTEGER PRIMARY KEY, body TEXT NOT NULL)")
        for body in rows:
            conn.execute("INSERT INTO documents (body) VALUES (?)", (body,))
        conn.commit()
        return conn

    def read_backup_rows(self, backup_path: Path) -> tuple[str, list[str]]:
        uri = f"file:{urllib.parse.quote(str(backup_path), safe='/')}?mode=ro&immutable=1"
        conn = sqlite3.connect(uri, uri=True)
        try:
            mode = conn.execute("PRAGMA journal_mode").fetchone()[0]
            check = conn.execute("PRAGMA quick_check").fetchall()
            self.assertEqual(check, [("ok",)])
            rows = [row[0] for row in conn.execute("SELECT body FROM documents ORDER BY id")]
            return mode, rows
        finally:
            conn.close()

    def test_help_and_usage_errors(self):
        help_res = self.run_backup("--help", env_override={"HOME": None})
        self.assertEqual(help_res.returncode, 0, help_res.stderr)
        self.assertIn("Usage:", help_res.stdout)
        self.assertIn("$HOME/Library/Application Support/Writer-sqlite", help_res.stdout)

        bad_arg = self.run_backup("--bogus")
        self.assertEqual(bad_arg.returncode, 2)
        self.assertIn("unexpected argument: --bogus", bad_arg.stderr)

        for flag in ("-d", "--data-dir", "-o", "--output-dir"):
            missing = self.run_backup(flag)
            self.assertEqual(missing.returncode, 2, flag)
            self.assertIn(f"missing value for {flag}", missing.stderr)

        empty_data_flag = self.run_backup("--data-dir=")
        self.assertEqual(empty_data_flag.returncode, 2)
        self.assertIn("invalid --data-dir", empty_data_flag.stderr)

        empty_data_env = self.run_backup(env_override={"WRITER_DATA_DIR": ""})
        self.assertEqual(empty_data_env.returncode, 2)
        self.assertIn("invalid WRITER_DATA_DIR", empty_data_env.stderr)

        empty_out_flag = self.run_backup("--output-dir=")
        self.assertEqual(empty_out_flag.returncode, 2)
        self.assertIn("invalid --output-dir", empty_out_flag.stderr)

        empty_out_env = self.run_backup(env_override={"WRITER_BACKUP_DIR": ""})
        self.assertEqual(empty_out_env.returncode, 2)
        self.assertIn("invalid WRITER_BACKUP_DIR", empty_out_env.stderr)

        missing_home = self.run_backup(env_override={"HOME": None})
        self.assertEqual(missing_home.returncode, 2)
        self.assertIn("HOME", missing_home.stderr)

    def test_online_backup_defaults_while_writer_is_open(self):
        writer = self.create_wal_db(
            self.default_data_dir,
            ["chapter one draft", "chapter two draft"],
        )
        try:
            # Keep an uncheckpointed write active in the WAL while backing up.
            writer.execute("INSERT INTO documents (body) VALUES (?)", ("chapter three live WAL",))
            writer.commit()

            res = self.run_backup()
            self.assertEqual(res.returncode, 0, res.stderr)
            backup_path = Path(res.stdout.strip())
            self.assertEqual(backup_path.parent, self.default_data_dir / "backups")
            self.assertRegex(backup_path.name, BACKUP_NAME_RE)
            self.assertTrue(backup_path.is_file())

            # No leftover temp files or -wal/-shm sidecars in backups/.
            self.assertEqual(
                sorted(p.name for p in backup_path.parent.iterdir()),
                [backup_path.name],
            )

            mode, rows = self.read_backup_rows(backup_path)
            self.assertEqual(mode.lower(), "delete")
            self.assertEqual(
                rows,
                ["chapter one draft", "chapter two draft", "chapter three live WAL"],
            )

            # Running twice quickly never overwrites the first backup.
            res2 = self.run_backup()
            self.assertEqual(res2.returncode, 0, res2.stderr)
            backup_path2 = Path(res2.stdout.strip())
            self.assertNotEqual(backup_path, backup_path2)
            self.assertEqual(len(list(backup_path.parent.iterdir())), 2)
        finally:
            writer.close()

    def test_overrides_for_data_dir_and_output_dir(self):
        custom_data = self.root / "custom data"
        custom_out = self.root / "my backups"
        writer = self.create_wal_db(custom_data, ["override prose"])
        writer.close()

        res_env = self.run_backup(
            env_override={
                "HOME": None,
                "WRITER_DATA_DIR": str(custom_data),
                "WRITER_BACKUP_DIR": str(custom_out),
            }
        )
        self.assertEqual(res_env.returncode, 0, res_env.stderr)
        env_backup = Path(res_env.stdout.strip())
        self.assertEqual(env_backup.parent, custom_out)
        _, rows = self.read_backup_rows(env_backup)
        self.assertEqual(rows, ["override prose"])

        cli_out = self.root / "cli backups"
        res_cli = self.run_backup(
            "-d",
            str(custom_data),
            "-o",
            str(cli_out),
            env_override={
                "HOME": None,
                "WRITER_DATA_DIR": "",
                "WRITER_BACKUP_DIR": "",
            },
        )
        self.assertEqual(res_cli.returncode, 0, res_cli.stderr)
        cli_backup = Path(res_cli.stdout.strip())
        self.assertEqual(cli_backup.parent, cli_out)
        _, cli_rows = self.read_backup_rows(cli_backup)
        self.assertEqual(cli_rows, ["override prose"])

    def test_missing_or_corrupt_database_exits_1_and_leaves_no_partial_file(self):
        missing = self.run_backup()
        self.assertEqual(missing.returncode, 1)
        self.assertIn("missing SQLite database", missing.stderr)

        self.default_data_dir.mkdir(parents=True, exist_ok=True)
        (self.default_data_dir / "writer.db").write_bytes(b"not a sqlite database")
        out_dir = self.root / "corrupt-out"
        corrupt = self.run_backup("--output-dir", str(out_dir))
        self.assertEqual(corrupt.returncode, 1)
        self.assertIn("failed to back up", corrupt.stderr)
        self.assertEqual(list(out_dir.iterdir()), [])

        file_as_dir = self.root / "not-a-dir"
        file_as_dir.write_text("file", encoding="utf-8")
        writer = self.create_wal_db(self.root / "valid-data", ["ok"])
        writer.close()
        bad_out = self.run_backup(
            "--data-dir",
            str(self.root / "valid-data"),
            "--output-dir",
            str(file_as_dir),
        )
        self.assertEqual(bad_out.returncode, 1)
        self.assertIn("not a directory", bad_out.stderr)


if __name__ == "__main__":
    unittest.main()
