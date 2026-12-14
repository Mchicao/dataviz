"""Leaf sintético: worker y attestation reales, sólo DBAPI privada."""

import os
import runpy
import sys
import time
from datetime import date
from decimal import Decimal
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
worker = runpy.run_path(str(ROOT / "apps/dataviz_service/tabular/extract_worker.py"))
fake = runpy.run_path(str(ROOT / "tests/fixtures/extract_worker/fake_dbapi.py"))
mode = globals().get("MODE", "positive")
assert set(os.environ) <= {"SYSTEMROOT", "LC_CTYPE"}
assert "synthetic-only" not in repr(sys.argv)

if mode == "blocked_stdin":
    marker = ROOT / ".cache/test_runs/extract_sandbox/blocked_stdin.pid"
    marker.write_text(str(os.getpid()), encoding="ascii")
    time.sleep(60)


class Connection(fake["Connection"]):
    def cursor(self, name=None):
        cursor = super().cursor(name)
        original = cursor.fetchmany
        cursor.description = [("amount",), ("day",), ("note",)]

        def fetch(size):
            if name is None:
                return [("amount", "numeric", "NO", os.getpid(), 2),
                        ("day", "date", "NO", None, None),
                        ("note", "text", "YES", None, None)]
            if mode == "oom":
                # Without an effective memory cap, this path completes with valid rows.
                if not hasattr(self, "allocation"):
                    self.allocation = bytearray(512 * 1024 * 1024)
            if mode in {"timeout", "cancel"}:
                time.sleep(60)
            return original(size)

        cursor.fetchmany = fetch
        return cursor


class Output:
    def write(self, body):
        if body[:1] == b"R":
            if mode in {"attest", "attest_bool", "protocol_bool"}:
                value = worker["_json"](body[5:])
                if mode == "protocol_bool":
                    value["protocol_version"] = True
                else:
                    value["observed_limits"]["active_processes"] = True if mode == "attest_bool" else 2
                payload = worker["canonical_json"](value)
                body = b"R" + len(payload).to_bytes(4, "big") + payload
            elif mode == "header":
                body = b"?\x00\x00\x00\x00"
            elif mode == "oversize":
                body = b"R\xff\xff\xff\xff"
            elif mode == "stderr":
                sys.stderr.buffer.write(b"x" * (4 * 1024 * 1024))
                sys.stderr.buffer.flush()
        if body[:1] == b"E":
            if mode == "missing":
                return len(body)
            if mode == "trailing":
                sys.stdout.buffer.write(body + b"junk")
                return len(body)
            if mode in {"hash", "count"}:
                value = worker["_json"](body[5:])
                value["sha256" if mode == "hash" else "rows"] = "0" * 64 if mode == "hash" else 99
                payload = worker["canonical_json"](value)
                changed = b"E" + len(payload).to_bytes(4, "big") + payload
                sys.stdout.buffer.write(changed)
                return len(body)
        sys.stdout.buffer.write(body)
        return len(body)

    def flush(self):
        sys.stdout.buffer.flush()


connection = Connection([
    (Decimal("-999.99"), date.min, None),
    (Decimal("0.00"), date.max, "😀\x00"),
])
if mode == "boundary":
    connection.rows = [(Decimal("1.23"), date(2000, 2, 29), None)] * 257
driver = fake["make_driver"](connection)
status = worker["_serve"](
    sys.stdin.buffer.raw, Output(), _driver_loader=lambda paths: driver,
)
assert not {"pandas", "numpy", "pyarrow", "psycopg2"}.intersection(sys.modules)
raise SystemExit(3 if mode == "nonzero" else status)
