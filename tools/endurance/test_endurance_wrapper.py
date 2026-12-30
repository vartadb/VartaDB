#!/usr/bin/env python3
"""Deterministic positive & negative tests for Wave 88 Track I endurance wrapper & validator."""
from __future__ import annotations

import hashlib
import json
import os
import pathlib
import stat
import subprocess
import sys
import tempfile
import unittest

HERE = pathlib.Path(__file__).resolve().parent
WRAPPER = HERE / "run_endurance.sh"
VALIDATOR = HERE / "validate_endurance_run.py"

sys.path.insert(0, str(HERE))
import validate_endurance_run  # noqa: E402

SRC_SHA = "8877c1f18dd61e14d338199cd834122591649c10"
BIN_SHA = "cda4528654824f65949955136bf3b4217e51632b1a72c325af00123f64165dfa"
DURATION = 60.0
EXPECTED_SUM = 100000


def _sha256_file(path: pathlib.Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def _write_sha256sums(run_dir: pathlib.Path) -> None:
    excluded = {
        "SHA256SUMS.txt",
        "master.key",
        "validation_result.json",
        "validation_status.txt",
        "validation_receipt.json",
    }
    entries = []
    for p in sorted(run_dir.rglob("*")):
        if not p.is_file() or p.name in excluded:
            continue
        rel = p.relative_to(run_dir).as_posix()
        entries.append(f"{_sha256_file(p)}  ./{rel}")
    (run_dir / "SHA256SUMS.txt").write_text("\n".join(entries) + "\n", encoding="utf-8")


def _create_valid_run_dir(base: pathlib.Path) -> pathlib.Path:
    run_dir = base / "run_valid"
    run_dir.mkdir(parents=True)
    (run_dir / "provenance.txt").write_text(
        "\n".join(
            [
                "run_id=ST03_TEST_001",
                f"source_sha={SRC_SHA}",
                f"binary_sha256={BIN_SHA}",
                "profile=ST-03",
                f"duration_secs={int(DURATION)}",
                "seal_mode=two_phase_immutable_v1",
                "started_at=2026-12-30T14:00:00Z",
                "finished_at=2026-12-30T14:01:00Z exit_code=0",
            ]
        )
        + "\n",
        encoding="utf-8",
    )
    (run_dir / "exit_code").write_text("0\n", encoding="utf-8")
    (run_dir / "soak.log").write_text(
        json.dumps(
            {
                "kind": "summary",
                "duration_secs": DURATION,
                "ops": 300,
                "errors": 0,
                "invariant_preserved": True,
            }
        )
        + "\n",
        encoding="utf-8",
    )
    (run_dir / "metrics.jsonl").write_text(
        "\n".join(
            [
                json.dumps({"ts": "2026-12-30T14:00:00Z", "rss_kib": 10000}),
                json.dumps({"ts": "2026-12-30T14:00:30Z", "rss_kib": 10200}),
                json.dumps({"ts": "2026-12-30T14:01:00Z", "rss_kib": 10300}),
            ]
        )
        + "\n",
        encoding="utf-8",
    )
    (run_dir / "ack_ledger.csv").write_text(
        f"100,{EXPECTED_SUM}\n200,{EXPECTED_SUM}\n300,{EXPECTED_SUM}\n",
        encoding="utf-8",
    )
    (run_dir / "post_inspect.log").write_text(
        "manifest_version=4\nencrypted=true\nstatus=ok\n",
        encoding="utf-8",
    )
    (run_dir / "master.key").write_bytes(b"secret-key-bytes-not-hashed")
    _write_sha256sums(run_dir)
    return run_dir


def _run_validator_cli(run_dir: pathlib.Path, bin_sha: str = BIN_SHA, duration: float = DURATION):
    proc = subprocess.run(
        [sys.executable, str(VALIDATOR), str(run_dir), SRC_SHA, bin_sha, str(duration)],
        capture_output=True,
        text=True,
        check=False,
    )
    payload = json.loads(proc.stdout)
    return proc.returncode, payload


def _make_executable(path: pathlib.Path, content: str) -> None:
    path.write_text(content, encoding="utf-8")
    path.chmod(path.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)


class EnduranceValidatorTests(unittest.TestCase):
    def test_valid_run_passes_initial_and_readonly_revalidation(self) -> None:
        with tempfile.TemporaryDirectory(prefix="varta_endurance_t_") as td:
            run_dir = _create_valid_run_dir(pathlib.Path(td))
            rc1, payload1 = _run_validator_cli(run_dir)
            self.assertEqual(rc1, 0, payload1)
            self.assertEqual(payload1["status"], "PASS")
            self.assertEqual(payload1["reasons"], [])

            # Subsequent read-only re-validation must remain identical and pass.
            rc2, payload2 = _run_validator_cli(run_dir)
            self.assertEqual(rc2, 0, payload2)
            self.assertEqual(payload2["status"], "PASS")
            self.assertEqual(payload2["provenance_sha256"], payload1["provenance_sha256"])

    def test_post_checksum_mutation_of_provenance_fails_closed(self) -> None:
        with tempfile.TemporaryDirectory(prefix="varta_endurance_t_") as td:
            run_dir = _create_valid_run_dir(pathlib.Path(td))
            with (run_dir / "provenance.txt").open("a", encoding="utf-8") as fh:
                fh.write("VALIDATION_STATUS=PASS at 2026-12-30T14:01:05Z\n")

            rc, payload = _run_validator_cli(run_dir)
            self.assertEqual(rc, 1)
            self.assertEqual(payload["status"], "FAIL")
            joined = "\n".join(payload["reasons"])
            self.assertIn("checksum mismatch: provenance.txt", joined)
            self.assertIn("VALIDATION_STATUS appended", joined)

    def test_validation_status_in_provenance_fails_even_if_rehashed(self) -> None:
        with tempfile.TemporaryDirectory(prefix="varta_endurance_t_") as td:
            run_dir = _create_valid_run_dir(pathlib.Path(td))
            with (run_dir / "provenance.txt").open("a", encoding="utf-8") as fh:
                fh.write("VALIDATION_STATUS=PASS at 2026-12-30T14:01:05Z\n")
            _write_sha256sums(run_dir)

            rc, payload = _run_validator_cli(run_dir)
            self.assertEqual(rc, 1)
            self.assertEqual(payload["status"], "FAIL")
            self.assertIn("VALIDATION_STATUS appended", "\n".join(payload["reasons"]))

    def test_exit_code_zero_with_errors_one_fails_closed(self) -> None:
        with tempfile.TemporaryDirectory(prefix="varta_endurance_t_") as td:
            run_dir = _create_valid_run_dir(pathlib.Path(td))
            (run_dir / "soak.log").write_text(
                json.dumps(
                    {
                        "kind": "summary",
                        "duration_secs": DURATION,
                        "ops": 300,
                        "errors": 1,
                        "invariant_preserved": True,
                    }
                )
                + "\n",
                encoding="utf-8",
            )
            _write_sha256sums(run_dir)

            rc, payload = _run_validator_cli(run_dir)
            self.assertEqual(rc, 1)
            self.assertEqual(payload["status"], "FAIL")
            self.assertIn("transaction errors=1", "\n".join(payload["reasons"]))

    def test_missing_final_summary_fails_closed(self) -> None:
        with tempfile.TemporaryDirectory(prefix="varta_endurance_t_") as td:
            run_dir = _create_valid_run_dir(pathlib.Path(td))
            (run_dir / "soak.log").write_text("starting soak...\nstill running...\n", encoding="utf-8")
            _write_sha256sums(run_dir)

            rc, payload = _run_validator_cli(run_dir)
            self.assertEqual(rc, 1)
            self.assertEqual(payload["status"], "FAIL")
            self.assertIn("missing final summary JSON", "\n".join(payload["reasons"]))

    def test_incomplete_duration_fails_closed(self) -> None:
        with tempfile.TemporaryDirectory(prefix="varta_endurance_t_") as td:
            run_dir = _create_valid_run_dir(pathlib.Path(td))
            (run_dir / "soak.log").write_text(
                json.dumps(
                    {
                        "kind": "summary",
                        "duration_secs": 30.0,
                        "ops": 300,
                        "errors": 0,
                        "invariant_preserved": True,
                    }
                )
                + "\n",
                encoding="utf-8",
            )
            _write_sha256sums(run_dir)

            rc, payload = _run_validator_cli(run_dir)
            self.assertEqual(rc, 1)
            self.assertEqual(payload["status"], "PARTIAL")
            self.assertIn("incomplete duration_secs=30.0", "\n".join(payload["reasons"]))

    def test_heartbeat_gap_over_120s_fails_closed(self) -> None:
        with tempfile.TemporaryDirectory(prefix="varta_endurance_t_") as td:
            run_dir = _create_valid_run_dir(pathlib.Path(td))
            (run_dir / "metrics.jsonl").write_text(
                "\n".join(
                    [
                        json.dumps({"ts": "2026-12-30T14:00:00Z", "rss_kib": 10000}),
                        json.dumps({"ts": "2026-12-30T14:02:30Z", "rss_kib": 10200}),
                    ]
                )
                + "\n",
                encoding="utf-8",
            )
            _write_sha256sums(run_dir)

            rc, payload = _run_validator_cli(run_dir)
            self.assertEqual(rc, 1)
            self.assertEqual(payload["status"], "INTERRUPTED")
            self.assertGreater(payload["max_gap_secs"], 120.0)
            self.assertIn("host heartbeat gap=150s > 120s", "\n".join(payload["reasons"]))

    def test_broken_aggregate_invariant_fails_closed(self) -> None:
        with tempfile.TemporaryDirectory(prefix="varta_endurance_t_") as td:
            run_dir = _create_valid_run_dir(pathlib.Path(td))
            (run_dir / "ack_ledger.csv").write_text(
                f"100,{EXPECTED_SUM}\n200,{EXPECTED_SUM - 1}\n300,{EXPECTED_SUM}\n",
                encoding="utf-8",
            )
            _write_sha256sums(run_dir)

            rc, payload = _run_validator_cli(run_dir)
            self.assertEqual(rc, 1)
            self.assertEqual(payload["status"], "FAIL")
            self.assertIn("ack_ledger.csv aggregate sum != 100000", "\n".join(payload["reasons"]))

    def test_failed_encrypted_reopen_fails_closed(self) -> None:
        with tempfile.TemporaryDirectory(prefix="varta_endurance_t_") as td:
            run_dir = _create_valid_run_dir(pathlib.Path(td))
            (run_dir / "post_inspect.log").write_text(
                "INSPECT_FALLBACK_CHECK_SOAK_LOG\n",
                encoding="utf-8",
            )
            _write_sha256sums(run_dir)

            rc, payload = _run_validator_cli(run_dir)
            self.assertEqual(rc, 1)
            self.assertEqual(payload["status"], "FAIL")
            self.assertIn("encrypted reopen verification failed", "\n".join(payload["reasons"]))

    def test_corrupt_validation_receipt_fails_closed(self) -> None:
        with tempfile.TemporaryDirectory(prefix="varta_endurance_t_") as td:
            run_dir = _create_valid_run_dir(pathlib.Path(td))
            (run_dir / "validation_receipt.json").write_text("{not-json", encoding="utf-8")

            rc, payload = _run_validator_cli(run_dir)
            self.assertEqual(rc, 1)
            self.assertEqual(payload["status"], "FAIL")
            self.assertIn("corrupt validation_receipt.json", "\n".join(payload["reasons"]))

    def test_receipt_provenance_sha_mismatch_fails_closed(self) -> None:
        with tempfile.TemporaryDirectory(prefix="varta_endurance_t_") as td:
            run_dir = _create_valid_run_dir(pathlib.Path(td))
            rc, payload = _run_validator_cli(run_dir)
            self.assertEqual(rc, 0)
            (run_dir / "validation_result.json").write_text(json.dumps(payload), encoding="utf-8")
            (run_dir / "validation_status.txt").write_text("PASS\n", encoding="utf-8")
            (run_dir / "validation_receipt.json").write_text(
                json.dumps(
                    {
                        "schema_version": 1,
                        "run_id": "ST03_TEST_001",
                        "status": "PASS",
                        "sha256sums_sha256": _sha256_file(run_dir / "SHA256SUMS.txt"),
                        "provenance_sha256": "0" * 64,
                        "validation_result_sha256": _sha256_file(run_dir / "validation_result.json"),
                        "validation_status_sha256": _sha256_file(run_dir / "validation_status.txt"),
                    }
                ),
                encoding="utf-8",
            )

            rc2, payload2 = _run_validator_cli(run_dir)
            self.assertEqual(rc2, 1)
            self.assertEqual(payload2["status"], "FAIL")
            self.assertIn("provenance_sha256 mismatch", "\n".join(payload2["reasons"]))

    def test_missing_mandatory_file_from_manifest_fails_closed(self) -> None:
        with tempfile.TemporaryDirectory(prefix="varta_endurance_t_") as td:
            run_dir = _create_valid_run_dir(pathlib.Path(td))
            lines = [
                ln
                for ln in (run_dir / "SHA256SUMS.txt").read_text(encoding="utf-8").splitlines()
                if not ln.endswith("./provenance.txt")
            ]
            (run_dir / "SHA256SUMS.txt").write_text("\n".join(lines) + "\n", encoding="utf-8")

            rc, payload = _run_validator_cli(run_dir)
            self.assertEqual(rc, 1)
            self.assertEqual(payload["status"], "FAIL")
            self.assertIn("SHA256SUMS.txt missing mandatory file: provenance.txt", "\n".join(payload["reasons"]))

    def test_wrapper_syntax_check(self) -> None:
        proc = subprocess.run(["bash", "-n", str(WRAPPER)], capture_output=True, text=True, check=False)
        self.assertEqual(proc.returncode, 0, proc.stderr)

    def _run_simulated_wrapper(self, base: pathlib.Path, soak_body: str, inspect_body: str, duration: int = 2):
        lab = base / "lab"
        runs = lab / "runs"
        bin_dir = lab / "bin"
        bin_dir.mkdir(parents=True)

        soak_bin = bin_dir / "mock_soak"
        _make_executable(soak_bin, soak_body)
        soak_sha = _sha256_file(soak_bin)

        varta_bin = bin_dir / "mock_vartadb"
        _make_executable(varta_bin, inspect_body)

        run_id = "SIM_ENDURANCE_TEST"
        env = os.environ.copy()
        env.update(
            {
                "VARTA_ENDURANCE_LAB": str(lab),
                "VARTA_ENDURANCE_BIN_DIR": str(bin_dir),
                "VARTA_ENDURANCE_RUNS_DIR": str(runs),
                "VARTA_ENDURANCE_RUN_ID": run_id,
                "VARTA_ENDURANCE_SOURCE_SHA": SRC_SHA,
                "VARTA_ENDURANCE_SOAK_BIN": str(soak_bin),
                "VARTA_ENDURANCE_SOAK_BIN_SHA256": soak_sha,
                "VARTA_ENDURANCE_VARTADB_BIN": str(varta_bin),
                "VARTA_ENDURANCE_VALIDATOR_SCRIPT": str(VALIDATOR),
                "VARTA_ENDURANCE_PYTHON": sys.executable,
                "VARTA_ENDURANCE_DURATION_SECS": str(duration),
                "VARTA_ENDURANCE_HEARTBEAT_INTERVAL_SECS": "1",
                "VARTA_ENDURANCE_SKIP_POWER_MGMT": "1",
                "VARTA_ENDURANCE_SKIP_PGREP_CHECK": "1",
                "VARTA_ENDURANCE_ACTIVE_RUN_ID_FILE": str(lab / "active.txt"),
                "VARTA_ENDURANCE_LOCKFILE": str(lab / "test.lock"),
            }
        )
        proc = subprocess.run(["bash", str(WRAPPER)], env=env, capture_output=True, text=True, check=False)
        return proc, runs / run_id, soak_sha

    def test_wrapper_end_to_end_sealing_order_and_readonly_revalidation(self) -> None:
        soak_body = """#!/usr/bin/env bash
set -euo pipefail
mkdir -p "$VARTA_ENDURANCE_DB_DIR"
printf 'secret-key' > "$VARTA_ENDURANCE_KEY_PATH"
printf '10,100000\\n20,100000\\n' > "$VARTA_ENDURANCE_ACK_LEDGER_PATH"
sleep 1
echo '{"kind":"summary","duration_secs":2.0,"ops":20,"errors":0,"invariant_preserved":true}'
"""
        inspect_body = """#!/usr/bin/env bash
echo 'manifest_version=4'
echo 'encrypted=true'
"""
        with tempfile.TemporaryDirectory(prefix="varta_endurance_e2e_") as td:
            proc, run_dir, soak_sha = self._run_simulated_wrapper(pathlib.Path(td), soak_body, inspect_body)
            self.assertEqual(proc.returncode, 0, f"stdout={proc.stdout}\nstderr={proc.stderr}")

            # Phase 2 outputs exist and agree.
            self.assertEqual((run_dir / "validation_status.txt").read_text(encoding="utf-8").strip(), "PASS")
            vr = json.loads((run_dir / "validation_result.json").read_text(encoding="utf-8"))
            self.assertEqual(vr["status"], "PASS")
            self.assertEqual(vr["reasons"], [])
            receipt = json.loads((run_dir / "validation_receipt.json").read_text(encoding="utf-8"))
            self.assertEqual(receipt["status"], "PASS")
            self.assertEqual(receipt["provenance_sha256"], _sha256_file(run_dir / "provenance.txt"))
            self.assertEqual(receipt["sha256sums_sha256"], _sha256_file(run_dir / "SHA256SUMS.txt"))
            self.assertEqual(receipt["validation_result_sha256"], _sha256_file(run_dir / "validation_result.json"))
            self.assertEqual(receipt["validation_status_sha256"], _sha256_file(run_dir / "validation_status.txt"))

            # provenance.txt must NOT contain VALIDATION_STATUS= and must end with finished_at=... exit_code=0.
            prov_lines = (run_dir / "provenance.txt").read_text(encoding="utf-8").splitlines()
            self.assertFalse(any(ln.startswith("VALIDATION_STATUS=") for ln in prov_lines))
            self.assertTrue(prov_lines[-1].startswith("finished_at=") and prov_lines[-1].endswith(" exit_code=0"))

            # SHA256SUMS.txt must NOT include master.key or Phase 2 validation outputs.
            sums_text = (run_dir / "SHA256SUMS.txt").read_text(encoding="utf-8")
            self.assertNotIn("master.key", sums_text)
            self.assertNotIn("validation_result.json", sums_text)
            self.assertNotIn("validation_status.txt", sums_text)
            self.assertNotIn("validation_receipt.json", sums_text)

            # Subsequent read-only validation MUST pass with rc=0.
            rc_ro, payload_ro = _run_validator_cli(run_dir, bin_sha=soak_sha, duration=2.0)
            self.assertEqual(rc_ro, 0, payload_ro)
            self.assertEqual(payload_ro["status"], "PASS")
            self.assertEqual(payload_ro["reasons"], [])

            # Mutating provenance.txt afterward MUST fail closed on read-only validation.
            with (run_dir / "provenance.txt").open("a", encoding="utf-8") as fh:
                fh.write("VALIDATION_STATUS=PASS at 2026-12-30T14:05:00Z\n")
            rc_mut, payload_mut = _run_validator_cli(run_dir, bin_sha=soak_sha, duration=2.0)
            self.assertEqual(rc_mut, 1)
            self.assertEqual(payload_mut["status"], "FAIL")

    def test_wrapper_end_to_end_fails_closed_on_soak_errors_without_mutating_provenance(self) -> None:
        soak_body = """#!/usr/bin/env bash
set -euo pipefail
mkdir -p "$VARTA_ENDURANCE_DB_DIR"
printf 'secret-key' > "$VARTA_ENDURANCE_KEY_PATH"
printf '10,100000\\n' > "$VARTA_ENDURANCE_ACK_LEDGER_PATH"
sleep 1
echo '{"kind":"summary","duration_secs":2.0,"ops":10,"errors":1,"invariant_preserved":true}'
"""
        inspect_body = """#!/usr/bin/env bash
echo 'manifest_version=4'
echo 'encrypted=true'
"""
        with tempfile.TemporaryDirectory(prefix="varta_endurance_e2e_fail_") as td:
            proc, run_dir, _ = self._run_simulated_wrapper(pathlib.Path(td), soak_body, inspect_body)
            self.assertEqual(proc.returncode, 1)
            self.assertEqual((run_dir / "validation_status.txt").read_text(encoding="utf-8").strip(), "FAIL")

            # provenance.txt must remain sealed and unmutated even on FAIL.
            prov_lines = (run_dir / "provenance.txt").read_text(encoding="utf-8").splitlines()
            self.assertFalse(any(ln.startswith("VALIDATION_STATUS=") for ln in prov_lines))
            receipt = json.loads((run_dir / "validation_receipt.json").read_text(encoding="utf-8"))
            self.assertEqual(receipt["status"], "FAIL")
            self.assertEqual(receipt["provenance_sha256"], _sha256_file(run_dir / "provenance.txt"))
            self.assertEqual(receipt["sha256sums_sha256"], _sha256_file(run_dir / "SHA256SUMS.txt"))


if __name__ == "__main__":
    unittest.main()
