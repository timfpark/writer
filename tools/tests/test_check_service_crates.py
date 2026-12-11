import json
import os
import stat
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

import check_service_crates  # noqa: E402

SCRIPT_PATH = Path(__file__).resolve().parent.parent / "check_service_crates.py"
WORKSPACE_ROOT = Path("/repo/service")


def make_dep(name, kind=None, path=None, rename=None):
    return {
        "name": name,
        "kind": kind,
        "path": str(path) if path is not None else None,
        "rename": rename,
    }


def make_pkg(
    name,
    kind="contract",
    *,
    deps=None,
    targets=None,
    publish=None,
    folder=None,
    manifest_path=None,
    metadata=...,
):
    if targets is None:
        if kind == "binary":
            targets = [{"name": name, "kind": ["bin"]}]
        else:
            targets = [{"name": name.replace("-", "_"), "kind": ["lib"]}]
    if publish is None:
        publish = []
    if manifest_path is None:
        folder_name = name if folder is None else folder
        manifest_path = WORKSPACE_ROOT / "crates" / folder_name / "Cargo.toml"
    if metadata is ...:
        metadata = {"writer": {"kind": kind}}
    return {
        "id": f"path+file://{manifest_path.parent}#{name}@0.1.0",
        "name": name,
        "manifest_path": str(manifest_path),
        "publish": publish,
        "metadata": metadata,
        "targets": targets,
        "dependencies": list(deps or []),
    }


def make_metadata(packages, workspace_root=WORKSPACE_ROOT, workspace_members=None):
    return {
        "workspace_root": str(workspace_root),
        "workspace_members": (
            [pkg["id"] for pkg in packages] if workspace_members is None else list(workspace_members)
        ),
        "packages": list(packages),
    }


def crate_path(name, workspace_root=WORKSPACE_ROOT):
    return workspace_root / "crates" / name


class CheckServiceCratesMetadataTest(unittest.TestCase):
    def test_valid_four_kind_workspace_passes(self):
        metadata = make_metadata(
            [
                make_pkg("writer-kit", "kit"),
                make_pkg(
                    "writer-domain",
                    "contract",
                    deps=[make_dep("writer-kit", path=crate_path("writer-kit"))],
                ),
                make_pkg(
                    "writer-storage",
                    "contract",
                    deps=[
                        make_dep("writer-domain", path=crate_path("writer-domain")),
                        make_dep("writer-kit", kind="dev", path=crate_path("writer-kit")),
                        make_dep("writer-kit", kind="build", path=crate_path("writer-kit")),
                    ],
                ),
                make_pkg(
                    "writer-api",
                    "implementation",
                    targets=[
                        {"name": "writer_api", "kind": ["lib"]},
                        {"name": "handlers", "kind": ["test"]},
                    ],
                    deps=[
                        make_dep("writer-domain", path=crate_path("writer-domain")),
                        make_dep("writer-storage", path=crate_path("writer-storage")),
                        make_dep("writer-kit", kind="dev", path=crate_path("writer-kit")),
                        make_dep("writer-kit", kind="build", path=crate_path("writer-kit")),
                        make_dep("axum"),
                        make_dep("tower-http"),
                        make_dep("tower", kind="dev"),
                        make_dep("utoipa"),
                        make_dep("utoipa-axum"),
                    ],
                ),
                make_pkg(
                    "writer-storage-fs",
                    "implementation",
                    deps=[
                        make_dep("writer-storage", path=crate_path("writer-storage")),
                        make_dep("writer-storage", kind="dev", path=crate_path("writer-storage")),
                    ],
                ),
                make_pkg(
                    "writer-server",
                    "binary",
                    targets=[
                        {"name": "writer-server", "kind": ["bin"]},
                        {"name": "smoke", "kind": ["test"]},
                    ],
                    deps=[
                        make_dep("writer-api", path=crate_path("writer-api")),
                        make_dep("writer-storage-fs", path=crate_path("writer-storage-fs")),
                        make_dep("writer-storage", path=crate_path("writer-storage")),
                        make_dep("writer-kit", kind="dev", path=crate_path("writer-kit")),
                        make_dep("writer-domain", kind="build", path=crate_path("writer-domain")),
                        make_dep("axum"),
                        make_dep("tower", kind="dev"),
                        make_dep("tower-http", kind="build"),
                    ],
                ),
            ]
        )
        count, problems = check_service_crates.check_metadata(metadata)
        self.assertEqual(count, 6)
        self.assertEqual(problems, [])

    def test_missing_or_invalid_metadata_kind_is_rejected(self):
        cases = [
            ("missing-metadata", None, "missing [package.metadata.writer].kind"),
            ("empty-metadata", {}, "missing [package.metadata.writer].kind"),
            ("missing-kind", {"writer": {}}, "missing [package.metadata.writer].kind"),
            ("null-kind", {"writer": {"kind": None}}, "missing [package.metadata.writer].kind"),
            ("unknown-kind", {"writer": {"kind": "library"}}, "invalid [package.metadata.writer].kind 'library'"),
            ("non-string-kind", {"writer": {"kind": 42}}, "invalid [package.metadata.writer].kind 42"),
        ]
        for label, meta, expected in cases:
            with self.subTest(case=label):
                metadata = make_metadata([make_pkg("writer-bad", metadata=meta)])
                _, problems = check_service_crates.check_metadata(metadata)
                self.assertEqual(len(problems), 1)
                self.assertIn("service/crates/writer-bad/Cargo.toml:", problems[0])
                self.assertIn("writer-bad", problems[0])
                self.assertIn(expected, problems[0])

    def test_dependency_matrix_all_pairs_and_dependency_kinds(self):
        all_kinds = ("kit", "contract", "implementation", "binary")
        allowed = {
            "kit": set(),
            "contract": {"contract", "kit"},
            "implementation": {"contract", "kit"},
            "binary": {"implementation", "contract", "kit"},
        }
        dep_kinds = [(None, "normal"), ("dev", "dev"), ("build", "build")]

        for src_kind in all_kinds:
            for dst_kind in all_kinds:
                for raw_dep_kind, dep_kind_label in dep_kinds:
                    with self.subTest(src=src_kind, dst=dst_kind, dep_kind=dep_kind_label):
                        src_name = f"writer-src-{src_kind}"
                        dst_name = f"writer-dst-{dst_kind}"
                        src_pkg = make_pkg(
                            src_name,
                            src_kind,
                            deps=[make_dep(dst_name, kind=raw_dep_kind, path=crate_path(dst_name))],
                        )
                        dst_pkg = make_pkg(dst_name, dst_kind)
                        _, problems = check_service_crates.check_metadata(make_metadata([src_pkg, dst_pkg]))
                        if dst_kind in allowed[src_kind]:
                            self.assertEqual(problems, [])
                        else:
                            self.assertEqual(len(problems), 1)
                            msg = problems[0]
                            self.assertIn(f"service/crates/{src_name}/Cargo.toml:", msg)
                            self.assertIn(src_name, msg)
                            self.assertIn(dst_name, msg)
                            self.assertIn(dep_kind_label, msg)
                            self.assertIn("forbidden", msg)

    def test_renamed_package_alias_cannot_bypass_dependency_matrix(self):
        for raw_dep_kind, dep_kind_label in [(None, "normal"), ("dev", "dev"), ("build", "build")]:
            with self.subTest(dep_kind=dep_kind_label):
                metadata = make_metadata(
                    [
                        make_pkg(
                            "writer-impl-a",
                            "implementation",
                            deps=[
                                make_dep(
                                    "writer-impl-b",
                                    kind=raw_dep_kind,
                                    path=crate_path("writer-impl-b"),
                                    rename="sneaky_dep",
                                )
                            ],
                        ),
                        make_pkg("writer-impl-b", "implementation"),
                    ]
                )
                _, problems = check_service_crates.check_metadata(metadata)
                self.assertEqual(len(problems), 1)
                self.assertIn("writer-impl-a", problems[0])
                self.assertIn("writer-impl-b", problems[0])
                self.assertIn("sneaky_dep", problems[0])
                self.assertIn(dep_kind_label, problems[0])

    def test_name_only_internal_dependency_without_path_is_still_checked(self):
        metadata = make_metadata(
            [
                make_pkg(
                    "writer-kit",
                    "kit",
                    deps=[make_dep("writer-domain", kind="dev", path=None)],
                ),
                make_pkg("writer-domain", "contract"),
            ]
        )
        _, problems = check_service_crates.check_metadata(metadata)
        self.assertEqual(len(problems), 1)
        self.assertIn("writer-kit", problems[0])
        self.assertIn("writer-domain", problems[0])
        self.assertIn("dev", problems[0])

    def test_path_inside_service_crates_not_resolving_to_member_is_rejected(self):
        cases = [
            ("relative-non-member", "../writer-unlisted"),
            ("nested-subdir", "../writer-kit/nested-helper"),
            ("absolute-non-member", str(crate_path("writer-shadow"))),
        ]
        for label, bad_path in cases:
            with self.subTest(case=label):
                metadata = make_metadata(
                    [
                        make_pkg("writer-kit", "kit"),
                        make_pkg(
                            "writer-impl",
                            "implementation",
                            deps=[
                                make_dep(
                                    "external-looking-name",
                                    kind=None,
                                    path=bad_path,
                                    rename="alias",
                                )
                            ],
                        ),
                    ]
                )
                _, problems = check_service_crates.check_metadata(metadata)
                self.assertEqual(len(problems), 1)
                self.assertIn("writer-impl", problems[0])
                self.assertIn("normal", problems[0])
                self.assertIn("service/crates/", problems[0])
                self.assertIn("classified workspace member", problems[0])

    def test_self_dev_dependency_is_allowed_for_all_kinds(self):
        for kind in ("kit", "contract", "implementation", "binary"):
            for dep_path in (".", crate_path(f"writer-self-{kind}")):
                with self.subTest(kind=kind, dep_path=str(dep_path)):
                    name = f"writer-self-{kind}"
                    pkg = make_pkg(
                        name,
                        kind,
                        deps=[make_dep(name, kind="dev", path=dep_path)],
                    )
                    _, problems = check_service_crates.check_metadata(make_metadata([pkg]))
                    self.assertEqual(problems, [])

    def test_library_crates_accept_all_cargo_library_target_kinds(self):
        cases = [
            ("kit-rlib-cdylib", "kit", ["rlib", "cdylib"]),
            ("contract-proc-macro", "contract", ["proc-macro"]),
            ("implementation-rlib", "implementation", ["rlib"]),
        ]
        for label, kind, target_kinds in cases:
            with self.subTest(case=label):
                pkg = make_pkg(
                    f"writer-{label}",
                    kind,
                    targets=[{"name": f"writer_{label.replace('-', '_')}", "kind": target_kinds}],
                )
                _, problems = check_service_crates.check_metadata(make_metadata([pkg]))
                self.assertEqual(problems, [])

    def test_dependency_on_unclassified_workspace_member_is_rejected(self):
        metadata = make_metadata(
            [
                make_pkg(
                    "writer-impl",
                    "implementation",
                    deps=[make_dep("writer-mystery", path=crate_path("writer-mystery"))],
                ),
                make_pkg("writer-mystery", metadata={}),
            ]
        )
        _, problems = check_service_crates.check_metadata(metadata)
        self.assertEqual(len(problems), 2)
        self.assertTrue(any("missing [package.metadata.writer].kind" in p for p in problems))
        self.assertTrue(any("unclassified workspace crate 'writer-mystery'" in p for p in problems))

    def test_target_kind_mismatches_are_rejected(self):
        cases = [
            (
                "binary-with-lib",
                make_pkg(
                    "writer-bin",
                    "binary",
                    targets=[
                        {"name": "writer-bin", "kind": ["bin"]},
                        {"name": "writer_bin", "kind": ["lib"]},
                    ],
                ),
                "must not declare a 'lib' target",
            ),
            (
                "binary-with-cdylib",
                make_pkg(
                    "writer-bin",
                    "binary",
                    targets=[
                        {"name": "writer-bin", "kind": ["bin"]},
                        {"name": "writer_bin", "kind": ["cdylib"]},
                    ],
                ),
                "must not declare a 'lib' target",
            ),
            (
                "binary-without-bin",
                make_pkg("writer-bin", "binary", targets=[{"name": "smoke", "kind": ["test"]}]),
                "must declare at least one 'bin' target",
            ),
            (
                "kit-with-bin",
                make_pkg(
                    "writer-kit",
                    "kit",
                    targets=[
                        {"name": "writer_kit", "kind": ["lib"]},
                        {"name": "cli", "kind": ["bin"]},
                    ],
                ),
                "must not declare a 'bin' target",
            ),
            (
                "contract-with-bin",
                make_pkg(
                    "writer-domain",
                    "contract",
                    targets=[
                        {"name": "writer_domain", "kind": ["lib"]},
                        {"name": "tool", "kind": ["bin"]},
                    ],
                ),
                "must not declare a 'bin' target",
            ),
            (
                "implementation-with-bin",
                make_pkg(
                    "writer-agent",
                    "implementation",
                    targets=[
                        {"name": "writer_agent", "kind": ["lib"]},
                        {"name": "runner", "kind": ["bin"]},
                    ],
                ),
                "must not declare a 'bin' target",
            ),
            (
                "implementation-without-lib",
                make_pkg(
                    "writer-agent",
                    "implementation",
                    targets=[{"name": "integration", "kind": ["test"]}],
                ),
                "must declare a 'lib' target",
            ),
        ]
        for label, pkg, expected in cases:
            with self.subTest(case=label):
                _, problems = check_service_crates.check_metadata(make_metadata([pkg]))
                self.assertEqual(len(problems), 1)
                self.assertIn(expected, problems[0])

    def test_workspace_hygiene_publish_and_folder_name(self):
        cases = [
            (
                "publish-null",
                {**make_pkg("writer-kit", "kit"), "publish": None},
                "must set publish = false",
            ),
            (
                "publish-registry-list",
                make_pkg("writer-kit", "kit", publish=["crates-io"]),
                "must set publish = false",
            ),
            (
                "folder-name-mismatch",
                make_pkg("writer-kit", "kit", folder="kit-wrong-dir"),
                "folder name 'kit-wrong-dir' under 'service/crates/' must match package name 'writer-kit'",
            ),
            (
                "outside-crates-dir",
                make_pkg(
                    "writer-kit",
                    "kit",
                    manifest_path=WORKSPACE_ROOT / "extra" / "writer-kit" / "Cargo.toml",
                ),
                "must live directly under 'service/crates/writer-kit'",
            ),
        ]
        for label, pkg, expected in cases:
            with self.subTest(case=label):
                _, problems = check_service_crates.check_metadata(make_metadata([pkg]))
                self.assertEqual(len(problems), 1)
                self.assertIn(expected, problems[0])

    def test_framework_confinement_across_all_dependency_kinds_and_renames(self):
        for fw in ("axum", "tower", "tower-http"):
            for raw_dep_kind, dep_kind_label in [(None, "normal"), ("dev", "dev"), ("build", "build")]:
                with self.subTest(crate="writer-agent", fw=fw, dep_kind=dep_kind_label):
                    pkg = make_pkg(
                        "writer-agent",
                        "implementation",
                        deps=[make_dep(fw, kind=raw_dep_kind, rename="renamed_http")],
                    )
                    _, problems = check_service_crates.check_metadata(make_metadata([pkg]))
                    self.assertEqual(len(problems), 1)
                    self.assertIn("writer-agent", problems[0])
                    self.assertIn(fw, problems[0])
                    self.assertIn("renamed_http", problems[0])
                    self.assertIn(dep_kind_label, problems[0])
                    self.assertIn("ADR 0002", problems[0])

        for fw in ("utoipa", "utoipa-axum"):
            for member_name, member_kind in [("writer-server", "binary"), ("writer-domain", "contract")]:
                for raw_dep_kind, dep_kind_label in [(None, "normal"), ("dev", "dev"), ("build", "build")]:
                    with self.subTest(crate=member_name, fw=fw, dep_kind=dep_kind_label):
                        pkg = make_pkg(
                            member_name,
                            member_kind,
                            deps=[make_dep(fw, kind=raw_dep_kind, rename="renamed_openapi")],
                        )
                        _, problems = check_service_crates.check_metadata(make_metadata([pkg]))
                        self.assertEqual(len(problems), 1)
                        self.assertIn(member_name, problems[0])
                        self.assertIn(fw, problems[0])
                        self.assertIn("renamed_openapi", problems[0])
                        self.assertIn(dep_kind_label, problems[0])
                        self.assertIn("ADR 0002", problems[0])


class CheckServiceCratesCliTest(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.root = Path(self._tmp.name) / "repo"
        self.bin = Path(self._tmp.name) / "bin"
        self.bin.mkdir()
        (self.root / "service").mkdir(parents=True)
        (self.root / "service" / "Cargo.toml").write_text(
            '[workspace]\nmembers = ["crates/*"]\n', encoding="utf-8"
        )

    def tearDown(self):
        self._tmp.cleanup()

    def write_cargo_stub(self, stdout="", stderr="", rc=0):
        cargo = self.bin / "cargo"
        cargo.write_text(
            f"#!{sys.executable}\n"
            "import sys\n"
            f"sys.stdout.write({stdout!r})\n"
            f"sys.stderr.write({stderr!r})\n"
            f"sys.exit({rc})\n",
            encoding="utf-8",
        )
        cargo.chmod(cargo.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)

    def run_cli(self, *args, with_cargo=True):
        env = dict(os.environ)
        env["PATH"] = str(self.bin) if with_cargo else str(Path(self._tmp.name) / "empty-path")
        return subprocess.run(
            [sys.executable, str(SCRIPT_PATH), *args],
            cwd=self.root,
            env=env,
            capture_output=True,
            text=True,
        )

    def test_cli_exits_0_on_valid_metadata(self):
        ws_root = (self.root / "service").resolve()
        payload = make_metadata(
            [
                make_pkg(
                    "writer-kit",
                    "kit",
                    manifest_path=ws_root / "crates" / "writer-kit" / "Cargo.toml",
                )
            ],
            workspace_root=ws_root,
        )
        self.write_cargo_stub(stdout=json.dumps(payload))
        res = self.run_cli("--root", str(self.root))
        self.assertEqual(res.returncode, 0, res.stderr)
        self.assertEqual(res.stderr, "")
        self.assertIn("checked 1 workspace crates, found 0 problems", res.stdout)

    def test_cli_exits_1_on_violation(self):
        ws_root = (self.root / "service").resolve()
        payload = make_metadata(
            [
                make_pkg(
                    "writer-kit",
                    "kit",
                    deps=[make_dep("axum")],
                    manifest_path=ws_root / "crates" / "writer-kit" / "Cargo.toml",
                )
            ],
            workspace_root=ws_root,
        )
        self.write_cargo_stub(stdout=json.dumps(payload))
        res = self.run_cli("--root", str(self.root))
        self.assertEqual(res.returncode, 1)
        self.assertIn("service/crates/writer-kit/Cargo.toml:", res.stderr)
        self.assertIn("axum", res.stderr)
        self.assertIn("found 1 problems", res.stdout)

    def test_cli_exits_2_when_cargo_is_missing(self):
        res = self.run_cli("--root", str(self.root), with_cargo=False)
        self.assertEqual(res.returncode, 2)
        self.assertIn("cargo", res.stderr)

    def test_cli_exits_2_when_manifest_is_missing(self):
        (self.root / "service" / "Cargo.toml").unlink()
        self.write_cargo_stub(stdout="{}")
        res = self.run_cli("--root", str(self.root))
        self.assertEqual(res.returncode, 2)
        self.assertIn("Cargo.toml", res.stderr)

    def test_cli_exits_2_on_unknown_flag(self):
        res = self.run_cli("--allowlist", "writer-kit")
        self.assertEqual(res.returncode, 2)

    def test_cli_exits_1_when_cargo_metadata_fails(self):
        self.write_cargo_stub(stderr="error: failed to parse manifest", rc=101)
        res = self.run_cli("--root", str(self.root))
        self.assertEqual(res.returncode, 1)
        self.assertIn("cargo metadata failed", res.stderr)
        self.assertIn("failed to parse manifest", res.stderr)


if __name__ == "__main__":
    unittest.main()
