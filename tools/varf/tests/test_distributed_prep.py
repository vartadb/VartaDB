"""Unit tests for M16 distributed qualification preparation (tools/varf/distributed_prep/).

Zero production engine dependencies. Tests deterministic fault-schedule generation,
SHA-256 tamper detection, 2/2/1 cluster manifest safety invariants, and CLI behavior.
"""

import copy
import json
import pathlib
import sys
import tempfile
import unittest

TOOLS_DIR = pathlib.Path(__file__).resolve().parent.parent
PREP_DIR = TOOLS_DIR / "distributed_prep"
sys.path.insert(0, str(PREP_DIR))

import fault_schedule  # noqa: E402


class DistributedPrepTests(unittest.TestCase):
    def test_schema_file_is_valid_json(self) -> None:
        schema_path = PREP_DIR / "cluster_manifest_schema.json"
        schema = json.loads(schema_path.read_text(encoding="utf-8"))
        self.assertEqual(schema["properties"]["topology"]["const"], "2/2/1")
        self.assertEqual(schema["properties"]["nodes"]["minItems"], 5)
        self.assertEqual(schema["properties"]["nodes"]["maxItems"], 5)

    def test_cluster_manifest_valid_and_negative_safety_invariants(self) -> None:
        with tempfile.TemporaryDirectory(prefix="varf_m16_prep_") as tmp:
            base = pathlib.Path(tmp)
            manifest = fault_schedule.build_default_cluster_manifest(base, profile="cluster", seed=11)
            self.assertEqual(fault_schedule.validate_cluster_manifest(manifest), [])
            fault_schedule.assert_valid_cluster_manifest(manifest)

            # 1. Reject non-loopback host
            bad_host = copy.deepcopy(manifest)
            bad_host["nodes"][0]["host"] = "10.0.1.50"
            errs = fault_schedule.validate_cluster_manifest(bad_host)
            self.assertTrue(any("loopback-only" in e for e in errs), errs)

            # 2. Reject data_dir inside crates/
            bad_dir = copy.deepcopy(manifest)
            bad_dir["nodes"][1]["data_dir"] = str(fault_schedule.REPO_ROOT / "crates" / "varta-core" / "tmp")
            errs = fault_schedule.validate_cluster_manifest(bad_dir)
            self.assertTrue(any("crates/" in e for e in errs), errs)

            # 3. Reject overlapping node data_dir
            overlap_dir = copy.deepcopy(manifest)
            overlap_dir["nodes"][1]["data_dir"] = overlap_dir["nodes"][0]["data_dir"]
            errs = fault_schedule.validate_cluster_manifest(overlap_dir)
            self.assertTrue(any("overlaps" in e for e in errs), errs)

            # 4. Reject disabling fsync or AEAD on cluster/soak profiles
            no_fsync = copy.deepcopy(manifest)
            no_fsync["durability"]["fsync"] = False
            errs = fault_schedule.validate_cluster_manifest(no_fsync)
            self.assertTrue(any("durability.fsync=true" in e for e in errs), errs)

            no_aead = copy.deepcopy(manifest)
            no_aead["durability"]["aead_enabled"] = False
            errs = fault_schedule.validate_cluster_manifest(no_aead)
            self.assertTrue(any("durability.aead_enabled=true" in e for e in errs), errs)

            # 5. Reject broken 2/2/1 site distribution
            bad_sites = copy.deepcopy(manifest)
            bad_sites["nodes"][2]["site"] = "site-a"
            errs = fault_schedule.validate_cluster_manifest(bad_sites)
            self.assertTrue(any("does not match 2/2/1" in e for e in errs), errs)

            # 6. Reject duplicate ports
            dup_port = copy.deepcopy(manifest)
            dup_port["nodes"][1]["raft_port"] = dup_port["nodes"][0]["raft_port"]
            errs = fault_schedule.validate_cluster_manifest(dup_port)
            self.assertTrue(any("duplicate endpoint" in e for e in errs), errs)

    def test_fault_schedule_determinism_coverage_and_tamper_detection(self) -> None:
        sched_a = fault_schedule.generate_fault_schedule(seed=20261216, duration_secs=40, profile="sim")
        sched_b = fault_schedule.generate_fault_schedule(seed=20261216, duration_secs=40, profile="sim")
        self.assertEqual(sched_a, sched_b)
        self.assertEqual(sched_a["schedule_sha256"], sched_b["schedule_sha256"])
        self.assertEqual(fault_schedule.verify_fault_schedule(sched_a), [])

        # Different seed yields different schedule
        sched_c = fault_schedule.generate_fault_schedule(seed=99, duration_secs=40, profile="sim")
        self.assertNotEqual(sched_a["schedule_sha256"], sched_c["schedule_sha256"])

        # 40s in 'sim' profile (2s cadence -> 20 slots) covers all 15 fault classes
        seen_types = {ev["fault_type"] for ev in sched_a["events"]}
        self.assertEqual(seen_types, set(fault_schedule.FAULT_TYPES))

        # Tampering with an event must fail verification
        tampered = copy.deepcopy(sched_a)
        tampered["events"][0]["duration_ms"] += 1
        errs = fault_schedule.verify_fault_schedule(tampered)
        self.assertTrue(any("schedule_sha256 mismatch" in e for e in errs), errs)

        # Invalid arguments fail closed
        with self.assertRaises(ValueError):
            fault_schedule.generate_fault_schedule(seed=-1, duration_secs=10, profile="sim")
        with self.assertRaises(ValueError):
            fault_schedule.generate_fault_schedule(seed=1, duration_secs=0, profile="sim")
        with self.assertRaises(ValueError):
            fault_schedule.generate_fault_schedule(seed=1, duration_secs=10, profile="invalid")

    def test_cli_generate_and_validate_manifest(self) -> None:
        with tempfile.TemporaryDirectory(prefix="varf_m16_cli_") as tmp:
            tmp_dir = pathlib.Path(tmp)
            sched_path = tmp_dir / "schedule.json"
            rc = fault_schedule.main(
                ["--seed", "77", "--duration-secs", "30", "--profile", "sim", "--out", str(sched_path)]
            )
            self.assertEqual(rc, 0)
            loaded = json.loads(sched_path.read_text(encoding="utf-8"))
            self.assertEqual(fault_schedule.verify_fault_schedule(loaded), [])

            manifest_path = tmp_dir / "cluster.json"
            manifest = fault_schedule.build_default_cluster_manifest(tmp_dir / "nodes", profile="soak-24h", seed=77)
            manifest_path.write_text(json.dumps(manifest), encoding="utf-8")
            self.assertEqual(fault_schedule.main(["--validate-manifest", str(manifest_path)]), 0)


if __name__ == "__main__":
    unittest.main()
