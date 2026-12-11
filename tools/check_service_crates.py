#!/usr/bin/env python3
"""Verify service/ Rust crate kinds, dependency matrix, and framework confinement.

Uses only the Python standard library (3.9+) so it runs on a bare host.
Prints one `path: message` diagnostic per problem to stderr and exits 0 on
pass, 1 on violation, or 2 on usage error or missing prerequisite.
"""

from __future__ import annotations

import argparse
import json
import shutil
import subprocess
import sys
from dataclasses import dataclass
from pathlib import Path
from typing import Any

VALID_KINDS = ("contract", "kit", "implementation", "binary")
ALLOWED_INTERNAL_KINDS = {
    "kit": frozenset(),
    "contract": frozenset({"contract", "kit"}),
    "implementation": frozenset({"contract", "kit"}),
    "binary": frozenset({"implementation", "contract", "kit"}),
}
LIB_TARGET_KINDS = frozenset({"lib", "rlib", "dylib", "cdylib", "staticlib", "proc-macro"})

AXUM_TOWER_CRATES = frozenset({"axum", "tower", "tower-http"})
AXUM_TOWER_ALLOWED_MEMBERS = frozenset({"writer-api", "writer-server"})
UTOIPA_CRATES = frozenset({"utoipa", "utoipa-axum"})
UTOIPA_ALLOWED_MEMBERS = frozenset({"writer-api"})


class PrerequisiteError(RuntimeError):
    """Raised when a required tool or manifest file is missing."""


class MetadataError(RuntimeError):
    """Raised when cargo metadata fails or emits invalid data."""


@dataclass(frozen=True)
class Member:
    name: str
    kind: str | None
    manifest_path: Path
    crate_dir: Path
    display_path: str
    package: dict[str, Any]


def _is_inside(path: Path, parent: Path) -> bool:
    try:
        path.relative_to(parent)
        return True
    except ValueError:
        return False


def _display_path(path: Path, root: Path | None, workspace_root: Path) -> str:
    for base in (root, workspace_root.parent):
        if base is None:
            continue
        try:
            return path.relative_to(base).as_posix()
        except ValueError:
            continue
    return path.as_posix()


def _format_dep(name: str, rename: Any) -> str:
    if isinstance(rename, str) and rename and rename != name:
        return f"'{name}' (renamed as '{rename}')"
    return f"'{name}'"


def _extract_kind(pkg: dict[str, Any]) -> tuple[str | None, str | None]:
    """Return (valid_kind_or_none, error_message_or_none)."""
    metadata = pkg.get("metadata")
    writer_meta = metadata.get("writer") if isinstance(metadata, dict) else None
    if not isinstance(writer_meta, dict) or "kind" not in writer_meta or writer_meta["kind"] is None:
        allowed = ", ".join(VALID_KINDS)
        return None, f"missing [package.metadata.writer].kind (must be one of: {allowed})"
    kind = writer_meta["kind"]
    if not isinstance(kind, str) or kind not in VALID_KINDS:
        allowed = ", ".join(VALID_KINDS)
        return None, f"invalid [package.metadata.writer].kind {kind!r} (must be one of: {allowed})"
    return kind, None


def load_metadata(root: Path) -> dict[str, Any]:
    resolved_root = Path(root).resolve()
    manifest = resolved_root / "service" / "Cargo.toml"
    if not manifest.is_file():
        raise PrerequisiteError(f"service manifest not found: {manifest}")
    if shutil.which("cargo") is None:
        raise PrerequisiteError("cargo (installed with rustup) must be on PATH")

    cmd = [
        "cargo",
        "metadata",
        "--no-deps",
        "--format-version",
        "1",
        "--manifest-path",
        "service/Cargo.toml",
    ]
    try:
        proc = subprocess.run(
            cmd,
            cwd=resolved_root,
            capture_output=True,
            text=True,
        )
    except FileNotFoundError as exc:
        raise PrerequisiteError("cargo (installed with rustup) must be on PATH") from exc

    if proc.returncode != 0:
        detail = proc.stderr.strip() or f"cargo metadata exited with status {proc.returncode}"
        raise MetadataError(f"service/Cargo.toml: cargo metadata failed: {detail}")

    try:
        data = json.loads(proc.stdout)
    except json.JSONDecodeError as exc:
        raise MetadataError(f"service/Cargo.toml: invalid JSON from cargo metadata: {exc}") from exc

    if not isinstance(data, dict):
        raise MetadataError("service/Cargo.toml: cargo metadata output must be a JSON object")
    return data


def check_metadata(metadata: dict[str, Any], root: Path | None = None) -> tuple[int, list[str]]:
    problems: list[str] = []
    resolved_root = Path(root).resolve() if root is not None else None

    raw_workspace_root = metadata.get("workspace_root")
    if not isinstance(raw_workspace_root, str) or not raw_workspace_root:
        return 0, ["service/Cargo.toml: cargo metadata is missing 'workspace_root'"]
    workspace_root = Path(raw_workspace_root).resolve()
    crates_dir = (workspace_root / "crates").resolve()

    packages = metadata.get("packages")
    if not isinstance(packages, list):
        return 0, ["service/Cargo.toml: cargo metadata is missing 'packages' list"]

    packages_by_id = {
        pkg["id"]: pkg
        for pkg in packages
        if isinstance(pkg, dict) and isinstance(pkg.get("id"), str)
    }

    workspace_member_ids = metadata.get("workspace_members")
    if isinstance(workspace_member_ids, list):
        member_packages: list[dict[str, Any]] = []
        for member_id in workspace_member_ids:
            pkg = packages_by_id.get(member_id)
            if pkg is None:
                problems.append(
                    f"service/Cargo.toml: workspace member '{member_id}' is missing from metadata packages"
                )
            else:
                member_packages.append(pkg)
    else:
        member_packages = [pkg for pkg in packages if isinstance(pkg, dict)]

    if not member_packages:
        problems.append("service/Cargo.toml: workspace has no member crates")
        return 0, problems

    member_packages.sort(key=lambda p: (str(p.get("name", "")), str(p.get("manifest_path", ""))))

    members: list[Member] = []
    members_by_name: dict[str, Member] = {}
    members_by_dir: dict[Path, Member] = {}

    for pkg in member_packages:
        name = str(pkg.get("name", ""))
        manifest_path = Path(str(pkg.get("manifest_path", ""))).resolve()
        crate_dir = manifest_path.parent
        rel = _display_path(manifest_path, resolved_root, workspace_root)

        kind, kind_error = _extract_kind(pkg)
        if kind_error is not None:
            problems.append(f"{rel}: crate '{name}': {kind_error}")

        member = Member(
            name=name,
            kind=kind,
            manifest_path=manifest_path,
            crate_dir=crate_dir,
            display_path=rel,
            package=pkg,
        )
        members.append(member)
        members_by_name[name] = member
        members_by_dir[crate_dir] = member

    for member in members:
        pkg = member.package
        rel = member.display_path
        name = member.name

        # Workspace hygiene: publish = false (empty list in Cargo metadata)
        publish = pkg.get("publish")
        if not (isinstance(publish, list) and len(publish) == 0):
            problems.append(
                f"{rel}: crate '{name}' must set publish = false (found publish={publish!r})"
            )

        # Workspace hygiene: crate folder directly under service/crates/<name>
        if member.crate_dir.parent != crates_dir:
            problems.append(
                f"{rel}: crate '{name}' must live directly under 'service/crates/{name}'"
            )
        elif member.crate_dir.name != name:
            problems.append(
                f"{rel}: crate '{name}' folder name '{member.crate_dir.name}' under "
                f"'service/crates/' must match package name '{name}'"
            )

        # Target-kind consistency
        target_kinds = {
            target_kind
            for target in pkg.get("targets", [])
            if isinstance(target, dict)
            for target_kind in target.get("kind", [])
            if isinstance(target_kind, str)
        }
        if member.kind == "binary":
            if "bin" not in target_kinds:
                problems.append(
                    f"{rel}: crate '{name}' (kind 'binary') must declare at least one 'bin' target"
                )
            if target_kinds & LIB_TARGET_KINDS:
                problems.append(
                    f"{rel}: crate '{name}' (kind 'binary') must not declare a 'lib' target"
                )
        elif member.kind in ("contract", "kit", "implementation"):
            if not (target_kinds & LIB_TARGET_KINDS):
                problems.append(
                    f"{rel}: crate '{name}' (kind '{member.kind}') must declare a 'lib' target"
                )
            if "bin" in target_kinds:
                problems.append(
                    f"{rel}: crate '{name}' (kind '{member.kind}') must not declare a 'bin' target"
                )

        # Dependency matrix and ADR 0002 framework confinement across all dependency kinds
        for dep in pkg.get("dependencies", []):
            if not isinstance(dep, dict):
                continue
            dep_name = str(dep.get("name", ""))
            dep_kind = dep.get("kind") or "normal"
            rename = dep.get("rename")
            dep_label = _format_dep(dep_name, rename)
            raw_path = dep.get("path")

            # Framework confinement matches real package name (never rename)
            if dep_name in AXUM_TOWER_CRATES and name not in AXUM_TOWER_ALLOWED_MEMBERS:
                problems.append(
                    f"{rel}: crate '{name}' has forbidden {dep_kind} dependency on {dep_label}: "
                    f"ADR 0002 confines axum, tower, and tower-http to writer-api and writer-server"
                )
            if dep_name in UTOIPA_CRATES and name not in UTOIPA_ALLOWED_MEMBERS:
                problems.append(
                    f"{rel}: crate '{name}' has forbidden {dep_kind} dependency on {dep_label}: "
                    f"ADR 0002 confines utoipa and utoipa-axum to writer-api"
                )

            dep_path: Path | None = None
            if isinstance(raw_path, str) and raw_path:
                parsed = Path(raw_path)
                dep_path = parsed.resolve() if parsed.is_absolute() else (member.crate_dir / parsed).resolve()

            path_in_crates = dep_path is not None and _is_inside(dep_path, crates_dir)
            target_by_path = members_by_dir.get(dep_path) if path_in_crates and dep_path is not None else None
            target_by_name = members_by_name.get(dep_name)

            if path_in_crates and target_by_path is None:
                problems.append(
                    f"{rel}: crate '{name}' has {dep_kind} path dependency {dep_label} "
                    f"resolving inside 'service/crates/' ('{raw_path}') that does not resolve "
                    f"to a classified workspace member"
                )

            targets: list[Member] = []
            if target_by_path is not None:
                targets.append(target_by_path)
            if target_by_name is not None and target_by_name is not target_by_path:
                targets.append(target_by_name)

            for target in targets:
                if member.kind is None or target is member:
                    continue
                if member.kind == "kit":
                    problems.append(
                        f"{rel}: crate '{name}' (kind 'kit') has forbidden {dep_kind} dependency "
                        f"on internal crate {_format_dep(target.name, rename)}: "
                        f"kit crates may not have internal workspace dependencies"
                    )
                elif target.kind is None:
                    problems.append(
                        f"{rel}: crate '{name}' (kind '{member.kind}') has {dep_kind} dependency "
                        f"on unclassified workspace crate {_format_dep(target.name, rename)}"
                    )
                elif target.kind not in ALLOWED_INTERNAL_KINDS[member.kind]:
                    allowed = ", ".join(sorted(ALLOWED_INTERNAL_KINDS[member.kind]))
                    problems.append(
                        f"{rel}: crate '{name}' (kind '{member.kind}') has forbidden {dep_kind} "
                        f"dependency on {_format_dep(target.name, rename)} (kind '{target.kind}'): "
                        f"'{member.kind}' crates may only depend on {allowed} crates"
                    )

    return len(members), problems


def check(root: Path) -> tuple[int, list[str]]:
    metadata = load_metadata(root)
    return check_metadata(metadata, root=root)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument(
        "--root",
        default=Path(__file__).resolve().parent.parent,
        type=Path,
        help="repository root to check (default: this repository)",
    )
    args = parser.parse_args(argv)
    try:
        count, problems = check(args.root)
    except PrerequisiteError as exc:
        print(f"service-crates: prerequisite missing: {exc}", file=sys.stderr)
        return 2
    except MetadataError as exc:
        print(f"service-crates: {exc}", file=sys.stderr)
        return 1

    for problem in problems:
        print(problem, file=sys.stderr)
    print(f"service-crates: checked {count} workspace crates, found {len(problems)} problems")
    return 1 if problems else 0


if __name__ == "__main__":
    sys.exit(main())
