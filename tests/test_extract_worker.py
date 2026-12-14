
from __future__ import annotations

import hashlib
import io
import os
import runpy
import struct
import subprocess
import sys
import sysconfig
from dataclasses import asdict
from datetime import UTC, date, datetime, timedelta, timezone
from decimal import Decimal
from pathlib import Path

import pytest

from apps.dataviz_service.tabular import extract_worker as worker

FIXTURES = Path(__file__).parent / "fixtures" / "extract_worker"
WORKER = Path(worker.__file__).resolve()
FAKE = runpy.run_path(str(FIXTURES / "fake_dbapi.py"))


def isolated_process(arguments, body=None):
    command = [sys.executable, "-I", *arguments]
    with subprocess.Popen(
        command,
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        creationflags=subprocess.CREATE_NO_WINDOW if os.name == "nt" else 0,
    ) as process:
        try:
            stdout, stderr = process.communicate(body, timeout=10)
        finally:
            if process.poll() is None:
                process.kill()
                process.communicate()
        return subprocess.CompletedProcess(command, process.returncode, stdout, stderr)


def field(kind="int64", **kwargs):
    return {"name": "value", "physical_type": kind, "nullable": False, **kwargs}


def hello(**kwargs):
    return {
        "protocol_version": 1,
        "site_packages": [str(Path(sys.prefix).resolve())],
        "expected_limits": {
            "os": "windows",
            "active_processes": 1,
            "job_memory_bytes": 64 * 1024 * 1024,
            "kill_on_close": True,
            "die_on_unhandled": True,
        },
        "deadline_ms": 10_000,
        "max_rows": 100,
        "max_bytes": worker.MAX_FRAME,
        "fetch_size": 256,
        "connection": {
            "host": "synthetic.invalid",
            "port": 5432,
            "dbname": "synthetic",
            "user": "synthetic",
            "sslmode": "require",
            "connect_timeout": 1,
            "passfile": os.devnull,
        },
        "relation": ["public", "synthetic"],
        "column_limit": 128,
        "sql": 'SELECT "value" FROM "public"."synthetic"',
        "params": [],
        "projection": [field()],
        **kwargs,
    }


def frame(kind, payload=b""):
    output = io.BytesIO()
    worker.write_frame(output, kind, payload)
    return output.getvalue()


def exchange(config=None, suffix=None, **kwargs):
    return frame(b"H", worker.canonical_json(config or hello(**kwargs))) + (
        frame(b"S", b'{"password":"synthetic-only"}') + frame(b"P") if suffix is None else suffix
    )


def unpack(body):
    stream = io.BytesIO(body)
    result = []
    while stream.tell() < len(body):
        result.append(worker.read_frame(stream))
    return result


def serve(body, connection=None, attest=None):
    connection = connection or FAKE["Connection"]()
    driver = FAKE["make_driver"](connection)
    output = io.BytesIO()
    status = worker._serve(
        io.BytesIO(body),
        output,
        _attest=attest or (lambda expected: expected),
        _driver_loader=lambda paths: driver,
    )
    return status, unpack(output.getvalue()), connection, driver


@pytest.mark.parametrize(
    ("definition", "values"),
    [
        (field("string", nullable=True), [None, "", 'á\n\t"\\😀中\x00', "e\u0301"]),
        (field(), [-(2**63), -1, 0, 2**63 - 1]),
        (field("boolean"), [False, True]),
        (
            field("decimal", precision=38, scale=4),
            [Decimal("-0"), Decimal("0.0000"), Decimal("-1.2300"), Decimal("9" * 34 + ".9999")],
        ),
        (field("date"), [date.min, date(2000, 2, 29), date.max]),
        (
            field("timestamp", time_unit="us"),
            [datetime.min, datetime(2000, 2, 29, 12, 34, 56, 123456), datetime.max],
        ),
        (
            field("timestamp", time_unit="us", timezone="UTC"),
            [
                datetime.min.replace(tzinfo=UTC),
                datetime.max.replace(tzinfo=UTC),
                datetime(2024, 3, 31, 23, 30, tzinfo=timezone(timedelta(hours=5, minutes=30))),
            ],
        ),
    ],
)
def test_codec_matches_independent_existing_oracle(definition, values):
    from apps.dataviz_service.storage.postgres import DatasetPhysicalField
    from apps.dataviz_service.storage.snapshots import canonical_frames

    physical = DatasetPhysicalField(**definition)
    projection = worker.validate_projection([definition])
    source = [{"value": value} for value in values]
    oracle = list(canonical_frames((physical,), iter(source)))
    encoded = [worker.encode_row(projection, (value,)) for value in values]
    assert projection == [asdict(physical)]
    assert worker.schema_frames(projection) == b"".join(oracle[:2])
    assert encoded == oracle[2:]
    assert (
        hashlib.sha256(worker.schema_frames(projection) + b"".join(encoded)).digest()
        == hashlib.sha256(b"".join(oracle)).digest()
    )
    decoded = [worker.decode_row(projection, item) for item in encoded]
    assert len(source) == len(encoded) == len(decoded)
    assert decoded == [(value,) for value in values]


@pytest.mark.parametrize(
    ("definition", "value"),
    [
        (field(), True),
        (field(), 2**63),
        (field(), -(2**63) - 1),
        (field(), None),
        (field("boolean"), 1),
        (field("date"), datetime.now()),
        (field("decimal", precision=4, scale=2), Decimal("100.00")),
        (field("decimal", precision=4, scale=2), Decimal("0.001")),
        (field("decimal", precision=4, scale=2), Decimal("Infinity")),
        (field("decimal", precision=4, scale=2), Decimal("1e999999999")),
        (field("timestamp", time_unit="us"), datetime.now(UTC)),
        (field("timestamp", time_unit="us", timezone="UTC"), datetime.now()),
        (
            field("timestamp", time_unit="us", timezone="UTC"),
            datetime.min.replace(tzinfo=timezone(timedelta(hours=1))),
        ),
        (
            field("timestamp", time_unit="us", timezone="UTC"),
            datetime.max.replace(tzinfo=timezone(-timedelta(hours=1))),
        ),
    ],
)
def test_codec_rejects_loss_and_overflow(definition, value):
    with pytest.raises(worker.WorkerError):
        worker.encode_row(worker.validate_projection([definition]), [value])


@pytest.mark.parametrize(
    "text", ['["01"]', '["+1"]', '["-0"]', "[1]", "[true]", "[]", '["1", "2"]', '["1"] ', "[null]"]
)
def test_decoder_rejects_noncanonical_integer_rows(text):
    body = text.encode()
    with pytest.raises(worker.WorkerError):
        worker.decode_row(
            worker.validate_projection([field()]), len(body).to_bytes(8, "big") + body
        )


@pytest.mark.parametrize(
    ("definition", "text"),
    [
        (field("decimal", precision=5, scale=2), '["-0.00"]'),
        (field("decimal", precision=5, scale=2), '["1.2"]'),
        (field("decimal", precision=5, scale=2), '["1000.00"]'),
        (field("date"), '["20230230"]'),
        (field("date"), '["2023-02-30"]'),
        (field("timestamp", time_unit="us"), '["2024-01-01T00:00:00.0000000"]'),
        (
            field("timestamp", time_unit="us", timezone="UTC"),
            '["2024-01-01T00:00:00.000000+00:00"]',
        ),
    ],
)
def test_decoder_rejects_noncanonical_temporal_decimal(definition, text):
    body = text.encode()
    with pytest.raises(worker.WorkerError):
        worker.decode_row(
            worker.validate_projection([definition]), len(body).to_bytes(8, "big") + body
        )


def test_validator_counts_hash_and_eof():
    projection = worker.validate_projection([field()])
    for failure in ("hash", "trailing_json", "trailing_stream", None):
        validator = worker.RowValidator([field()], max_rows=2, max_bytes=4096)
        assert validator.admit(worker.encode_row(projection, [1])) == (1,)
        end = worker.canonical_json({"rows": 1, "sha256": validator.digest.hexdigest()})
        if failure is None:
            validator.finish(end, io.BytesIO())
            assert validator.finished
            break
        bad = b'{"rows":2,"sha256":"bad"}' if failure == "hash" else end
        if failure == "trailing_json":
            bad += b"junk"
        with pytest.raises(worker.WorkerError):
            validator.finish(bad, io.BytesIO(b"X" if failure == "trailing_stream" else b""))
        assert validator.failed and not validator.finished
        with pytest.raises(worker.WorkerError):
            validator.finish(end, io.BytesIO())
    with pytest.raises(worker.WorkerError):
        validator.admit(worker.encode_row(projection, [2]))


def test_end_requires_both_independent_hash_and_count():
    for rows, sha in ((1, "0" * 64), (2, None)):
        validator = worker.RowValidator([field()], max_rows=2, max_bytes=4096)
        validator.admit(worker.encode_row(validator.projection, [1]))
        with pytest.raises(worker.WorkerError):
            validator.finish(
                worker.canonical_json(
                    {"rows": rows, "sha256": sha or validator.digest.hexdigest()}
                ),
                io.BytesIO(),
            )


def test_protocol_success_stream_and_independent_hash():
    status, messages, conn, driver = serve(exchange())
    assert status == 0 and conn.closed
    assert [kind for kind, payload in messages] == [b"R", b"M", b"W", b"W", b"E"]
    validator = worker.RowValidator([field()], max_rows=100, max_bytes=worker.MAX_FRAME)
    assert [validator.admit(payload) for kind, payload in messages if kind == b"W"] == [(1,), (2,)]
    validator.finish(messages[-1][1], io.BytesIO())
    assert validator.rows == len(conn.rows)
    assert len([sql for sql, params in conn.calls if "statement_timeout" in sql]) == 4
    assert all(size <= 256 for size in conn.sizes)
    assert driver.casters.keys() == {1082, 1114, 1184}
    for caster in driver.casters.values():
        for raw in ("infinity", "-infinity"):
            with pytest.raises(worker.WorkerError, match="schema"):
                caster(raw, None)
        assert caster(None, None) is None


def test_attestation_fails_before_secret_or_driver_read():
    prefix = frame(b"H", worker.canonical_json(hello()))

    class GuardedInput(io.BytesIO):
        def read(self, size=-1):
            assert self.tell() < len(prefix), "secret was read"
            return super().read(size)

    def reject(expected):
        raise worker.WorkerError("attest")

    def no_import(paths):
        pytest.fail("driver imported before attestation")

    output = io.BytesIO()
    assert (
        worker._serve(GuardedInput(prefix), output, _attest=reject, _driver_loader=no_import) == 1
    )
    assert unpack(output.getvalue()) == [(b"X", b"attest")]


@pytest.mark.parametrize(
    "suffix",
    [
        b"",
        frame(b"P"),
        frame(b"S", b"{}"),
        frame(b"S", b'{"password":"synthetic-only"}') + frame(b"H"),
        frame(b"S", b'{"password":"synthetic-only"}') + frame(b"P", b"junk"),
        frame(b"S", b'{"password":"synthetic-only"}') + frame(b"P") + b"junk",
    ],
)
def test_bad_sequences_never_end(suffix):
    status, messages, conn, driver = serve(exchange(suffix=suffix))
    assert status == 1 and messages[-1][0] == b"X"
    assert b"E" not in [kind for kind, _ in messages]


@pytest.mark.parametrize("failure", ["execute", "rollback"])
def test_driver_errors_redacted_and_no_end(failure):
    status, messages, conn, driver = serve(exchange(), FAKE["Connection"](failure=failure))
    assert status == 1 and conn.closed
    assert messages[-1] == (b"X", b"source")
    assert b"E" not in [kind for kind, _ in messages]
    assert b"secret-password" not in repr(messages).encode()


def test_row_overflow_no_prefix_success_and_bounded_fetch():
    status, messages, conn, driver = serve(exchange(max_rows=1))
    assert status == 1 and messages[-1] == (b"X", b"budget")
    assert b"E" not in [kind for kind, _ in messages]
    assert conn.sizes[-1] == 2


def test_byte_caps_before_payload_read_and_canonical_growth():
    class HeaderOnly(io.BytesIO):
        def read(self, size=-1):
            assert self.tell() < 5
            return super().read(size)

    with pytest.raises(worker.WorkerError, match="budget"):
        worker.read_frame(HeaderOnly(b"W" + struct.pack(">I", 2**32 - 1)))
    projection = worker.validate_projection([field("string")])
    for text in ("x" * 100, "\x00" * 20, "😀" * 30):
        with pytest.raises(worker.WorkerError, match="budget"):
            worker.encode_row(projection, [text], max_bytes=100)
    valid = worker.encode_row(projection, ["a"])
    for bad in (valid[:-1], valid + b"x", b"\x00" * 8):
        with pytest.raises(worker.WorkerError):
            worker.decode_row(projection, bad)


@pytest.mark.parametrize(
    "change",
    [
        {"protocol_version": True},
        {"unknown": "x"},
        {"max_rows": True},
        {"fetch_size": 257},
        {"column_limit": 0},
        {"max_bytes": worker.MAX_FRAME + 1},
        {"site_packages": ["relative"]},
        {"sql": "DELETE FROM synthetic"},
        {"sql": "SELECT 1; SELECT 2"},
        {"sql": "SELECT 1 --comment"},
        {"params": [{}]},
        {"projection": [field("float64")]},
    ],
)
def test_hello_rejects_invalid_contract(change):
    with pytest.raises(worker.WorkerError):
        worker.validate_hello(hello(**change))


def test_json_duplicate_and_nonfinite_rejected():
    for body in (b'{"a":1,"a":2}', b"[NaN]", b"[Infinity]", b"\xff"):
        with pytest.raises(worker.WorkerError):
            worker._json(body)


@pytest.mark.parametrize(
    "body", [b"[[[[[]]]]]", b'[{"nested":[]}]', b"[true,false]", b"[NaN]", b"[Infinity]"]
)
def test_row_parser_rejects_structure_before_generic_json_allocation(body):
    with pytest.raises(worker.WorkerError):
        worker.decode_row(
            worker.validate_projection([field("string")]), len(body).to_bytes(8, "big") + body
        )


def test_actual_unassigned_platform_fails_closed():
    with pytest.raises(worker.WorkerError, match="attest"):
        worker._attest_limits(hello()["expected_limits"])


def test_fresh_isolated_import_surface():
    script = (
        "import runpy,sys; runpy.run_path(sys.argv[1]); "
        "assert not {'pandas','numpy','pyarrow','psycopg2'}.intersection(sys.modules)"
    )
    result = isolated_process(["-c", script, str(WORKER)])
    assert result.returncode == 0, result.stderr
    assert result.stdout == b""


def test_actual_worker_stdio_refuses_unattested_execution():
    result = isolated_process([str(WORKER)], exchange())
    assert result.returncode == 1
    assert result.stderr == b""
    assert unpack(result.stdout) == [(b"X", b"attest")]


def test_fresh_psycopg2_only_import_surface():
    import psycopg2

    site_packages = str(Path(psycopg2.__file__).resolve().parent.parent)
    script = (
        "import runpy,sys; worker=runpy.run_path(sys.argv[1]); "
        "driver=worker['_load_driver']([sys.argv[2]]); "
        "assert driver.__name__ == 'psycopg2'; "
        "assert not {'pandas','numpy','pyarrow'}.intersection(sys.modules)"
    )
    result = isolated_process(["-c", script, str(WORKER), site_packages])
    assert result.returncode == 0, result.stderr
    assert result.stdout == b""


@pytest.mark.parametrize("count", [0, 1, 255, 256, 257, 512])
def test_batch_boundaries_source_target_and_oracle(count):
    from apps.dataviz_service.storage.postgres import DatasetPhysicalField
    from apps.dataviz_service.storage.snapshots import canonical_frames

    rows = [(index,) for index in range(count)]
    status, messages, connection, _ = serve(
        exchange(max_rows=max(1, count)), FAKE["Connection"](rows)
    )
    assert status == 0
    validator = worker.RowValidator([field()], max_rows=max(1, count), max_bytes=worker.MAX_FRAME)
    target = [validator.admit(payload) for kind, payload in messages if kind == b"W"]
    validator.finish(messages[-1][1], io.BytesIO())
    oracle = b"".join(
        canonical_frames(
            (DatasetPhysicalField(**field()),), iter({"value": value[0]} for value in rows)
        )
    )
    assert len(rows) == len(target) == validator.rows
    assert rows == target
    assert validator.digest.hexdigest() == hashlib.sha256(oracle).hexdigest()
    assert all(1 <= size <= 256 for size in connection.sizes)
    assert connection.sizes[-1] == (2 if count == 0 else 1)


def test_arity_and_multi_column_codec_independent_oracle():
    from apps.dataviz_service.storage.postgres import DatasetPhysicalField
    from apps.dataviz_service.storage.snapshots import canonical_frames

    definitions = [
        field("string", nullable=True),
        {**field("decimal", precision=3, scale=3), "name": "fraction"},
        {**field("date"), "name": "day"},
    ]
    physical = tuple(DatasetPhysicalField(**item) for item in definitions)
    projection = worker.validate_projection(definitions)
    row = ("😀\x00", Decimal("-.999"), date.min)
    expected = list(
        canonical_frames(physical, iter([dict(zip((f.name for f in physical), row, strict=True))]))
    )[2]
    assert worker.encode_row(projection, row) == expected
    assert worker.decode_row(projection, expected) == row
    for invalid in (row[:2], (*row, 1), {"value": "x"}):
        with pytest.raises(worker.WorkerError):
            worker.encode_row(projection, invalid)


def test_timestamp_four_digit_year_is_portable_contract():
    projection = worker.validate_projection([field("timestamp", time_unit="us")])
    encoded = worker.encode_row(projection, [datetime.min])
    assert encoded[8:] == b'["0001-01-01T00:00:00.000000"]'
    body = b'["1-01-01T00:00:00.000000"]'
    with pytest.raises(worker.WorkerError):
        worker.decode_row(projection, len(body).to_bytes(8, "big") + body)


def test_projection_constraints():
    invalid = [
        [],
        [field(), field()],
        [field("timestamp", time_unit="ns")],
        [field("decimal", precision=39, scale=2)],
        [field("decimal", precision=3, scale=4)],
        [field("int64", precision=3)],
        [field("string", timezone="UTC")],
        [field("timestamp", time_unit="us", timezone="Europe/Madrid")],
        [{**field(), "nullable": 1}],
        [{**field(), "private": "x"}],
        [{**field(), "name": "bad\nname"}],
    ]
    for projection in invalid:
        with pytest.raises(worker.WorkerError, match="schema"):
            worker.validate_projection(projection)


def test_truncated_frames_and_unknown_type_fail_closed():
    valid = frame(b"H", b"{}")
    for length in range(len(valid)):
        with pytest.raises(worker.WorkerError):
            worker.read_frame(io.BytesIO(valid[:length]))
    with pytest.raises(worker.WorkerError, match="protocol"):
        worker.read_frame(io.BytesIO(b"?\x00\x00\x00\x00"))


def test_secret_and_connection_contract_caps():
    for secret in (
        b'{"password":"x","extra":true}',
        b'{"password":1}',
        b'{"password":""}',
        b'{"password":"x","password":"y"}',
        b'{"password":"\\u0000"}',
    ):
        status, messages, _, _ = serve(exchange(suffix=frame(b"S", secret)))
        assert status == 1 and messages[-1] == (b"X", b"protocol")
    for key, value in (
        ("password", "not-allowed"),
        ("options", "not-allowed"),
        ("passfile", "not-devnull"),
        ("connect_timeout", True),
        ("port", 0),
    ):
        config = hello()
        config["connection"][key] = value
        with pytest.raises(worker.WorkerError):
            worker.validate_hello(config)
    body = (
        frame(b"H", worker.canonical_json(hello()))
        + b"S"
        + struct.pack(">I", worker.MAX_SECRET + 1)
    )
    status, messages, _, _ = serve(body)
    assert status == 1 and messages[-1] == (b"X", b"budget")


def test_timeout_renews_from_remaining_deadline(monkeypatch):
    current = 100.0

    def clock():
        nonlocal current
        current += 0.01
        return current

    monkeypatch.setattr(worker, "monotonic", clock)
    status, _, connection, _ = serve(exchange(fetch_size=1))
    assert status == 0
    timeouts = [int(params[0]) for sql, params in connection.calls if "statement_timeout" in sql]
    assert len(timeouts) == 5
    assert all(a > b > 0 for a, b in zip(timeouts, timeouts[1:]))


def test_deadline_after_metadata_prevents_source_query(monkeypatch):
    connection = FAKE["Connection"]()
    original = connection.cursor

    def cursor(name=None):
        result = original(name)
        fetchmany = result.fetchmany

        def fetch(size):
            rows = fetchmany(size)
            monkeypatch.setattr(worker, "monotonic", lambda: 10**12)
            return rows

        result.fetchmany = fetch
        return result

    connection.cursor = cursor
    status, messages, connection, _ = serve(exchange(), connection)
    assert status == 1 and messages[-1] == (b"X", b"budget")
    assert connection.closed
    assert hello()["sql"] not in [sql for sql, _ in connection.calls]


def test_secret_not_read_on_mismatched_observation():
    status, messages, _, _ = serve(
        exchange(), attest=lambda expected: {**expected, "active_processes": 2}
    )
    assert status == 1 and messages == [(b"X", b"attest")]


def test_metadata_authorization_gate_closes_without_query():
    suffix = frame(b"S", b'{"password":"synthetic-only"}')
    status, messages, conn, _ = serve(exchange(suffix=suffix))
    assert status == 1 and [kind for kind, _ in messages] == [b"R", b"M", b"X"]
    assert hello()["sql"] not in [sql for sql, _ in conn.calls]
    assert conn.closed


def test_exact_byte_budget_and_single_extra_row():
    projection = worker.validate_projection([field()])
    exact = len(worker.schema_frames(projection)) + len(worker.encode_row(projection, [1]))
    status, messages, _, _ = serve(
        exchange(max_rows=1, max_bytes=exact), FAKE["Connection"]([(1,)])
    )
    assert status == 0 and messages[-1][0] == b"E"
    status, messages, _, _ = serve(
        exchange(max_rows=1, max_bytes=exact - 1), FAKE["Connection"]([(1,)])
    )
    assert status == 1 and messages[-1] == (b"X", b"budget")


@pytest.mark.parametrize("mode", ["accept", "reject"])
def test_real_isolated_stdio_sequence(mode):
    result = isolated_process([str(FIXTURES / "stdio_entry.py"), str(WORKER), mode], exchange())
    assert result.stderr == b""
    messages = unpack(result.stdout)
    if mode == "accept":
        assert result.returncode == 0
        assert [kind for kind, _ in messages] == [b"R", b"M", b"W", b"W", b"E"]
    else:
        assert result.returncode == 1
        assert messages == [(b"X", b"attest")]


@pytest.mark.skipif(sys.platform != "win32", reason="real Windows Job attestation")
@pytest.mark.parametrize("flags", [0x800, 0x1000, 0x1800])
def test_real_breakaway_job_never_receives_ready(flags):
    command = [str(Path(sys.base_prefix) / "python.exe"), "-I", "-S",
               str(FIXTURES / "breakaway_entry.py"), str(WORKER), str(flags)]
    body = frame(b"H", worker.canonical_json(hello(site_packages=[sysconfig.get_path("purelib")])))
    result = subprocess.run(command, input=body, capture_output=True, timeout=10,
                            creationflags=subprocess.CREATE_NO_WINDOW)
    assert result.stderr == b""
    assert unpack(result.stdout) == [(b"X", b"attest")]


def test_driver_paths_do_not_shadow_standard_library(tmp_path):
    (tmp_path / "psycopg2.py").write_text("import fractions\norigin=fractions.__file__\n", encoding="utf-8")
    (tmp_path / "fractions.py").write_text("raise RuntimeError('stdlib shadowed')\n", encoding="utf-8")
    script = "import runpy,sys; w=runpy.run_path(sys.argv[1]); d=w['_load_driver']([sys.argv[2]]); print(d.origin)"
    executable = Path(sys.base_prefix) / "python.exe" if sys.platform == "win32" else Path(sys.executable)
    result = subprocess.run([str(executable), "-I", "-S", "-c", script, str(WORKER), str(tmp_path)],
                            capture_output=True, timeout=10)
    assert result.returncode == 0, result.stderr
    assert str(tmp_path).encode() not in result.stdout
