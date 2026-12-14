from __future__ import annotations

import logging
import random
import subprocess
import sys
from pathlib import Path
from typing import Any

import pytest

from core.rust_binary import workspace_binary
from core.validation import rust_visual_similarity as bridge
from core.validation import visual_similarity as similarity
from core.validation.visual_similarity import (
    ComparisonStatus,
    VisualComparison,
    VisualRegion,
    compare_rgb_buffers,
)

ROOT = Path(__file__).resolve().parents[2]
BINARY = workspace_binary("dataviz-visual-similarity")
LOGGER = "core.validation.rust_visual_similarity"
WHITE = bytes([255, 255, 255])


@pytest.fixture(autouse=True)
def worker(monkeypatch: pytest.MonkeyPatch) -> None:
    assert BINARY.is_file()
    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    monkeypatch.setenv(bridge.BINARY_ENV, str(BINARY))


def _whole(width: int, height: int, **limits: float) -> VisualRegion:
    return VisualRegion("whole", 0, 0, width, height, **limits)


def _passed() -> tuple[bytes, bytes, int, int, tuple[VisualRegion, ...]]:
    pixels = WHITE * 16
    return pixels, pixels, 4, 4, (_whole(4, 4),)


def _warning() -> tuple[bytes, bytes, int, int, tuple[VisualRegion, ...]]:
    reference = WHITE * 100
    actual = bytearray(reference)
    for pixel in range(5):
        actual[pixel * 3 : pixel * 3 + 3] = bytes([0, 255, 255])
    region = _whole(10, 10, max_mean_difference=1.0, max_ink_loss=1.0)
    return reference, bytes(actual), 10, 10, (region,)


def _failed() -> tuple[bytes, bytes, int, int, tuple[VisualRegion, ...]]:
    reference = bytearray(WHITE * 16)
    for pixel in range(8):
        reference[pixel * 3 : pixel * 3 + 3] = bytes([20, 20, 20])
    return bytes(reference), WHITE * 16, 4, 4, (_whole(4, 4),)


def _extra_ink() -> tuple[bytes, bytes, int, int, tuple[VisualRegion, ...]]:
    actual = bytearray(WHITE * 4)
    actual[0:3] = bytes([0, 0, 0])
    return WHITE * 4, bytes(actual), 2, 2, (_whole(2, 2),)


def _multi_region() -> tuple[bytes, bytes, int, int, tuple[VisualRegion, ...]]:
    reference, actual, width, height, _ = _warning()
    regions = (
        VisualRegion("warn", 0, 0, 10, 10, max_mean_difference=1.0, max_ink_loss=1.0),
        VisualRegion("clean", 5, 5, 5, 5),
        VisualRegion("fail", 0, 0, 5, 1, max_changed_ratio=0.01, max_mean_difference=1.0),
        VisualRegion("strip", 2, 3, 7, 2),
    )
    return reference, actual, width, height, regions


def _noisy() -> tuple[bytes, bytes, int, int, tuple[VisualRegion, ...]]:
    rng = random.Random(1)
    width, height = 23, 17
    reference = bytearray(rng.randbytes(width * height * 3))
    actual = bytearray(reference)
    for _ in range(40):
        actual[rng.randrange(len(actual))] = rng.randrange(256)
    regions = (
        VisualRegion("a", 0, 0, width, height, 0.5, 0.5, 0.5),
        VisualRegion("b", 3, 4, 11, 9, 0.01, 0.02, 0.03),
        VisualRegion("c", 22, 16, 1, 1, 1.0, 1.0, 1.0),
    )
    return bytes(reference), bytes(actual), width, height, regions


def _rgba() -> tuple[bytes, bytes, int, int, tuple[VisualRegion, ...]]:
    reference = bytes([10, 20, 30, 255, 200, 200, 200, 255, 250, 250, 250, 0, 0, 0, 0, 255])
    actual = bytes([10, 20, 30, 0, 90, 200, 200, 7, 250, 250, 250, 255, 255, 255, 255, 1])
    loose = VisualRegion("loose", 0, 0, 2, 2, 1.0, 1.0, 1.0)
    return reference, actual, 2, 2, (loose, VisualRegion("tail", 1, 1, 1, 1))


SCENARIOS = {
    "passed": (_passed, 3),
    "warning": (_warning, 3),
    "failed": (_failed, 3),
    "extra_ink": (_extra_ink, 3),
    "multi_region": (_multi_region, 3),
    "noisy": (_noisy, 3),
    "rgba": (_rgba, 4),
}


def _kwargs(
    scenario: str,
) -> tuple[bytes, bytes, dict[str, Any]]:
    build, channels = SCENARIOS[scenario]
    reference, actual, width, height, regions = build()
    return (
        reference,
        actual,
        {"width": width, "height": height, "regions": regions, "channels": channels},
    )


@pytest.mark.parametrize("scenario", sorted(SCENARIOS))
def test_native_matches_python_oracle_exactly(
    monkeypatch: pytest.MonkeyPatch, scenario: str
) -> None:
    reference, actual, kwargs = _kwargs(scenario)
    monkeypatch.setenv(bridge.MODE_ENV, "python")
    expected = compare_rgb_buffers(reference, actual, page_id="page", **kwargs)
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    native = compare_rgb_buffers(reference, actual, page_id="page", **kwargs)
    assert isinstance(native, VisualComparison)
    assert native == expected
    assert bridge._same(native, expected)
    assert all(isinstance(region.status, ComparisonStatus) for region in native.regions)
    if scenario in {"passed", "warning", "failed"}:
        assert native.status == ComparisonStatus(scenario)
    elif scenario == "extra_ink":
        assert native.regions[0].ink_loss == 0.0
    elif scenario == "multi_region":
        assert [region.name for region in native.regions] == ["warn", "clean", "fail", "strip"]
        assert native.status is ComparisonStatus.FAILED


@pytest.mark.parametrize("kind", [bytearray, memoryview])
def test_buffer_types_match_bytes(kind: Any) -> None:
    reference, actual, kwargs = _kwargs("multi_region")
    expected = similarity._compare_rgb_buffers_python(reference, actual, **kwargs)
    converted = bridge.compare_rgb_buffers_native(
        kind(bytearray(reference)), kind(bytearray(actual)), **kwargs
    )
    assert converted == expected


def test_shadow_logs_match_and_returns_python_result(
    monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture
) -> None:
    monkeypatch.setenv(bridge.MODE_ENV, "shadow")
    reference, actual, kwargs = _kwargs("warning")
    expected = similarity._compare_rgb_buffers_python(reference, actual, **kwargs)
    with caplog.at_level(logging.INFO, logger=LOGGER):
        assert compare_rgb_buffers(reference, actual, **kwargs) == expected
    assert "rust_visual_similarity status=match" in caplog.text


def test_shadow_logs_mismatch_without_changing_result(
    monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture
) -> None:
    monkeypatch.setenv(bridge.MODE_ENV, "shadow")
    reference, actual, kwargs = _kwargs("passed")
    expected = similarity._compare_rgb_buffers_python(reference, actual, **kwargs)
    skewed = VisualComparison("", ComparisonStatus.FAILED, expected.regions)
    monkeypatch.setattr(bridge, "compare_rgb_buffers_native", lambda *_a, **_k: skewed)
    with caplog.at_level(logging.INFO, logger=LOGGER):
        assert compare_rgb_buffers(reference, actual, **kwargs) == expected
    assert "status=mismatch" in caplog.text


def test_shadow_swallows_native_rejection(
    monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture
) -> None:
    monkeypatch.setenv(bridge.MODE_ENV, "shadow")
    monkeypatch.setenv(bridge.BINARY_ENV, "relative.exe")
    reference, actual, kwargs = _kwargs("passed")
    with caplog.at_level(logging.INFO, logger=LOGGER):
        result = compare_rgb_buffers(reference, actual, **kwargs)
    assert result.status is ComparisonStatus.PASSED
    assert "status=rejected" in caplog.text


def test_shadow_reports_python_error_and_reraises(
    monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture
) -> None:
    monkeypatch.setenv(bridge.MODE_ENV, "shadow")
    reference, actual, kwargs = _kwargs("passed")
    kwargs["regions"] = (VisualRegion("bad", 1, 1, 4, 4),)
    with caplog.at_level(logging.INFO, logger=LOGGER), pytest.raises(ValueError, match="bounds"):
        compare_rgb_buffers(reference, actual, **kwargs)
    assert "status=python_error" in caplog.text


def test_rust_mode_rejects_bad_binaries_without_fallback(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    reference, actual, kwargs = _kwargs("passed")
    wrong_ext = tmp_path / "worker.bat"
    wrong_ext.write_text("@echo off\n", encoding="ascii")
    garbage = tmp_path / "garbage.exe"
    garbage.write_bytes(b"not an executable")
    for value in (
        "relative/dataviz-visual-similarity.exe",
        str(tmp_path / "does_not_exist.exe"),
        "",
        str(wrong_ext),
        str(tmp_path),
        str(garbage),
    ):
        monkeypatch.setenv(bridge.BINARY_ENV, value)
        with pytest.raises(bridge.RustVisualSimilarityError):
            compare_rgb_buffers(reference, actual, **kwargs)


def test_rust_mode_fails_closed_when_worker_exits_nonzero(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    monkeypatch.setenv(bridge.BINARY_ENV, sys.executable)
    reference, actual, kwargs = _kwargs("passed")
    with pytest.raises(bridge.RustVisualSimilarityError):
        compare_rgb_buffers(reference, actual, **kwargs)


def test_rust_mode_fails_closed_when_spawn_is_blocked(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv(bridge.MODE_ENV, "rust")

    def blocked(*_args: Any, **_kwargs: Any) -> Any:
        raise OSError("spawn blocked")

    monkeypatch.setattr(subprocess, "Popen", blocked)
    reference, actual, kwargs = _kwargs("passed")
    with pytest.raises(bridge.RustVisualSimilarityError):
        compare_rgb_buffers(reference, actual, **kwargs)


def _rust_error(monkeypatch: pytest.MonkeyPatch, reference: Any, actual: Any, **kwargs: Any) -> str:
    monkeypatch.setenv(bridge.MODE_ENV, "rust")

    def forbid(*_args: Any, **_kwargs: Any) -> Any:
        raise AssertionError("invalid input must be rejected before spawning")

    monkeypatch.setattr(subprocess, "Popen", forbid)
    with pytest.raises(bridge.RustVisualSimilarityError) as caught:
        compare_rgb_buffers(reference, actual, **kwargs)
    return str(caught.value)


def test_rust_mode_rejects_out_of_bounds_region(monkeypatch: pytest.MonkeyPatch) -> None:
    pixels = WHITE * 4
    message = _rust_error(
        monkeypatch, pixels, pixels, width=2, height=2, regions=(VisualRegion("bad", 1, 1, 2, 2),)
    )
    assert "bounds" in message


def test_rust_mode_rejects_invalid_scalars_and_lengths(monkeypatch: pytest.MonkeyPatch) -> None:
    pixels = WHITE * 4
    good = {"width": 2, "height": 2, "regions": (_whole(2, 2),)}
    assert "length" in _rust_error(monkeypatch, pixels[:-1], pixels, **good)
    assert "length" in _rust_error(monkeypatch, pixels, pixels + b"\x00", **good)
    assert "positive" in _rust_error(monkeypatch, pixels, pixels, **{**good, "width": 0})
    assert "positive" in _rust_error(monkeypatch, pixels, pixels, **{**good, "channels": 5})
    assert "changed_channel_delta" in _rust_error(
        monkeypatch, pixels, pixels, **good, changed_channel_delta=256
    )
    assert "changed_channel_delta" in _rust_error(
        monkeypatch, pixels, pixels, **good, changed_channel_delta=-1
    )
    assert "background_floor" in _rust_error(
        monkeypatch, pixels, pixels, **good, background_floor=256
    )
    assert "region" in _rust_error(monkeypatch, pixels, pixels, **{**good, "regions": ()})
    assert "int" in _rust_error(monkeypatch, pixels, pixels, **{**good, "width": 2.0})
    assert "int" in _rust_error(monkeypatch, pixels, pixels, **{**good, "width": True})
    assert "page_id" in _rust_error(monkeypatch, pixels, pixels, **good, page_id=1)


def test_rust_mode_rejects_bad_buffer_types(monkeypatch: pytest.MonkeyPatch) -> None:
    pixels = WHITE * 4
    good = {"width": 2, "height": 2, "regions": (_whole(2, 2),)}
    assert "bytes" in _rust_error(monkeypatch, list(pixels), pixels, **good)
    assert "bytes" in _rust_error(monkeypatch, pixels, "x" * 12, **good)
    assert "bytes" in _rust_error(
        monkeypatch, memoryview(pixels).cast("B", (12, 1)), pixels, **good
    )
    assert "bytes" in _rust_error(monkeypatch, memoryview(bytearray(24))[::2], pixels, **good)
    assert "bytes" in _rust_error(monkeypatch, memoryview(bytearray(24)).cast("H"), pixels, **good)


def test_rust_mode_rejects_oversized_buffers(monkeypatch: pytest.MonkeyPatch) -> None:
    width, height = 4096, 1366
    oversized = bytes(width * height * 3)
    assert bridge.MAX_BUFFER_BYTES < len(oversized)
    message = _rust_error(
        monkeypatch,
        oversized,
        oversized,
        width=width,
        height=height,
        regions=(VisualRegion("whole", 0, 0, 1, 1),),
    )
    assert "budget" in message


def test_rust_mode_rejects_region_budget(monkeypatch: pytest.MonkeyPatch) -> None:
    regions = tuple(
        VisualRegion(f"r{index}", 0, 0, 1, 1) for index in range(bridge.MAX_REGIONS + 1)
    )
    assert "budget" in _rust_error(monkeypatch, WHITE, WHITE, width=1, height=1, regions=regions)


def test_rust_mode_rejects_non_text_names(monkeypatch: pytest.MonkeyPatch) -> None:
    region = VisualRegion("ok", 0, 0, 1, 1)
    object.__setattr__(region, "name", "\ud800")
    assert "encodable" in _rust_error(
        monkeypatch, WHITE, WHITE, width=1, height=1, regions=(region,)
    )


def test_maximum_buffer_budget_round_trips() -> None:
    width, height = 2048, 2730
    reference = bytes(width * height * 3)
    assert len(reference) <= bridge.MAX_BUFFER_BYTES
    regions = (VisualRegion("corner", 0, 0, 64, 64),)
    expected = similarity._compare_rgb_buffers_python(
        reference, reference, width=width, height=height, regions=regions
    )
    native = bridge.compare_rgb_buffers_native(
        reference, reference, width=width, height=height, regions=regions
    )
    assert native == expected
