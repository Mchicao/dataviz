from __future__ import annotations

import copy
import hashlib
import json
import logging
import sys
from pathlib import Path
from typing import Any

import pytest

from core.rust_binary import workspace_binary
from core.validation import fidelity_corpus, rust_fidelity_corpus
from core.validation.fidelity_corpus import validate_fidelity_corpus
from core.validation.rust_fidelity_corpus import (
    BINARY_ENV,
    MODE_ENV,
    RustFidelityCorpusError,
)

REPO_ROOT = Path(__file__).resolve().parents[2]
MANIFEST_PATH = REPO_ROOT / "tests" / "fixtures" / "dataviz_fidelity" / "manifest.json"
RELEASE_BINARY = (
    workspace_binary("dataviz-fidelity-corpus")
)


def _sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def _write_json(path: Path, payload: Any) -> str:
    path.parent.mkdir(parents=True, exist_ok=True)
    raw = json.dumps(payload, separators=(",", ":")).encode("utf-8")
    path.write_bytes(raw)
    return _sha256_bytes(raw)


def _observed_fidelity() -> dict[str, Any]:
    return {
        field: {
            "status": "observed",
            "oracle": f"oracle.{field}",
            "tolerance": {"absolute": 0.01}
            if field in {"timings", "cpu", "heap"}
            else {"mode": "exact"},
            "expected": 10 if field in {"timings", "cpu", "heap"} else "ok",
            "observed": 10.005 if field in {"timings", "cpu", "heap"} else "ok",
            "cause": "captured",
        }
        for field in (
            "axes",
            "colors",
            "layout",
            "filters",
            "actions",
            "timings",
            "dom",
            "cpu",
            "heap",
        )
    }


def _build_accepted_corpus(tmp_path: Path) -> dict[str, Any]:
    src1_sha = _write_json(
        tmp_path / "sources" / "s1.json",
        {
            "demo_id": "d1",
            "rows": [{"Region": "East", "Sales": 40}, {"Region": "West", "Sales": 60.5}],
            "row_count": 2,
        },
    )
    src2_sha = _write_json(
        tmp_path / "sources" / "s2.json",
        {
            "demo_id": "d2",
            "rows": [{"Category": "A", "Profit": 12.25}],
            "row_count": 1,
        },
    )
    src3_path = tmp_path / "sources" / "s3.csv"
    src3_path.parent.mkdir(parents=True, exist_ok=True)
    src3_bytes = b"col1,col2\n1,2\n"
    src3_path.write_bytes(src3_bytes)
    src3_sha = _sha256_bytes(src3_bytes)

    ev1_sha = _write_json(
        tmp_path / "evidence" / "e1.json",
        {
            "demo_id": "d1",
            "source_sha256": src1_sha,
            "observations": {
                "v1": {
                    "numeric": {"observed": 100.5},
                    "visual": {"observed": {"width": 640.0}},
                    "interactive": {"observed": ["click"]},
                    "operational": {"observed": {"ms": 15}},
                }
            },
        },
    )
    ev2_sha = _write_json(
        tmp_path / "evidence" / "e2.json",
        {
            "demo_id": "d2",
            "source_sha256": src2_sha,
            "observations": {
                "v2": {
                    "visual": {"observed": "pass"},
                    "interactive": {"observed": "pass"},
                    "operational": {"observed": 20},
                }
            },
        },
    )
    ev3_sha = _write_json(
        tmp_path / "evidence" / "e3.json",
        {
            "demo_id": "d3",
            "source_sha256": src3_sha,
            "observations": {
                "v3": {
                    "visual": {"observed": "ok"},
                    "interactive": {"observed": "ok"},
                    "operational": {"observed": "ok"},
                }
            },
        },
    )

    def _runtime_check(
        ev_rel: str, ev_sha: str, expected: Any, observed: Any, tol: dict[str, Any]
    ) -> dict[str, Any]:
        return {
            "status": "observed",
            "expected": expected,
            "observed": observed,
            "tolerance": tol,
            "cause": "captured",
            "evidence": {"path": ev_rel, "sha256": ev_sha},
        }

    return {
        "schema_version": "2.0.0",
        "corpus_id": "full-observed",
        "scope_complete": True,
        "acceptance": "accepted",
        "acceptance_reason": "all observed",
        "demos": [
            {
                "id": "d1",
                "complexity": "simple",
                "source": {"kind": "synthetic", "path": "sources/s1.json", "sha256": src1_sha},
                "visuals": [
                    {
                        "id": "v1",
                        "status": "observed",
                        "oracle": "o1",
                        "tolerance": {"absolute": 0.01},
                        "cause": "ok",
                        "fidelity": _observed_fidelity(),
                        "checks": {
                            "numeric": {
                                "status": "observed",
                                "expected": 100.5,
                                "observed": 100.5,
                                "recompute": {"operation": "sum", "field": "Sales"},
                                "tolerance": {"absolute": 0.01},
                                "cause": "sum",
                                "evidence": {"path": "evidence/e1.json", "sha256": ev1_sha},
                            },
                            "semantic": {
                                "status": "observed",
                                "expected": ["Region", "Sales"],
                                "observed": ["Region", "Sales"],
                                "tolerance": {"mode": "exact"},
                                "cause": "exact",
                            },
                            "visual": _runtime_check(
                                "evidence/e1.json",
                                ev1_sha,
                                {"width": 640},
                                {"width": 640.5},
                                {"absolute": 1},
                            ),
                            "interactive": _runtime_check(
                                "evidence/e1.json",
                                ev1_sha,
                                ["click"],
                                ["click"],
                                {"mode": "exact"},
                            ),
                            "operational": _runtime_check(
                                "evidence/e1.json",
                                ev1_sha,
                                {"ms": 12},
                                {"ms": 15},
                                {"absolute": 5},
                            ),
                        },
                    }
                ],
            },
            {
                "id": "d2",
                "complexity": "medium",
                "source": {"kind": "synthetic", "path": "sources/s2.json", "sha256": src2_sha},
                "visuals": [
                    {
                        "id": "v2",
                        "status": "observed",
                        "oracle": "o2",
                        "tolerance": {"absolute": 0.01},
                        "cause": "ok",
                        "fidelity": _observed_fidelity(),
                        "checks": {
                            "numeric": {
                                "status": "observed",
                                "expected": ["Category", "Profit"],
                                "observed": ["Category", "Profit"],
                                "recompute": {
                                    "operation": "fields",
                                    "fields": ["Category", "Profit"],
                                },
                                "tolerance": {"mode": "exact"},
                                "cause": "fields",
                            },
                            "semantic": {
                                "status": "observed",
                                "expected": "ok",
                                "observed": "ok",
                                "tolerance": {"mode": "exact"},
                                "cause": "ok",
                            },
                            "visual": _runtime_check(
                                "evidence/e2.json", ev2_sha, "pass", "pass", {"mode": "exact"}
                            ),
                            "interactive": _runtime_check(
                                "evidence/e2.json", ev2_sha, "pass", "pass", {"mode": "exact"}
                            ),
                            "operational": _runtime_check(
                                "evidence/e2.json", ev2_sha, 19.99, 20.0, {"relative": 0.001}
                            ),
                        },
                    }
                ],
            },
            {
                "id": "d3",
                "complexity": "complex",
                "source": {"kind": "public", "path": "sources/s3.csv", "sha256": src3_sha},
                "visuals": [
                    {
                        "id": "v3",
                        "status": "observed",
                        "oracle": "o3",
                        "tolerance": {"mode": "exact"},
                        "cause": "ok",
                        "fidelity": _observed_fidelity(),
                        "checks": {
                            "numeric": {
                                "status": "not_evaluated",
                                "tolerance": {"mode": "exact"},
                                "cause": "public",
                            }
                            if False
                            else {
                                "status": "observed",
                                "expected": "skip",
                                "observed": "skip",
                                "tolerance": {"mode": "exact"},
                                "cause": "placeholder",
                            },
                            "semantic": {
                                "status": "observed",
                                "expected": "ok",
                                "observed": "ok",
                                "tolerance": {"mode": "exact"},
                                "cause": "ok",
                            },
                            "visual": _runtime_check(
                                "evidence/e3.json", ev3_sha, "ok", "ok", {"mode": "exact"}
                            ),
                            "interactive": _runtime_check(
                                "evidence/e3.json", ev3_sha, "ok", "ok", {"mode": "exact"}
                            ),
                            "operational": _runtime_check(
                                "evidence/e3.json", ev3_sha, "ok", "ok", {"mode": "exact"}
                            ),
                        },
                    }
                ],
            },
        ],
    }


def _blocked_base_manifest() -> dict[str, Any]:
    return json.loads(MANIFEST_PATH.read_text(encoding="utf-8"))


def test_rust_mode_fails_closed_without_python_fallback(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    manifest = _blocked_base_manifest()
    monkeypatch.setenv(MODE_ENV, "rust")
    monkeypatch.setenv(BINARY_ENV, sys.executable)
    monkeypatch.setattr(
        fidelity_corpus,
        "_validate_fidelity_corpus_python",
        lambda *args, **kwargs: pytest.fail("python oracle must not run in rust mode"),
    )
    with pytest.raises(RustFidelityCorpusError):
        validate_fidelity_corpus(manifest, root=REPO_ROOT)


def test_verify_report_rejects_tampered_payload() -> None:
    manifest = _blocked_base_manifest()
    expected = fidelity_corpus._validate_fidelity_corpus_python(manifest, root=REPO_ROOT)
    tampered = copy.deepcopy(expected)
    tampered["accepted"] = True
    with pytest.raises(RustFidelityCorpusError):
        rust_fidelity_corpus._verify_report(tampered, manifest)
    wrong_counts = copy.deepcopy(expected)
    wrong_counts["counts"]["observed"] = 99
    with pytest.raises(RustFidelityCorpusError):
        rust_fidelity_corpus._verify_report(wrong_counts, manifest)


def test_symlink_artifact_inside_root_is_rejected(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    if not RELEASE_BINARY.is_file():
        pytest.skip("release binary not built")
    target = tmp_path / "outside.json"
    target.write_text('{"demo_id":"d1","rows":[{"Sales":1}],"row_count":1}', encoding="utf-8")
    link = tmp_path / "linked.json"
    try:
        link.symlink_to(target)
    except OSError:
        pytest.skip("symlinks require privilege on this Windows host")
    manifest = _blocked_base_manifest()
    manifest["demos"][0]["source"]["path"] = "linked.json"
    monkeypatch.setenv(MODE_ENV, "rust")
    monkeypatch.setenv(BINARY_ENV, str(RELEASE_BINARY))
    with pytest.raises(RustFidelityCorpusError, match="symlink"):
        validate_fidelity_corpus(manifest, root=tmp_path)


def test_rust_mode_matches_python_on_fixture_and_accepted_corpus(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    if not RELEASE_BINARY.is_file():
        pytest.skip("release binary not built")
    fixture_manifest = _blocked_base_manifest()
    accepted_manifest = _build_accepted_corpus(tmp_path)
    accepted_manifest["demos"][2]["visuals"][0]["status"] = "blocked"
    accepted_manifest["demos"][2]["visuals"][0]["checks"]["numeric"] = {
        "status": "blocked",
        "tolerance": {"mode": "exact"},
        "cause": "public source",
    }
    accepted_manifest["acceptance"] = "blocked"
    accepted_manifest["acceptance_reason"] = "d3 numeric blocked"

    fully_accepted = _build_accepted_corpus(tmp_path / "full")
    s3_json_sha = _write_json(
        tmp_path / "full" / "sources" / "s3.json",
        {"demo_id": "d3", "rows": [{"Sales": 5}], "row_count": 1},
    )
    e3_json_sha = _write_json(
        tmp_path / "full" / "evidence" / "e3.json",
        {
            "demo_id": "d3",
            "source_sha256": s3_json_sha,
            "observations": {
                "v3": {
                    "visual": {"observed": "ok"},
                    "interactive": {"observed": "ok"},
                    "operational": {"observed": "ok"},
                }
            },
        },
    )
    fully_accepted["demos"][2]["source"] = {
        "kind": "synthetic",
        "path": "sources/s3.json",
        "sha256": s3_json_sha,
    }
    for dim in ("visual", "interactive", "operational"):
        fully_accepted["demos"][2]["visuals"][0]["checks"][dim]["evidence"]["sha256"] = e3_json_sha
    fully_accepted["demos"][2]["visuals"][0]["checks"]["numeric"] = {
        "status": "observed",
        "expected": 5,
        "observed": 5.0,
        "recompute": {"operation": "sum", "field": "Sales"},
        "tolerance": {"absolute": 0.01},
        "cause": "sum",
    }

    unrooted_manifest = _blocked_base_manifest()
    for demo in unrooted_manifest["demos"]:
        for visual in demo["visuals"]:
            num_chk = visual["checks"]["numeric"]
            if num_chk["status"] == "observed":
                num_chk["status"] = "blocked"
                num_chk.pop("expected", None)
                num_chk.pop("observed", None)

    expected_fixture_rooted = fidelity_corpus._validate_fidelity_corpus_python(
        fixture_manifest, root=REPO_ROOT
    )
    expected_unrooted = fidelity_corpus._validate_fidelity_corpus_python(
        unrooted_manifest, root=None
    )
    expected_partial = fidelity_corpus._validate_fidelity_corpus_python(
        accepted_manifest, root=tmp_path
    )
    expected_full = fidelity_corpus._validate_fidelity_corpus_python(
        fully_accepted, root=tmp_path / "full"
    )

    monkeypatch.setenv(MODE_ENV, "rust")
    monkeypatch.setenv(BINARY_ENV, str(RELEASE_BINARY))
    monkeypatch.setattr(
        fidelity_corpus,
        "_validate_fidelity_corpus_python",
        lambda *args, **kwargs: pytest.fail("python oracle must not run in rust mode"),
    )

    assert validate_fidelity_corpus(fixture_manifest, root=REPO_ROOT) == expected_fixture_rooted
    assert validate_fidelity_corpus(unrooted_manifest, root=None) == expected_unrooted
    assert validate_fidelity_corpus(accepted_manifest, root=tmp_path) == expected_partial
    assert validate_fidelity_corpus(fully_accepted, root=tmp_path / "full") == expected_full


def test_rust_mode_value_error_parity(monkeypatch: pytest.MonkeyPatch, tmp_path: Path) -> None:
    if not RELEASE_BINARY.is_file():
        pytest.skip("release binary not built")

    bad_schema = _blocked_base_manifest()
    bad_schema["schema_version"] = "1.0.0"

    bad_path_traversal = _blocked_base_manifest()
    bad_path_traversal["demos"][0]["source"]["path"] = "../escape.json"

    bad_missing_file = _blocked_base_manifest()
    bad_missing_file["demos"][0]["source"]["path"] = "sources/missing.json"

    bad_sha = _blocked_base_manifest()
    bad_sha["demos"][0]["source"]["sha256"] = "0" * 64

    bad_complexity = _blocked_base_manifest()
    bad_complexity["demos"][2]["complexity"] = "simple"

    bad_missing_fields = _blocked_base_manifest()
    del bad_missing_fields["demos"][0]["visuals"][0]["fidelity"]["axes"]

    bad_missing_dims = _blocked_base_manifest()
    del bad_missing_dims["demos"][0]["visuals"][0]["checks"]["visual"]

    bad_accepted = _blocked_base_manifest()
    bad_accepted["acceptance"] = "accepted"

    bad_json_source = _blocked_base_manifest()
    raw_bad_src = b"{not json"
    (tmp_path / "bad.json").write_bytes(raw_bad_src)
    bad_json_source["demos"][0]["source"]["path"] = "bad.json"
    bad_json_source["demos"][0]["source"]["sha256"] = _sha256_bytes(raw_bad_src)

    bad_runtime_unrooted = _blocked_base_manifest()
    bad_runtime_unrooted["demos"][0]["visuals"][0]["checks"]["visual"] = {
        "status": "observed",
        "expected": 1,
        "observed": 1,
        "tolerance": {"absolute": 0},
        "cause": "unrooted",
    }

    bad_numeric_recompute = _blocked_base_manifest()
    bad_numeric_recompute["demos"][0]["visuals"][0]["checks"]["numeric"]["observed"] = 999.0

    bad_semantic = _blocked_base_manifest()
    bad_semantic["demos"][0]["visuals"][0]["checks"]["semantic"]["observed"] = ["Other"]

    cases: list[tuple[dict[str, Any], Path | None]] = [
        (bad_schema, REPO_ROOT),
        (bad_path_traversal, REPO_ROOT),
        (bad_missing_file, REPO_ROOT),
        (bad_sha, REPO_ROOT),
        (bad_complexity, REPO_ROOT),
        (bad_missing_fields, REPO_ROOT),
        (bad_missing_dims, REPO_ROOT),
        (bad_accepted, REPO_ROOT),
        (bad_json_source, tmp_path),
        (_blocked_base_manifest(), None),
        (bad_runtime_unrooted, None),
        (bad_numeric_recompute, REPO_ROOT),
        (bad_semantic, REPO_ROOT),
    ]

    expected_messages: list[str] = []
    for manifest, root in cases:
        with pytest.raises(ValueError) as exc_info:
            fidelity_corpus._validate_fidelity_corpus_python(manifest, root=root)
        expected_messages.append(str(exc_info.value))

    monkeypatch.setenv(MODE_ENV, "rust")
    monkeypatch.setenv(BINARY_ENV, str(RELEASE_BINARY))
    monkeypatch.setattr(
        fidelity_corpus,
        "_validate_fidelity_corpus_python",
        lambda *args, **kwargs: pytest.fail("python oracle must not run in rust mode"),
    )

    for (manifest, root), expected_msg in zip(cases, expected_messages, strict=True):
        with pytest.raises(ValueError) as rust_exc:
            validate_fidelity_corpus(manifest, root=root)
        assert str(rust_exc.value) == expected_msg


def test_shadow_mode_logs_match_rejected_and_python_error(
    monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture
) -> None:
    if not RELEASE_BINARY.is_file():
        pytest.skip("release binary not built")
    manifest = _blocked_base_manifest()
    caplog.set_level(logging.INFO, logger=rust_fidelity_corpus.__name__)
    monkeypatch.setenv(MODE_ENV, "shadow")
    monkeypatch.setenv(BINARY_ENV, str(RELEASE_BINARY))
    res = validate_fidelity_corpus(manifest, root=REPO_ROOT)
    assert res["visual_count"] == 6
    assert "rust_fidelity_corpus status=match" in caplog.text

    caplog.clear()
    monkeypatch.setenv(BINARY_ENV, sys.executable)
    res2 = validate_fidelity_corpus(manifest, root=REPO_ROOT)
    assert res2["visual_count"] == 6
    assert "rust_fidelity_corpus status=rejected" in caplog.text

    caplog.clear()
    bad = _blocked_base_manifest()
    bad["schema_version"] = "0.0.0"
    with pytest.raises(ValueError, match="schema_version"):
        validate_fidelity_corpus(bad, root=REPO_ROOT)
    assert "rust_fidelity_corpus status=python_error" in caplog.text
