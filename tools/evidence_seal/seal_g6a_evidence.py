#!/usr/bin/env python3
"""Reference hardened G6a Phase 2 evidence sealer (Wave 89 Track E).

Prevents the historical Wave 80/88 G6a post-manifest append defect where
``go-client-qual.yml`` computed ``SHA256SUMS.txt`` while Phase 2 ``SRV_PID`` was
still alive, causing the final 176 bytes of graceful ``SIGTERM`` shutdown logs to
be appended to ``vartadb_server_phase2.log`` AFTER sealing.

Uses ``execute_eight_step_seal`` to guarantee:
  1. Client workload finishes against the live server
  2. Server receives SIGTERM and is fully reaped BEFORE sealing
  3. ``vartadb_server_phase2.log`` is flushed and fsynced
  4. Optional power-restore hook runs
  5. ``PROVENANCE.txt`` / summary metadata finalized
  6. Atomic ``SHA256SUMS.txt`` written
  7. Detached ``validation_result.json``, ``validation_status.txt``, ``validation_receipt.json`` written
  8. Independent read-only revalidation confirms zero post-seal mutation
"""
from __future__ import annotations

import argparse
import datetime
import json
import os
import pathlib
import shlex
import signal
import subprocess
import sys
import time
from typing import Any, Dict, List, Optional, Sequence

HERE = pathlib.Path(__file__).resolve().parent
if str(HERE) not in sys.path:
    sys.path.insert(0, str(HERE))

from immutable_seal import execute_eight_step_seal, sha256_file  # noqa: E402


def _utc_now() -> str:
    return datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def run_and_seal_server_phase(
    evidence_dir: pathlib.Path,
    *,
    run_id: str,
    server_cmd: Sequence[str],
    client_cmd: Sequence[str],
    startup_delay_secs: float = 0.25,
    shutdown_timeout_secs: float = 10.0,
    server_log_name: str = "vartadb_server_phase2.log",
    client_log_name: str = "go_phase2_restart.log",
    provenance_name: str = "PROVENANCE.txt",
) -> Dict[str, Any]:
    """Run a server + client phase and seal evidence ONLY after graceful server exit."""
    root = evidence_dir.resolve()
    root.mkdir(parents=True, exist_ok=True)
    server_log_path = root / server_log_name
    client_log_path = root / client_log_name
    prov_path = root / provenance_name

    srv_fh = server_log_path.open("wb")
    cli_fh = client_log_path.open("wb")
    srv_proc: Optional[subprocess.Popen[bytes]] = None
    client_rc: Optional[int] = None
    server_rc: Optional[int] = None
    forced_kill = False

    def step1_finish_workload() -> None:
        nonlocal srv_proc, client_rc
        srv_proc = subprocess.Popen(
            list(server_cmd),
            stdout=srv_fh,
            stderr=subprocess.STDOUT,
        )
        time.sleep(startup_delay_secs)
        if srv_proc.poll() is not None:
            raise RuntimeError(f"server exited prematurely with rc={srv_proc.returncode}")
        cli_proc = subprocess.run(
            list(client_cmd),
            stdout=cli_fh,
            stderr=subprocess.STDOUT,
            check=False,
        )
        client_rc = cli_proc.returncode
        if client_rc != 0:
            raise RuntimeError(f"client workload exited with rc={client_rc}")

    def step2_graceful_terminate() -> None:
        nonlocal server_rc, forced_kill
        if srv_proc is None:
            return
        if srv_proc.poll() is None:
            srv_proc.send_signal(signal.SIGTERM)
            try:
                server_rc = srv_proc.wait(timeout=shutdown_timeout_secs)
            except subprocess.TimeoutExpired:
                forced_kill = True
                srv_proc.kill()
                server_rc = srv_proc.wait(timeout=5.0)
                raise RuntimeError(
                    f"server did not exit within {shutdown_timeout_secs}s after SIGTERM; sent SIGKILL"
                )
        else:
            server_rc = srv_proc.returncode

    def step3_drain_flush_logs() -> None:
        for fh in (srv_fh, cli_fh):
            if not fh.closed:
                fh.flush()
                os.fsync(fh.fileno())
                fh.close()

    def step5_finalize_evidence(status: str, reasons: List[str]) -> None:
        lines = [
            f"run_id={run_id}",
            "seal_mode=eight_step_immutable_v1",
            f"server_log={server_log_name}",
            f"client_log={client_log_name}",
            f"client_exit_code={client_rc if client_rc is not None else 'NONE'}",
            f"server_exit_code={server_rc if server_rc is not None else 'NONE'}",
            f"forced_kill={'true' if forced_kill else 'false'}",
            f"finished_at={_utc_now()} exit_code={0 if status == 'PASS' else 1}",
        ]
        # Note: Do NOT append VALIDATION_STATUS= lines here; status lives in detached files.
        prov_path.write_text("\n".join(lines) + "\n", encoding="utf-8")

    try:
        return execute_eight_step_seal(
            root,
            run_id=run_id,
            finish_workload=step1_finish_workload,
            graceful_terminate=step2_graceful_terminate,
            drain_flush_logs=step3_drain_flush_logs,
            power_restore=None,
            finalize_evidence=step5_finalize_evidence,
            required_files=(server_log_name, client_log_name, provenance_name),
            validator_sha256=sha256_file(pathlib.Path(__file__).resolve()),
            primary_provenance_file=provenance_name,
        )
    finally:
        for fh in (srv_fh, cli_fh):
            if not fh.closed:
                try:
                    fh.flush()
                    fh.close()
                except OSError:
                    pass


def main(argv: Optional[Sequence[str]] = None) -> int:
    parser = argparse.ArgumentParser(
        description="Reference hardened G6a Phase 2 server shutdown + immutable evidence sealer."
    )
    parser.add_argument("--evidence-dir", type=pathlib.Path, required=True)
    parser.add_argument("--run-id", required=True)
    parser.add_argument("--server-cmd", required=True, help="Shell-quoted server command.")
    parser.add_argument("--client-cmd", required=True, help="Shell-quoted client command.")
    parser.add_argument("--startup-delay-secs", type=float, default=0.25)
    parser.add_argument("--shutdown-timeout-secs", type=float, default=10.0)
    args = parser.parse_args(argv)

    result = run_and_seal_server_phase(
        args.evidence_dir,
        run_id=args.run_id,
        server_cmd=shlex.split(args.server_cmd),
        client_cmd=shlex.split(args.client_cmd),
        startup_delay_secs=args.startup_delay_secs,
        shutdown_timeout_secs=args.shutdown_timeout_secs,
    )
    print(json.dumps(result, indent=2))
    return 0 if result["status"] == "PASS" else 1


if __name__ == "__main__":
    sys.exit(main())
