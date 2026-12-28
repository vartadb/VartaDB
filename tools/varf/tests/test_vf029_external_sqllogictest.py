"""Unit tests for dynamic residual sum(x) tracking in vf029_external_sqllogictest.py."""

import pathlib
import sys
import unittest

TESTS_DIR = pathlib.Path(__file__).resolve().parent
sys.path.insert(0, str(TESTS_DIR))

import vf029_external_sqllogictest as slt  # noqa: E402


def _seed_base_rows(tracker: slt.SumInsertTracker) -> None:
    tracker.record_insert("INSERT INTO t1 VALUES(1,'true')", succeeded=True)
    tracker.record_insert("INSERT INTO t1 VALUES(0,'false')", succeeded=True)
    tracker.record_insert("INSERT INTO t1 VALUES(NULL,'NULL')", succeeded=True)
    tracker.record_insert("INSERT INTO t1 VALUES(2,'true')", succeeded=True)
    tracker.record_insert("INSERT INTO t1 VALUES(2,'true')", succeeded=True)


class SumInsertTrackerTests(unittest.TestCase):
    def test_old_engine_minus_one_skipped_expects_5(self) -> None:
        t = slt.SumInsertTracker()
        _seed_base_rows(t)
        t.record_insert("INSERT INTO t1 VALUES(4.0,'true')", succeeded=False)
        self.assertEqual(t.accepted_int_sum, 5)
        self.assertTrue(
            t.is_exact_residual_sum_x("SELECT sum(x) FROM t1", ["9.000"], ["5"], ["5.000"])
        )

        # Both 1<<63 and -1 rejected (pre-bf3cf75 / RC4 behavior)
        t.record_insert("INSERT INTO t1 VALUES(1<<63,'true');", succeeded=False)
        t.record_insert("INSERT INTO t1 VALUES(1<<63,'true');", succeeded=False)
        t.record_insert("INSERT INTO t1 VALUES(-1,'true');\nDROP INDEX t1i1;", succeeded=False)
        self.assertEqual(t.accepted_int_sum, 5)
        self.assertIn("-1", t.rejected_inserts)
        self.assertTrue(
            t.is_exact_residual_sum_x("SELECT sum(x) FROM t1", [], ["5"], ["5.000"])
        )
        # Wrong sums MUST NOT be waived
        for bad_raw, bad_typed in [
            (["4"], ["4.000"]),
            (["3"], ["3.000"]),
            (["6"], ["6.000"]),
        ]:
            self.assertFalse(
                t.is_exact_residual_sum_x("SELECT sum(x) FROM t1", [], bad_raw, bad_typed)
            )

    def test_rc6_rc8_minus_one_succeeded_expects_4(self) -> None:
        t = slt.SumInsertTracker()
        _seed_base_rows(t)
        t.record_insert("INSERT INTO t1 VALUES(4.0,'true')", succeeded=False)
        self.assertTrue(
            t.is_exact_residual_sum_x("SELECT sum(x) FROM t1", ["9.000"], ["5"], ["5.000"])
        )

        # 1<<63 rejected, verbatim multi-stmt `-1` + `DROP INDEX t1i1;` block succeeded (1+0+2+2+(-1)=4)
        t.record_insert("INSERT INTO t1 VALUES(1<<63,'true');", succeeded=False)
        t.record_insert("INSERT INTO t1 VALUES(1<<63,'true');", succeeded=False)
        t.record_insert("INSERT INTO t1 VALUES(-1,'true');\nDROP INDEX t1i1;", succeeded=True)
        self.assertFalse(t.unknown_insert)
        self.assertEqual(t.accepted_int_sum, 4)
        self.assertTrue(
            t.is_exact_residual_sum_x("SELECT sum(x) FROM t1", [], ["4"], ["4.000"])
        )
        # Wrong sums (including stale 5.000!) MUST NOT be waived once -1 succeeded
        for bad_raw, bad_typed in [
            (["5"], ["5.000"]),
            (["3"], ["3.000"]),
            (["6"], ["6.000"]),
            (["4"], ["5.000"]),
        ]:
            self.assertFalse(
                t.is_exact_residual_sum_x("SELECT sum(x) FROM t1", [], bad_raw, bad_typed)
            )

    def test_negative_controls_fail_closed(self) -> None:
        # No rejected inserts -> never waive
        t_clean = slt.SumInsertTracker()
        _seed_base_rows(t_clean)
        self.assertFalse(
            t_clean.is_exact_residual_sum_x("SELECT sum(x) FROM t1", [], ["5"], ["5.000"])
        )

        # Unrecognized succeeded insert expression -> never waive
        t_unk = slt.SumInsertTracker()
        _seed_base_rows(t_unk)
        t_unk.record_insert("INSERT INTO t1 VALUES(4.0,'true')", succeeded=False)
        t_unk.record_insert("INSERT INTO t1 VALUES(1+2,'true')", succeeded=True)
        self.assertTrue(t_unk.unknown_insert)
        self.assertFalse(
            t_unk.is_exact_residual_sum_x("SELECT sum(x) FROM t1", [], ["8"], ["8.000"])
        )

        # Multiple INSERTs targeting `t1` in a single block -> fail closed
        t_multi = slt.SumInsertTracker()
        _seed_base_rows(t_multi)
        t_multi.record_insert("INSERT INTO t1 VALUES(4.0,'true')", succeeded=False)
        t_multi.record_insert(
            "INSERT INTO t1 VALUES(1,'a');\nINSERT INTO t1 VALUES(2,'b');", succeeded=True
        )
        self.assertTrue(t_multi.unknown_insert)
        self.assertFalse(
            t_multi.is_exact_residual_sum_x("SELECT sum(x) FROM t1", [], ["8"], ["8.000"])
        )

        # DISTINCT / WHERE / unrelated expected values -> never waive
        t = slt.SumInsertTracker()
        _seed_base_rows(t)
        t.record_insert("INSERT INTO t1 VALUES(4.0,'true')", succeeded=False)
        self.assertFalse(
            t.is_exact_residual_sum_x("SELECT sum(DISTINCT x) FROM t1", ["9.000"], ["5"], ["5.000"])
        )
        self.assertFalse(
            t.is_exact_residual_sum_x("SELECT sum(x) FROM t1 WHERE y='true'", ["9.000"], ["5"], ["5.000"])
        )
        self.assertFalse(
            t.is_exact_residual_sum_x("SELECT sum(x) FROM t1", ["12.000"], ["5"], ["5.000"])
        )

        # Explicit column list, quoted semicolon, and non-target table ignored properly
        t_cols = slt.SumInsertTracker()
        t_cols.record_insert("INSERT INTO other VALUES(99,'x')", succeeded=True)
        t_cols.record_insert("INSERT INTO t1 (y, x) VALUES('a;b', 7)", succeeded=True)
        t_cols.record_insert("INSERT INTO t1 (y, x) VALUES('b', -2)", succeeded=True)
        t_cols.record_insert("INSERT INTO t1 (y, x) VALUES('c', 4.0)", succeeded=False)
        self.assertFalse(t_cols.unknown_insert)
        self.assertEqual(t_cols.accepted_int_sum, 5)
        self.assertTrue(
            t_cols.is_exact_residual_sum_x("SELECT sum(x) FROM t1", [], ["5"], ["5.000"])
        )


if __name__ == "__main__":
    unittest.main()
