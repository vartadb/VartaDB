#!/usr/bin/env python3
"""Fail-closed governance and validation manifest checker for VartaDB."""

import argparse
import json
import pathlib
import subprocess
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
ALLOWED_STATUSES = {"PASS", "FAIL", "NOT_RUN", "BLOCKED", "NOT_APPLICABLE"}
REQUIRED_DOCS = [
    "VartaDB_Testing_Validation_Protocol.md",
    "AGENTS.md",
    "docs/STATUS.md",
    "docs/IMPLEMENTATION_PLAN.md",
    "docs/KNOWN_LIMITATIONS.md",
    "docs/TEST_MATRIX.md",
    "docs/THREAT_MODEL.md",
    "docs/validation_manifest.json",
]


def check_required_docs() -> list[str]:
    errors = []
    for rel in REQUIRED_DOCS:
        p = ROOT / rel
        if not p.is_file():
            errors.append(f"missing required governance file: {rel}")
    return errors


def check_forbid_unsafe() -> list[str]:
    errors = []
    crates_dir = ROOT / "crates"
    for crate in sorted(crates_dir.iterdir()):
        if not crate.is_dir():
            continue
        entry = crate / "src" / "lib.rs"
        if not entry.is_file():
            entry = crate / "src" / "main.rs"
        if not entry.is_file():
            errors.append(f"missing src/lib.rs or src/main.rs in {crate.relative_to(ROOT)}")
            continue
        text = entry.read_text(encoding="utf-8")
        if "#![forbid(unsafe_code)]" not in text:
            errors.append(f"missing #![forbid(unsafe_code)] in {entry.relative_to(ROOT)}")
    return errors


def check_acyclic_workspace() -> list[str]:
    try:
        raw = subprocess.check_output(
            ["cargo", "metadata", "--no-deps", "--format-version", "1"],
            cwd=ROOT,
            stderr=subprocess.STDOUT,
            text=True,
        )
    except subprocess.CalledProcessError as exc:
        return [f"cargo metadata failed: {exc.output.strip()}"]

    meta = json.loads(raw)
    graph = {
        pkg["name"]: [
            dep["name"] for dep in pkg["dependencies"] if dep["name"].startswith("varta-")
        ]
        for pkg in meta["packages"]
    }
    visiting: set[str] = set()
    visited: set[str] = set()

    def dfs(node: str) -> bool:
        if node in visited:
            return True
        if node in visiting:
            return False
        visiting.add(node)
        for nxt in graph.get(node, []):
            if not dfs(nxt):
                return False
        visiting.remove(node)
        visited.add(node)
        return True

    for pkg_name in graph:
        if not dfs(pkg_name):
            return [f"dependency cycle detected involving {pkg_name}"]
    return []


def check_manifest(phase_gate: bool) -> list[str]:
    manifest_path = ROOT / "docs" / "validation_manifest.json"
    try:
        data = json.loads(manifest_path.read_text(encoding="utf-8"))
    except Exception as exc:
        return [f"invalid JSON in docs/validation_manifest.json: {exc}"]

    gates = data.get("gates")
    if not isinstance(gates, list) or not gates:
        return ["docs/validation_manifest.json must contain a non-empty 'gates' list"]

    errors = []
    seen_ids: set[str] = set()
    for gate in gates:
        gid = gate.get("id")
        status = gate.get("status")
        mandatory = gate.get("mandatory")
        if not gid or gid in seen_ids:
            errors.append(f"duplicate or missing gate id: {gid!r}")
            continue
        seen_ids.add(gid)
        if status not in ALLOWED_STATUSES:
            errors.append(f"gate {gid} has invalid status {status!r}")
        if phase_gate and mandatory and status != "PASS":
            errors.append(f"mandatory phase gate {gid} is {status} (must be PASS)")
    return errors


def main() -> int:
    parser = argparse.ArgumentParser(description="Validate VartaDB engineering governance.")
    parser.add_argument("--ci", action="store_true", help="Run CI structural & safety checks.")
    parser.add_argument(
        "--phase-gate",
        action="store_true",
        help="Fail closed unless all mandatory gates in validation_manifest.json are PASS.",
    )
    args = parser.parse_args()

    errors = []
    errors.extend(check_required_docs())
    errors.extend(check_forbid_unsafe())
    errors.extend(check_acyclic_workspace())
    errors.extend(check_manifest(phase_gate=args.phase_gate))

    if errors:
        for err in errors:
            print(f"ERROR: {err}", file=sys.stderr)
        return 1

    mode = "phase-gate" if args.phase_gate else "ci"
    print(f"Governance validation ({mode}): PASS")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
