#!/usr/bin/env python3
"""Positive & negative test suite for Wave 89 Track E immutable evidence sealing."""
from __future__ import annotations

import json
import os
import pathlib
import stat
import subprocess
import sys
import tempfile
import unittest

HERE = pathlib.Path(__file__).resolve().parent
CLI = HERE / "immutable_seal.py"
BENCH_WRAPPER = HERE / "run_benchmark_sealed.sh"
G6A_SEALER = HERE / "seal_g6a_evidence.py"

sys.path.insert(0, str(HERE))
import immutable_seal  # noqa: E402
import seal_g6a_evidence  # noqa: E402


def _make_executable(path: pathlib.Path, content: str) -> None:
    path.write_text(content, encoding="utf-8")
    path.chmod(path.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)


def _run_valid_pipeline(run_dir: pathlib.Path, run_id: str = "W89_TEST_001") -> dict:
    call_log: list[str] = []

    def step1() -> None:
        call_log.append("finish_workload")
        (run_dir / "workload.log").write_text("ops=100 errors=0\n", encoding="utf-8")

    def step2() -> None:
        call_log.append("graceful_terminate")
        (run_dir / "workload.log").write_text(
            "ops=100 errors=0\nVartaDB received SIGTERM\nVartaDB shutdown complete\n",
            encoding="utf-8",
        )

    def step3() -> None:
        call_log.append("drain_flush_logs")
        with (run_dir / "workload.log").open("rb") as fh:
            os.fsync(fh.fileno())

    def step4() -> None:
        call_log.append("power_restore")
        (run_dir / "power_restore.log").write_text("RESTORED\n", encoding="utf-8")

    def step5(status: str, reasons: list[str]) -> None:
        call_log.append("finalize_evidence")
        (run_dir / "provenance.txt").write_text(
            f"run_id={run_id}\nseal_mode=eight_step_immutable_v1\nfinished_at=2027-01-02T00:00:00Z exit_code=0\n",
            encoding="utf-8",
        )
        (run_dir / "master.key").write_bytes(b"secret-key-must-not-be-hashed")

    result = immutable_seal.execute_eight_step_seal(
        run_dir,
        run_id=run_id,
        finish_workload=step1,
        graceful_terminate=step2,
        drain_flush_logs=step3,
        power_restore=step4,
        finalize_evidence=step5,
        required_files=("workload.log", "power_restore.log", "provenance.txt"),
    )
    result["_call_log"] = call_log
    return result


class ImmutableSealTests(unittest.TestCase):
    def test_valid_eight_step_run_and_readonly_revalidation(self) -> None:
        with tempfile.TemporaryDirectory(prefix="varta_w89_seal_") as td:
            run_dir = pathlib.Path(td) / "run_ok"
            res = _run_valid_pipeline(run_dir)
            self.assertEqual(res["status"], "PASS", res)
            self.assertEqual(res["reasons"], [])
            self.assertEqual(
                res["_call_log"],
                [
                    "finish_workload",
                    "graceful_terminate",
                    "drain_flush_logs",
                    "power_restore",
                    "finalize_evidence",
                ],
            )
            self.assertEqual(
                [entry["step"] for entry in res["step_trace"]],
                list(immutable_seal.STEP_ORDER),
            )

            # Detached outputs exist and are excluded from SHA256SUMS.txt (along with master.key).
            sums_text = (run_dir / "SHA256SUMS.txt").read_text(encoding="utf-8")
            for excluded in ("SHA256SUMS.txt", "master.key", "validation_result.json", "validation_status.txt", "validation_receipt.json"):
                self.assertNotIn(excluded, sums_text)

            # Provenance contains no post-seal VALIDATION_STATUS line.
            prov_text = (run_dir / "provenance.txt").read_text(encoding="utf-8")
            self.assertNotIn("VALIDATION_STATUS=", prov_text)

            # Independent read-only CLI revalidation passes without altering any file digest.
            before = {p.name: immutable_seal.sha256_file(p) for p in sorted(run_dir.iterdir()) if p.is_file()}
            proc = subprocess.run(
                [
                    sys.executable,
                    str(CLI),
                    "revalidate",
                    str(run_dir),
                    "--expected-run-id",
                    "W89_TEST_001",
                    "--required-file",
                    "workload.log",
                ],
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(proc.returncode, 0, proc.stdout + proc.stderr)
            payload = json.loads(proc.stdout)
            self.assertEqual(payload["status"], "PASS")
            self.assertTrue(payload["receipt_verified"])
            after = {p.name: immutable_seal.sha256_file(p) for p in sorted(run_dir.iterdir()) if p.is_file()}
            self.assertEqual(before, after)

    def test_post_seal_append_and_mutation_detection(self) -> None:
        with tempfile.TemporaryDirectory(prefix="varta_w89_seal_") as td:
            run_dir = pathlib.Path(td) / "run_mut"
            res = _run_valid_pipeline(run_dir)
            self.assertEqual(res["status"], "PASS")

            # Simulate ST-03 / Track G / G6a post-manifest append.
            with (run_dir / "provenance.txt").open("a", encoding="utf-8") as fh:
                fh.write("VALIDATION_STATUS=PASS at 2027-01-02T00:00:05Z\n")

            reval = immutable_seal.revalidate_readonly(run_dir, expected_run_id="W89_TEST_001")
            self.assertEqual(reval["status"], "FAIL")
            joined = "\n".join(reval["reasons"])
            self.assertIn("checksum mismatch: provenance.txt", joined)
            self.assertIn("provenance_sha256 mismatch", joined)

    def test_missing_file_detection(self) -> None:
        with tempfile.TemporaryDirectory(prefix="varta_w89_seal_") as td:
            run_dir = pathlib.Path(td) / "run_missing"
            res = _run_valid_pipeline(run_dir)
            self.assertEqual(res["status"], "PASS")

            (run_dir / "workload.log").unlink()
            reval = immutable_seal.revalidate_readonly(
                run_dir,
                expected_run_id="W89_TEST_001",
                required_files=("workload.log",),
            )
            self.assertEqual(reval["status"], "FAIL")
            self.assertIn("missing file referenced by SHA256SUMS.txt: workload.log", "\n".join(reval["reasons"]))

    def test_missing_mandatory_file_from_manifest(self) -> None:
        with tempfile.TemporaryDirectory(prefix="varta_w89_seal_") as td:
            run_dir = pathlib.Path(td) / "run_missing_req"
            _run_valid_pipeline(run_dir)
            reval = immutable_seal.revalidate_readonly(
                run_dir,
                required_files=("workload.log", "nonexistent_required.log"),
            )
            self.assertEqual(reval["status"], "FAIL")
            self.assertIn("manifest missing mandatory file: nonexistent_required.log", "\n".join(reval["reasons"]))

    def test_corrupted_receipt_detection(self) -> None:
        with tempfile.TemporaryDirectory(prefix="varta_w89_seal_") as td:
            run_dir = pathlib.Path(td) / "run_corrupt_receipt"
            _run_valid_pipeline(run_dir)
            (run_dir / "validation_receipt.json").write_text("{corrupt", encoding="utf-8")

            reval = immutable_seal.revalidate_readonly(run_dir)
            self.assertEqual(reval["status"], "FAIL")
            self.assertFalse(reval["receipt_verified"])
            self.assertIn("corrupt validation_receipt.json", "\n".join(reval["reasons"]))

    def test_receipt_hash_binding_mismatch_and_out_of_order_trace(self) -> None:
        with tempfile.TemporaryDirectory(prefix="varta_w89_seal_") as td:
            run_dir = pathlib.Path(td) / "run_bad_receipt"
            _run_valid_pipeline(run_dir)
            receipt_path = run_dir / "validation_receipt.json"
            receipt = json.loads(receipt_path.read_text(encoding="utf-8"))
            receipt["sha256sums_sha256"] = "0" * 64
            receipt["step_trace"][0], receipt["step_trace"][1] = receipt["step_trace"][1], receipt["step_trace"][0]
            receipt_path.write_text(json.dumps(receipt, indent=2) + "\n", encoding="utf-8")

            reval = immutable_seal.revalidate_readonly(run_dir)
            self.assertEqual(reval["status"], "FAIL")
            joined = "\n".join(reval["reasons"])
            self.assertIn("sha256sums_sha256 mismatch", joined)
            self.assertIn("step_trace out of order", joined)

    def test_duplicate_manifest_entries_rejected(self) -> None:
        with tempfile.TemporaryDirectory(prefix="varta_w89_seal_") as td:
            run_dir = pathlib.Path(td) / "run_dup"
            _run_valid_pipeline(run_dir)
            sums_p = run_dir / "SHA256SUMS.txt"
            lines = sums_p.read_text(encoding="utf-8").splitlines()
            dup_line = next(ln for ln in lines if ln.endswith("./workload.log"))
            sums_p.write_text("\n".join(lines + [dup_line]) + "\n", encoding="utf-8")

            ver = immutable_seal.verify_manifest(run_dir)
            self.assertFalse(ver["ok"])
            self.assertIn("duplicate manifest entry in SHA256SUMS.txt: workload.log", "\n".join(ver["reasons"]))

    def test_path_traversal_and_unsafe_manifest_entries_rejected(self) -> None:
        with tempfile.TemporaryDirectory(prefix="varta_w89_seal_") as td:
            run_dir = pathlib.Path(td) / "run_trav"
            _run_valid_pipeline(run_dir)
            sums_p = run_dir / "SHA256SUMS.txt"
            fake_hash = "a" * 64
            bad_lines = [
                f"{fake_hash}  ../escape.txt",
                f"{fake_hash}  ./sub/../../escape2.txt",
                f"{fake_hash}  /etc/passwd",
                f"{fake_hash}  ..\\win_escape.txt",
                f"{fake_hash}  ./validation_status.txt",
            ]
            sums_p.write_text(sums_p.read_text(encoding="utf-8") + "\n".join(bad_lines) + "\n", encoding="utf-8")

            ver = immutable_seal.verify_manifest(run_dir)
            self.assertFalse(ver["ok"])
            joined = "\n".join(ver["reasons"])
            self.assertIn("unsafe path", joined)
            self.assertIn("../escape.txt", joined)
            self.assertIn("./sub/../../escape2.txt", joined)
            self.assertIn("/etc/passwd", joined)
            self.assertIn("win_escape.txt", joined)
            self.assertIn("detached output must not appear in SHA256SUMS.txt", joined)

    def test_interrupted_and_failed_execution_fails_closed(self) -> None:
        with tempfile.TemporaryDirectory(prefix="varta_w89_seal_") as td:
            run_dir = pathlib.Path(td) / "run_interrupted"
            cleaned: list[str] = []

            def interrupted_workload() -> None:
                (run_dir / "workload.log").write_text("partial...\n", encoding="utf-8")
                raise KeyboardInterrupt("simulated SIGINT")

            def terminate() -> None:
                cleaned.append("terminate")

            def drain() -> None:
                cleaned.append("drain")

            def restore() -> None:
                cleaned.append("restore")

            def finalize(status: str, reasons: list[str]) -> None:
                cleaned.append(f"finalize:{status}")
                (run_dir / "provenance.txt").write_text(
                    f"run_id=W89_INT_001\nstatus_at_finalize={status}\n",
                    encoding="utf-8",
                )

            res = immutable_seal.execute_eight_step_seal(
                run_dir,
                run_id="W89_INT_001",
                finish_workload=interrupted_workload,
                graceful_terminate=terminate,
                drain_flush_logs=drain,
                power_restore=restore,
                finalize_evidence=finalize,
                required_files=("workload.log", "provenance.txt"),
            )
            self.assertEqual(res["status"], "INTERRUPTED")
            self.assertEqual(cleaned, ["terminate", "drain", "restore", "finalize:INTERRUPTED"])
            self.assertEqual((run_dir / "validation_status.txt").read_text(encoding="utf-8").strip(), "INTERRUPTED")

            # Read-only revalidation MUST fail closed (non-zero exit code).
            proc = subprocess.run(
                [sys.executable, str(CLI), "revalidate", str(run_dir), "--expected-run-id", "W89_INT_001"],
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(proc.returncode, 1)
            reval = json.loads(proc.stdout)
            self.assertEqual(reval["status"], "INTERRUPTED")

    def test_symlink_rejected_in_manifest_verification(self) -> None:
        with tempfile.TemporaryDirectory(prefix="varta_w89_seal_") as td:
            base = pathlib.Path(td)
            outside = base / "outside.txt"
            outside.write_text("outside data\n", encoding="utf-8")
            run_dir = base / "run_sym"
            _run_valid_pipeline(run_dir)
            sym = run_dir / "evil_link.txt"
            sym.symlink_to(outside)
            sums_p = run_dir / "SHA256SUMS.txt"
            sums_p.write_text(
                sums_p.read_text(encoding="utf-8")
                + f"{immutable_seal.sha256_file(outside)}  ./evil_link.txt\n",
                encoding="utf-8",
            )
            ver = immutable_seal.verify_manifest(run_dir)
            self.assertFalse(ver["ok"])
            self.assertIn("symlink entry rejected", "\n".join(ver["reasons"]))

    def test_trackg_sealed_benchmark_wrapper_template(self) -> None:
        syntax = subprocess.run(["bash", "-n", str(BENCH_WRAPPER)], capture_output=True, text=True, check=False)
        self.assertEqual(syntax.returncode, 0, syntax.stderr)

        with tempfile.TemporaryDirectory(prefix="varta_w89_bench_") as td:
            run_dir = pathlib.Path(td) / "trackg"
            env = os.environ.copy()
            env.update(
                {
                    "BENCH_RUN_DIR": str(run_dir),
                    "BENCH_RUN_ID": "TRACKG_T_001",
                    "BENCH_CMD": "echo benchmark_ok",
                    "VARTA_PYTHON": sys.executable,
                }
            )
            proc = subprocess.run(["bash", str(BENCH_WRAPPER)], env=env, capture_output=True, text=True, check=False)
            self.assertEqual(proc.returncode, 0, proc.stdout + proc.stderr)
            self.assertIn("TRACKG_ALL_PASS", (run_dir / "progress.log").read_text(encoding="utf-8"))
            self.assertEqual((run_dir / "validation_status.txt").read_text(encoding="utf-8").strip(), "PASS")

            reval = immutable_seal.revalidate_readonly(
                run_dir,
                expected_run_id="TRACKG_T_001",
                required_files=("progress.log", "benchmark.log", "provenance.txt"),
            )
            self.assertEqual(reval["status"], "PASS", reval)

    def test_g6a_sealer_waits_for_sigterm_before_sealing_phase2_log(self) -> None:
        with tempfile.TemporaryDirectory(prefix="varta_w89_g6a_") as td:
            base = pathlib.Path(td)
            srv_script = base / "mock_server.py"
            _make_executable(
                srv_script,
                """#!/usr/bin/env python3
import signal, sys, time
print("VartaDB listening on 127.0.0.1:17443", flush=True)
def handle_term(signum, frame):
    print("VartaDB received SIGTERM; initiating graceful shutdown (timeout=10s)", flush=True)
    time.sleep(0.1)
    print("VartaDB shutdown complete: http_drained=1 http_forced=0 http_clean=true pg_drained=3 pg_forced=0 engines=1", flush=True)
    sys.exit(0)
signal.signal(signal.SIGTERM, handle_term)
while True:
    time.sleep(0.05)
""",
            )
            cli_script = base / "mock_client.py"
            _make_executable(
                cli_script,
                """#!/usr/bin/env python3
print("go_phase2_restart: OK", flush=True)
""",
            )
            ev_dir = base / "evidence"
            res = seal_g6a_evidence.run_and_seal_server_phase(
                ev_dir,
                run_id="G6A_T_001",
                server_cmd=[sys.executable, str(srv_script)],
                client_cmd=[sys.executable, str(cli_script)],
                startup_delay_secs=0.2,
                shutdown_timeout_secs=5.0,
            )
            self.assertEqual(res["status"], "PASS", res)
            phase2_log = (ev_dir / "vartadb_server_phase2.log").read_text(encoding="utf-8")
            self.assertIn("VartaDB received SIGTERM", phase2_log)
            self.assertIn("VartaDB shutdown complete:", phase2_log)

            # Confirm the manifest hash matches the FULL phase2 log (including shutdown lines).
            reval = immutable_seal.revalidate_readonly(
                ev_dir,
                expected_run_id="G6A_T_001",
                required_files=("vartadb_server_phase2.log", "go_phase2_restart.log", "PROVENANCE.txt"),
                primary_provenance_file="PROVENANCE.txt",
            )
            self.assertEqual(reval["status"], "PASS", reval)


if __name__ == "__main__":
    unittest.main()
