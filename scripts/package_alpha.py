#!/usr/bin/env python3
"""Generate reproducible v0.1.0-alpha SHA-256 checksums and CycloneDX-style SBOM JSON."""

from __future__ import annotations

import hashlib
import json
import subprocess
import sys
from datetime import datetime, timezone
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(65536), b""):
            h.update(chunk)
    return h.hexdigest()


def main() -> int:
    dist_dir = ROOT / "target" / "release-dist"
    dist_dir.mkdir(parents=True, exist_ok=True)

    meta_raw = subprocess.check_output(
        ["cargo", "metadata", "--format-version", "1"],
        cwd=ROOT,
        text=True,
    )
    meta = json.loads(meta_raw)

    components = []
    for pkg in sorted(meta.get("packages", []), key=lambda p: (p["name"], p["version"])):
        components.append(
            {
                "type": "library",
                "name": pkg["name"],
                "version": pkg["version"],
                "license": pkg.get("license") or "UNKNOWN",
            }
        )

    sbom = {
        "bomFormat": "CycloneDX",
        "specVersion": "1.5",
        "version": 1,
        "metadata": {
            "timestamp": datetime.now(timezone.utc).isoformat(),
            "component": {
                "type": "application",
                "name": "vartadb",
                "version": "0.1.0-alpha",
            },
        },
        "components": components,
    }
    sbom_path = dist_dir / "vartadb-0.1.0-alpha-sbom.cdx.json"
    sbom_path.write_text(json.dumps(sbom, indent=2) + "\n", encoding="utf-8")

    checksum_lines = [f"{sha256_file(sbom_path)}  {sbom_path.name}"]
    bin_path = ROOT / "target" / "release" / "vartadb"
    if bin_path.exists():
        checksum_lines.append(f"{sha256_file(bin_path)}  {bin_path.name}")

    sums_path = dist_dir / "SHA256SUMS"
    sums_path.write_text("\n".join(checksum_lines) + "\n", encoding="utf-8")
    print(f"Wrote {sbom_path} ({len(components)} components) and {sums_path}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
