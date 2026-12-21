#!/usr/bin/env python3
"""Replay real PostgreSQL queue, lock and commit records."""
import datetime
from pathlib import Path
import runpy
import tempfile
from types import SimpleNamespace
import unittest

load = runpy.run_path(str(Path(__file__).with_name("review-storage-load.py")))
caller = load["_checked_writer_timing"]
ZERO = datetime.datetime(2026, 12, 12, 9, 11, 25, tzinfo=datetime.timezone.utc).timestamp()
R = "64d81194b7145ac6"
A = "1111111111111111"
B = "2222222222222222"


def line(micros, event, **fields):
    values = " ".join(f'{key}="{value}"' if key in ("operation_name", "db_operation")
                      else f"{key}={value}" for key, value in fields.items())
    return f"2026-12-12T09:11:25.{micros:06d}Z DEBUG db: {event} {values}\n"

class PostgresOperatorTrace(unittest.TestCase):
    def events(self, key=R):
        fields = {"db_operation":"command.ResolveApproval", "write_id_hash":key}
        return [
            line(20000, "PostgreSQL command executing", queue_wait_ms=9, **fields),
            line(28000, "PostgreSQL command locked", write_lock_wait_ms=8, busy_retries=0, **fields),
            line(31000, "PostgreSQL command committed", **fields),
        ]

    def collect(self, lines):
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            (root / "daemon.log").write_text("".join(lines))
            return load["_operator_timings"](SimpleNamespace(root=root), ZERO)

    def test_measured_postgresql_fields(self):
        rows = self.collect(self.events())
        self.assertEqual(rows[R], {"writer_execution_start_ms":20., "writer_commit_ms":31.,
                                  "lock_wait_ms":8, "busy_retries":0, "queue_wait_ms":9,
                                  "storage":"postgresql"})

    def test_unmatched_mixed_or_repeated_phases_never_fill_a_sample(self):
        a,b,c = self.events()
        for lines in ([a,c], [a,c,b], [a,b,b,c], [a,b,c,c], [b,c], [a,b],
                      [a,b,c,a], [a,b.replace(R,B),c],
                      [a,b.replace("ResolveApproval","RetryStage"),c],
                      [a,b.replace("busy_retries=0",""),c],
                      [a,b,c.replace("031000","019000")]):
            with self.subTest(lines=lines), self.assertRaises(RuntimeError):
                self.collect(lines)


    def test_concurrent_commands_keep_their_own_commits(self):
        a,b,c = self.events()
        x,y,z = [r.replace("ResolveApproval","RetryStage") for r in self.events(B)]
        self.assertEqual(set(self.collect([x,a,b,y,z,c])),{B,R})

    def test_unrelated_log_cannot_supply_a_measurement(self):
        self.assertEqual(self.collect(["noise committed\n"]),{})

    def test_same_operation_requires_exact_id(self):
        a,b,c = self.events()
        with self.assertRaises(RuntimeError):
            self.collect([a,b.replace(R,A),c])

    def test_lock_cannot_be_inferred(self):
        a,b,c=self.events()
        with self.assertRaises(RuntimeError):
            self.collect([a,b.replace("write_lock_wait_ms=8",""),c])

    def test_duplicate_start(self):
        a,b,c=self.events()
        with self.assertRaises(RuntimeError):
            self.collect([a,a,b,c])

    def test_queue_must_be_nonnegative(self):
        a,b,c=self.events()
        with self.assertRaises(RuntimeError):
            self.collect([a.replace("=9","=-1"),b,c])

    def test_ansi_and_timezone(self):
        original=self.events()
        self.assertEqual(self.collect(original),self.collect([
            "\x1b[34m"+s.replace("Z DEBUG","+00:00 DEBUG")+"\x1b[0m\n" for s in original]))

    def test_unidentified_event_fails(self):
        for line in self.events():
            with self.assertRaises(RuntimeError):
                self.collect([line.replace(R,"omitted")])
class WriterTraceCallerCoverage(unittest.TestCase):
    @staticmethod
    def complete():
        return {"queue_wait_ms": 0, "lock_wait_ms": 0, "busy_retries": 0,
                "writer_execution_start_ms": 1.0, "writer_commit_ms": 2.0}

    def test_caller_rejects_missing_or_ambiguous_measurements(self):
        with self.assertRaises(RuntimeError):
            caller(None)
        for field in self.complete():
            with self.subTest(missing=field):
                timing = self.complete()
                timing.pop(field)
                with self.assertRaises(RuntimeError):
                    caller(timing)

    def test_caller_rejects_invalid_values_and_commit_before_start(self):
        for field in self.complete():
            for value in (float("nan"), float("inf"), -1, True, "1"):
                with self.subTest(field=field, value=value):
                    timing = {**self.complete(), field: value}
                    with self.assertRaises(RuntimeError):
                        caller(timing)
        for bad in ({"busy_retries": 0.5}, {"writer_commit_ms": 0.5}):
            with self.subTest(bad=bad):
                with self.assertRaises(RuntimeError):
                    caller({**self.complete(), **bad})

    def test_caller_preserves_complete_values_and_actual_zero_lock(self):
        timing = {**self.complete(), "writer_commit_ms": 1.0}
        self.assertIs(caller(timing), timing)
        self.assertEqual(timing["lock_wait_ms"], 0)


if __name__ == "__main__":
    unittest.main()
