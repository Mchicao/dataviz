from __future__ import annotations

import json
import logging
import os
import subprocess
import sys
from datetime import UTC, datetime, timedelta
from pathlib import Path
from typing import Any

import pytest

from apps.dataviz_service.motion.compiler import (
    compile_motion,
    compile_motion_python,
    snapshot_hash,
)
from apps.dataviz_service.motion.rust_engine import (
    MotionCompileConfig,
    RustMotionError,
    RustMotionUnsupported,
    _parse_response,
    _request_bytes,
    shadow_compile_status,
)
from core.contracts.analysis import AnalysisEvidence, AnalysisSnapshot
from core.contracts.motion import MotionAudio, MotionBinding, MotionScene, MotionSpec
from core.rust_binary import workspace_binary

REPOSITORY = Path(__file__).resolve().parents[3]
CRATE = REPOSITORY / "rust" / "motion-compiler"
BINARY = workspace_binary("dataviz-motion-compiler")


@pytest.fixture(scope="session")
def binary() -> Path:
    if not BINARY.is_file():
        subprocess.run(
            ["cargo", "build", "--release", "--locked", "--offline"],
            cwd=CRATE,
            check=True,
            capture_output=True,
            timeout=600,
        )
    assert BINARY.is_file()
    return BINARY


@pytest.fixture
def config(binary: Path) -> MotionCompileConfig:
    return MotionCompileConfig(mode="rust", binary=binary)


def _snapshot(**changes) -> AnalysisSnapshot:
    now = datetime(2026, 10, 8, tzinfo=UTC)
    data = dict(
        snapshot_id="snapshot-a",
        tenant_id="tenant-a",
        project_id="project-a",
        query_hash="a" * 64,
        version_ref="v1",
        created_at=now,
        expires_at=now + timedelta(minutes=30),
        source_refs=("dataset-a",),
        policy_ref="policy-1",
        columns=("revenue", "margin"),
        rows=({"revenue": 42, "margin": 0.5},),
        evidence=(
            AnalysisEvidence(
                evidence_id="evidence-a",
                source_ref="dataset-a",
                observed_at=now,
                content_hash="b" * 64,
            ),
        ),
        freshness="fresh",
    )
    data.update(changes)
    return AnalysisSnapshot.model_validate(data)


def _spec(snapshot: AnalysisSnapshot, scenes=None, **changes) -> MotionSpec:
    if scenes is None:
        scenes = (
            MotionScene(
                scene_id="revenue",
                title="Ingresos",
                annotation="Periodo observado",
                binding=MotionBinding(row=0, column="revenue", evidence_id="evidence-a"),
            ),
        )
    data = dict(
        motion_id="revenue_video",
        title="Resumen",
        snapshot_id=snapshot.snapshot_id,
        snapshot_hash=snapshot_hash(snapshot),
        scenes=scenes,
    )
    data.update(changes)
    return MotionSpec.model_validate(data)


def _native(spec, snapshot, config, font_family="Inter"):
    return compile_motion(spec, snapshot, font_family=font_family, config=config)


def _both(spec, snapshot, config, font_family="Inter"):
    oracle = compile_motion_python(spec, snapshot, font_family=font_family)
    native = _native(spec, snapshot, config, font_family)
    return oracle, native


def _assert_identical(oracle, native):
    assert native.cargo_toml == oracle.cargo_toml
    assert native.rust_source == oracle.rust_source
    assert native.captions_vtt == oracle.captions_vtt
    assert native.manifest == oracle.manifest


@pytest.mark.parametrize("motion_format", ["landscape", "portrait", "square"])
@pytest.mark.parametrize("kind", ["metric", "bar", "audio"])
def test_parity_across_formats_scenes_and_audio(binary, config, motion_format, kind):
    snapshot = _snapshot()
    scene_kwargs = {}
    spec_kwargs = {"format": motion_format}
    if kind == "bar":
        scene_kwargs = {"kind": "bar", "bar_maximum": 100.0}
    if kind == "audio":
        spec_kwargs["audio"] = MotionAudio(
            asset_id="soundtrack",
            sha256="c" * 64,
            gain_db=-12,
            fade_in_seconds=0.3,
            fade_out_seconds=0.5,
        )
    scenes = (
        MotionScene(
            scene_id="revenue",
            title="Ingresos",
            annotation="Periodo",
            binding=MotionBinding(row=0, column="revenue", evidence_id="evidence-a"),
            **scene_kwargs,
        ),
        MotionScene(
            scene_id="margin",
            title="Margen",
            annotation="",
            duration_seconds=2.5,
            binding=MotionBinding(row=0, column="margin", evidence_id="evidence-a"),
        ),
    )
    spec = _spec(snapshot, scenes=scenes, **spec_kwargs)
    oracle, native = _both(spec, snapshot, config)
    _assert_identical(oracle, native)
    assert native.manifest["render_verified"] is False
    assert (
        native.manifest["width"]
        == {"landscape": 1920, "portrait": 1080, "square": 1080}[motion_format]
    )
    assert (
        native.manifest["height"]
        == {"landscape": 1080, "portrait": 1920, "square": 1080}[motion_format]
    )


def test_parity_text_edge_cases_and_font_injection(config):
    snapshot = _snapshot()
    title = 'Ingresos "Q4"\nlínea 2\t❤ \\ backslash'
    annotation = "nota --> con <tags> & \r cr \x00 nul \x7f"
    font_family = 'Inter"; let evil = code(); // café ñ'
    scenes = (
        MotionScene(
            scene_id="revenue",
            title=title,
            annotation=annotation,
            binding=MotionBinding(row=0, column="revenue", evidence_id="evidence-a"),
        ),
    )
    spec = _spec(snapshot, scenes=scenes)
    oracle, native = _both(spec, snapshot, config, font_family=font_family)
    _assert_identical(oracle, native)
    assert '"evil"' not in native.rust_source.replace('\\"evil\\"', "")
    assert "\\u{0}" in native.rust_source


@pytest.mark.parametrize(
    "cell", [2**64, -(2**70), 1e25, 1e-5, -0.0, 5.0, 0.1 + 0.2, 1234567890123456.0, -42, 0]
)
def test_parity_number_formats(config, cell):
    snapshot = _snapshot(rows=({"revenue": cell, "margin": 0.5},))
    spec = _spec(snapshot)
    oracle, native = _both(spec, snapshot, config)
    _assert_identical(oracle, native)


def test_bar_with_integer_beyond_exact_double_range_fails_closed(config):
    snapshot = _snapshot(rows=({"revenue": 2**53 + 1, "margin": 0.5},))
    scenes = (
        MotionScene(
            scene_id="revenue",
            kind="bar",
            bar_maximum=1e300,
            title="Ingresos",
            binding=MotionBinding(row=0, column="revenue", evidence_id="evidence-a"),
        ),
    )
    spec = _spec(snapshot, scenes=scenes)
    with pytest.raises(RustMotionUnsupported):
        _native(spec, snapshot, config)


@pytest.mark.parametrize("cell,expected", [(200.0, "fuera"), (-1.0, "fuera")])
def test_bar_range_violations_rejected(config, cell, expected):
    snapshot = _snapshot(rows=({"revenue": cell, "margin": 0.5},))
    scenes = (
        MotionScene(
            scene_id="revenue",
            kind="bar",
            bar_maximum=100.0,
            title="Ingresos",
            binding=MotionBinding(row=0, column="revenue", evidence_id="evidence-a"),
        ),
    )
    spec = _spec(snapshot, scenes=scenes)
    with pytest.raises(ValueError, match="escala"):
        compile_motion_python(spec, snapshot, font_family="Inter")
    with pytest.raises(RustMotionError):
        _native(spec, snapshot, config)


def test_parity_timeline_ties_and_exact_180_seconds(config):
    snapshot = _snapshot()
    scenes = (
        MotionScene(
            scene_id="a",
            title="A",
            duration_seconds=2.0005,
            binding=MotionBinding(row=0, column="revenue", evidence_id="evidence-a"),
        ),
        MotionScene(
            scene_id="b",
            title="B",
            duration_seconds=4.001,
            binding=MotionBinding(row=0, column="margin", evidence_id="evidence-a"),
        ),
    )
    spec = _spec(snapshot, scenes=scenes)
    oracle, native = _both(spec, snapshot, config)
    _assert_identical(oracle, native)
    assert "00:00:02.001 --> 00:00:06.002" in native.captions_vtt
    full = tuple(
        MotionScene(
            scene_id=f"s{index}",
            title=str(index),
            duration_seconds=12.0,
            binding=MotionBinding(row=0, column="revenue", evidence_id="evidence-a"),
        )
        for index in range(15)
    )
    spec = _spec(snapshot, scenes=full)
    oracle, native = _both(spec, snapshot, config)
    _assert_identical(oracle, native)
    assert native.manifest["duration_seconds"] == 180.0
    assert native.captions_vtt.endswith("00:02:48.000 --> 00:03:00.000\n14: 42\n")


def _direct_request(binary: Path, payload: bytes) -> dict:
    process = subprocess.run(
        [str(binary)],
        input=payload,
        capture_output=True,
        timeout=30,
        shell=False,
    )
    return json.loads(process.stdout.decode("utf-8"))


@pytest.mark.parametrize(
    "mutation",
    [
        "unknown_evidence",
        "unknown_column",
        "row_out_of_range",
        "string_cell",
        "bool_cell",
        "bar_over_maximum",
        "bar_negative",
        "bar_without_maximum",
        "duplicate_scene",
        "bad_scene_id",
        "nonfinite_token",
    ],
)
def test_native_rejects_invalid_structures(binary, mutation):
    if mutation in {"string_cell", "bool_cell"}:
        cell = "42" if mutation == "string_cell" else True
        snapshot = _snapshot(rows=({"revenue": cell, "margin": 0.5},))
    elif mutation == "bar_over_maximum":
        snapshot = _snapshot(rows=({"revenue": 200.0, "margin": 0.5},))
    elif mutation == "bar_negative":
        snapshot = _snapshot(rows=({"revenue": -1.0, "margin": 0.5},))
    else:
        snapshot = _snapshot(rows=({"revenue": 42, "margin": 0.5},))
    snapshot_json = snapshot.model_dump_json()
    if mutation == "nonfinite_token":
        snapshot_json = snapshot_json.replace('"revenue":42', '"revenue":NaN')
    spec = _spec(snapshot)
    spec_dict = json.loads(spec.model_dump_json())
    scene = spec_dict["scenes"][0]
    if mutation == "unknown_evidence":
        scene["binding"]["evidence_id"] = "missing"
    elif mutation == "unknown_column":
        scene["binding"]["column"] = "missing"
    elif mutation == "row_out_of_range":
        scene["binding"]["row"] = 5
    elif mutation in {"bar_over_maximum", "bar_negative"}:
        scene["kind"] = "bar"
        scene["bar_maximum"] = 10.0
    elif mutation == "bar_without_maximum":
        scene["kind"] = "bar"
    elif mutation == "bad_scene_id":
        scene["scene_id"] = "Revenue"
    elif mutation == "nonfinite_token":
        spec_dict["snapshot_hash"] = "0" * 64
    if mutation == "duplicate_scene":
        spec_dict["scenes"] = [scene, json.loads(json.dumps(scene))]
    request = {
        "protocol": 1,
        "font_family": "Inter",
        "spec": spec_dict,
        "snapshot_json": snapshot_json,
    }
    response = _direct_request(binary, json.dumps(request).encode("utf-8"))
    assert response["status"] == "invalid"


def test_native_rejects_protocol_and_hash_mismatch(binary):
    snapshot = _snapshot()
    spec = _spec(snapshot)
    good = {
        "protocol": 1,
        "font_family": "Inter",
        "spec": json.loads(spec.model_dump_json()),
        "snapshot_json": snapshot.model_dump_json(),
    }
    assert _direct_request(binary, json.dumps(good).encode("utf-8"))["status"] == "ok"
    wrong_protocol = dict(good, protocol=2)
    assert (
        _direct_request(binary, json.dumps(wrong_protocol).encode("utf-8"))["status"] == "invalid"
    )
    wrong_hash = json.loads(json.dumps(good))
    wrong_hash["spec"]["snapshot_hash"] = "0" * 64
    assert _direct_request(binary, json.dumps(wrong_hash).encode("utf-8"))["status"] == "invalid"
    malformed = b"{not json"
    assert _direct_request(binary, malformed)["status"] == "invalid"


def test_fake_binary_output_fails_closed():
    garbage_cases = [
        b"",
        b"not json",
        b'{"protocol":2,"status":"ok"}',
        b'{"protocol":1,"status":"ok"}',
        b'{"protocol":1,"status":"ok","cargo_toml":"x","rust_source":"x","captions_vtt":"x","manifest":"not-an-object"}',
        json.dumps({"protocol": 1, "status": "self-declared-success"}).encode("utf-8"),
        b'{"protocol":1,"status":"ok","cargo_toml":"' + b"a" * 20_000_000 + b'"}',
    ]
    for garbage in garbage_cases:
        with pytest.raises(RustMotionError):
            _parse_response(garbage)


def test_self_asserted_manifest_with_wrong_provenance_fails(binary, config):
    from apps.dataviz_service.motion import rust_engine

    snapshot = _snapshot()
    spec = _spec(snapshot)
    payload = _request_bytes(spec, snapshot, "Inter")
    process = subprocess.run([str(binary)], input=payload, capture_output=True, timeout=30)
    response = json.loads(process.stdout)
    assert response["status"] == "ok"
    forged = json.loads(process.stdout)
    forged["manifest"]["tenant_id"] = "other-tenant"
    compiled = rust_engine.CompiledMotion(
        cargo_toml=response["cargo_toml"],
        rust_source=response["rust_source"],
        captions_vtt=response["captions_vtt"],
        manifest=forged["manifest"],
    )
    with pytest.raises(RustMotionError):
        rust_engine._validate_compiled(spec, snapshot, compiled)


@pytest.mark.parametrize(
    "mutation",
    [
        "cargo",
        "source",
        "caption",
        "bool_verified",
        "missing_audio",
        "duplicate_protocol",
        "nonfinite_extra",
    ],
)
def test_well_formed_forged_worker_output_fails_closed(config, monkeypatch, mutation):
    snapshot = _snapshot()
    spec = _spec(snapshot)
    compiled = compile_motion_python(spec, snapshot, font_family="Inter")
    response: dict[str, Any] = {
        "protocol": 1,
        "status": "ok",
        "cargo_toml": compiled.cargo_toml,
        "rust_source": compiled.rust_source,
        "captions_vtt": compiled.captions_vtt,
        "manifest": dict(compiled.manifest),
    }
    if mutation == "cargo":
        response["cargo_toml"] = "not valid TOML"
    elif mutation == "source":
        response["rust_source"] += "\nfn undeclared_template_function() {}\n"
    elif mutation == "caption":
        response["captions_vtt"] = response["captions_vtt"].replace("Ingresos: 42", "Invented: 999")
    elif mutation == "bool_verified":
        response["manifest"]["render_verified"] = 0
    elif mutation == "missing_audio":
        del response["manifest"]["audio"]
    elif mutation == "nonfinite_extra":
        response["manifest"]["untrusted_extra"] = float("nan")
    payload = json.dumps(response).encode()
    if mutation == "duplicate_protocol":
        payload = payload.replace(b'"protocol": 1', b'"protocol": 1, "protocol": 1', 1)
    monkeypatch.setattr("apps.dataviz_service.motion.rust_engine._invoke", lambda *_args: payload)
    with pytest.raises(RustMotionError):
        _native(spec, snapshot, config)


def test_unicode_column_reference_uses_contract_character_limit(config):
    column = "列" * 100
    snapshot = _snapshot(columns=(column,), rows=({column: 42},))
    scenes = (
        MotionScene(
            scene_id="revenue",
            title="Revenue",
            binding=MotionBinding(row=0, column=column, evidence_id="evidence-a"),
        ),
    )
    oracle, native = _both(_spec(snapshot, scenes=scenes), snapshot, config)
    _assert_identical(oracle, native)


def test_finite_large_bar_values_do_not_generate_nonfinite_source(config):
    snapshot = _snapshot(rows=({"revenue": 1e308, "margin": 0.5},))
    scenes = (
        MotionScene(
            scene_id="revenue",
            kind="bar",
            bar_maximum=1e308,
            title="Revenue",
            binding=MotionBinding(row=0, column="revenue", evidence_id="evidence-a"),
        ),
    )
    oracle, native = _both(_spec(snapshot, scenes=scenes), snapshot, config)
    for compiled in (oracle, native):
        assert "animate 0.5_f32 => 1536.000000_f32" in compiled.rust_source


def test_shadow_compiles_python_oracle_only_once(config, monkeypatch):
    from apps.dataviz_service.motion import compiler

    calls: list[int] = []
    templates: list[int] = []
    original = compile_motion_python
    render = compiler._render_templates

    def counted(*args, **kwargs):
        calls.append(1)
        return original(*args, **kwargs)

    def render_counted(*args, **kwargs):
        templates.append(1)
        return render(*args, **kwargs)

    monkeypatch.setattr("apps.dataviz_service.motion.compiler.compile_motion_python", counted)
    monkeypatch.setattr("apps.dataviz_service.motion.rust_engine.compile_motion_python", counted)
    monkeypatch.setattr("apps.dataviz_service.motion.compiler._render_templates", render_counted)
    monkeypatch.setattr("apps.dataviz_service.motion.rust_engine._render_templates", render_counted)
    compile_motion(
        _spec(_snapshot()),
        _snapshot(),
        font_family="Inter",
        config=MotionCompileConfig(mode="shadow", binary=config.binary),
    )
    assert len(calls) == 1
    assert len(templates) == 1


@pytest.mark.parametrize("token", [b"1e500", b"-1e500"])
def test_response_overflowing_float_is_rejected_before_validation(token):
    response = (
        b'{"protocol":1,"status":"ok","cargo_toml":"x","rust_source":"x",'
        b'"captions_vtt":"x","manifest":{"duration_seconds":' + token + b"}}"
    )
    with pytest.raises(RustMotionError):
        _parse_response(response)


def test_unavailable_and_crashing_binaries_fail_closed(config, monkeypatch):
    missing = MotionCompileConfig(mode="rust", binary=Path(r"C:\nope\missing.exe"))
    with pytest.raises(RustMotionError, match="unavailable"):
        compile_motion(_spec(_snapshot()), _snapshot(), font_family="Inter", config=missing)
    python = Path(sys.executable)
    if os.name == "nt" and python.suffix.lower() == ".exe":
        crashing = MotionCompileConfig(mode="rust", binary=python, timeout_seconds=5)
        with pytest.raises(RustMotionError):
            compile_motion(
                _spec(_snapshot()),
                _snapshot(),
                font_family="Inter",
                config=crashing,
            )
    tight = MotionCompileConfig(mode="rust", binary=config.binary, timeout_seconds=0.0001)
    with pytest.raises(RustMotionError, match="deadline"):
        compile_motion(_spec(_snapshot()), _snapshot(), font_family="Inter", config=tight)


def test_rust_mode_survives_python_oracle_failure(config, monkeypatch):
    snapshot = _snapshot()
    spec = _spec(snapshot)
    oracle = compile_motion_python(spec, snapshot, font_family="Inter")

    def broken(*args, **kwargs):
        raise AssertionError("python oracle patched to fail")

    monkeypatch.setattr("apps.dataviz_service.motion.compiler.compile_motion_python", broken)
    monkeypatch.setattr("apps.dataviz_service.motion.rust_engine.compile_motion_python", broken)
    native = compile_motion(spec, snapshot, font_family="Inter", config=config)
    _assert_identical(oracle, native)


def test_shadow_status_logs_bounded_outcome(binary, caplog):
    snapshot = _snapshot()
    spec = _spec(snapshot)
    with caplog.at_level(logging.INFO, logger="apps.dataviz_service.motion.rust_engine"):
        status = shadow_compile_status(
            spec,
            snapshot,
            font_family="Inter",
            config=MotionCompileConfig(mode="rust", binary=binary),
        )
    assert status == {"status": "ok", "identical": True}
    assert len(caplog.records) == 1
    record = caplog.records[0]
    assert record.message == "motion_shadow_compile_status"
    assert record.status == "ok"
    assert record.identical is True


def test_environment_selects_mode_and_binary(binary, monkeypatch):
    snapshot = _snapshot()
    spec = _spec(snapshot)
    monkeypatch.setenv("DATAVIZ_MOTION_COMPILE_MODE", "rust")
    monkeypatch.setenv("DATAVIZ_MOTION_COMPILE_BINARY", str(binary))
    from_environment = MotionCompileConfig.from_environment()
    assert from_environment.mode == "rust"
    native = compile_motion(spec, snapshot, font_family="Inter")
    assert native.manifest["engine"] == "fframes"
    monkeypatch.setenv("DATAVIZ_MOTION_COMPILE_MODE", "python")
    assert MotionCompileConfig.from_environment().mode == "python"


def test_worker_prepare_uses_native_templates_when_configured(tmp_path, binary, monkeypatch):
    from apps.dataviz_service.motion.worker import MotionWorker

    def prepare(font_family="Inter"):
        root = tmp_path / f"jobs-{font_family is not None}"
        font = tmp_path / "font.ttf"
        font.write_bytes(b"server-configured-font-fixture")
        worker = MotionWorker(
            root,
            authorize=lambda _: True,
            approve_render=lambda _: False,
            font_file=font,
            font_family=font_family,
            clock=lambda: datetime(2026, 10, 8, tzinfo=UTC),
        )
        return worker, worker.prepare(_spec(_snapshot()), _snapshot())

    _, python_job = prepare()
    monkeypatch.setenv("DATAVIZ_MOTION_COMPILE_MODE", "rust")
    monkeypatch.setenv("DATAVIZ_MOTION_COMPILE_BINARY", str(binary))
    _, native_job = prepare()
    for name in ("Cargo.toml", "src/main.rs", "captions.vtt", "manifest.json", "motion.json"):
        assert (python_job.directory / name).read_bytes() == (
            native_job.directory / name
        ).read_bytes()
