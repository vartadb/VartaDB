"""Unit & canary tests for VARF T01 harness (VF-030 evidence integrity & VF-032 self-validation)."""

import json
import pathlib
import sys
import tempfile
import unittest

TOOLS_DIR = pathlib.Path(__file__).resolve().parent.parent
sys.path.insert(0, str(TOOLS_DIR))

import varf  # noqa: E402


class VarfHarnessTests(unittest.TestCase):
    def test_safety_rejects_production_targets_and_unsafe_paths(self) -> None:
        # Reject non-loopback targets independent of naming
        with self.assertRaises(ValueError):
            varf.validate_safety_target("https://db.example.com:7443")
        with self.assertRaises(ValueError):
            varf.validate_safety_target("https://test-cluster.internal:7443")
        with self.assertRaises(ValueError):
            varf.validate_safety_target("https://10.0.1.50:7443")
        with self.assertRaises(ValueError):
            varf.validate_safety_target("ftp://127.0.0.1/data")
        varf.validate_safety_target("https://127.0.0.1:7443")
        varf.validate_safety_target("http://localhost:8787")

        with self.assertRaises(ValueError):
            varf.validate_safe_out_dir(varf.ROOT / "crates" / "varta-core")
        with self.assertRaises(ValueError):
            varf.validate_safe_out_dir(pathlib.Path("/"))

    def test_vf030_rejects_missing_fields_null_pass_and_tampered_digest(self) -> None:
        commit, dirty = varf.capture_git_info()
        src_sha = varf.compute_source_tree_sha256()
        tools = varf.capture_tool_versions()
        fix_sha = varf.compute_fixture_digest()

        with tempfile.TemporaryDirectory(prefix="varf_unit_") as tmp:
            out_dir = pathlib.Path(tmp)
            ok_case = varf.VarfCase(
                case_id="UNIT-OK",
                test_id="VF-032",
                suite="smoke",
                requirements=["T01"],
                command=[sys.executable, "-c", "print('hello varf')"],
                expected="exit 0",
            )
            rec = varf.run_single_case(
                ok_case,
                profile="memory",
                seed=7,
                out_dir=out_dir,
                timeout_secs=10,
                git_commit=commit,
                git_dirty=dirty,
                source_tree_sha256=src_sha,
                tool_versions=tools,
                fixture_sha256=fix_sha,
            )
            self.assertEqual(rec["status"], "PASS")
            varf.write_manifest(out_dir, "smoke", "memory", 7, [rec], source_tree_sha256=src_sha)
            self.assertEqual(varf.verify_manifest_dir(out_dir, expected_commit=commit), [])

            # 1. Null placeholder on PASS must fail closed
            bad_rec = dict(rec)
            bad_rec["actual"] = None
            varf.write_manifest(out_dir, "smoke", "memory", 7, [bad_rec], source_tree_sha256=src_sha)
            errs = varf.verify_manifest_dir(out_dir, expected_commit=commit)
            self.assertTrue(any("null/empty 'actual'" in e for e in errs), errs)

            # 2. Missing required field must fail closed
            missing_rec = dict(rec)
            del missing_rec["fixture_sha256"]
            varf.write_manifest(out_dir, "smoke", "memory", 7, [missing_rec], source_tree_sha256=src_sha)
            errs = varf.verify_manifest_dir(out_dir, expected_commit=commit)
            self.assertTrue(any("missing required field 'fixture_sha256'" in e for e in errs), errs)

            # 3. Tampered artifact digest must fail closed
            varf.write_manifest(out_dir, "smoke", "memory", 7, [rec], source_tree_sha256=src_sha)
            art_file = out_dir / rec["artifact_paths"][0]["path"]
            art_file.write_text("tampered content\n", encoding="utf-8")
            errs = varf.verify_manifest_dir(out_dir, expected_commit=commit)
            self.assertTrue(any("SHA-256 mismatch" in e for e in errs), errs)

    def test_vf032_selftest_canaries_and_dry_run(self) -> None:
        self.assertEqual(varf.run_self_test(), 0)
        with tempfile.TemporaryDirectory(prefix="varf_dry_") as tmp:
            out_dir = pathlib.Path(tmp)
            commit, dirty = varf.capture_git_info()
            src_sha = varf.compute_source_tree_sha256()
            rec = varf.run_single_case(
                varf.CASES[0],
                profile="disk",
                seed=99,
                out_dir=out_dir,
                timeout_secs=10,
                git_commit=commit,
                git_dirty=dirty,
                source_tree_sha256=src_sha,
                tool_versions=varf.capture_tool_versions(),
                fixture_sha256=varf.compute_fixture_digest(),
                dry_run=True,
            )
            self.assertEqual(rec["status"], "NOT_RUN")
            varf.write_manifest(out_dir, "smoke", "disk", 99, [rec], source_tree_sha256=src_sha)
            # verify_manifest_dir must fail closed on NOT_RUN mandatory case
            errs = varf.verify_manifest_dir(out_dir, expected_commit=commit)
            self.assertTrue(any("NOT_RUN" in e for e in errs), errs)


if __name__ == "__main__":
    unittest.main()
