
from __future__ import annotations

from collections import Counter
from collections.abc import Mapping
from pathlib import Path
from typing import Any

from core import rust_core_toolbox as toolbox

VISUAL_CLASSIFICATIONS = frozenset(
    {"oracle_owned", "structural_only", "unsupported", "requires_manual_review"}
)
ACCEPTANCE_VALUES = frozenset({"blocked", "not_evaluated", "accepted"})
_DEMOS_NOT_LIST = "manifest.demos must be a list"


def _corpus_rust(function: str, manifest: Mapping[str, object]) -> Any:
    return toolbox.attempt("corpus_reconciliation", {"function": function, "manifest": manifest})


def _demo(manifest: Mapping[str, object], raised: toolbox.RustCoreToolboxRaised) -> Any:
    demos: Any = manifest.get("demos")
    return demos[raised.detail["demo_index"]]


def _count_visual_ids_rust(manifest: Mapping[str, object]) -> tuple[int, list[str]]:
    result = _corpus_rust("count_visual_ids", manifest)
    if isinstance(result, toolbox.RustCoreToolboxRaised):
        if result.code == "demos_not_list":
            raise ValueError(_DEMOS_NOT_LIST)
        if result.code == "demo_not_object":
            raise ValueError("each demo must be an object")
        if result.code == "visuals_not_list":
            raise ValueError(f"demo {_demo(manifest, result).get('id')!r} must list visuals")
        if result.code == "visual_id_invalid":
            raise ValueError("each visual must have a string id")
        raise toolbox.unexpected(result)
    return (
        toolbox.require(result.get("total"), int, "total"),
        toolbox.require_list(result.get("duplicates"), str, "duplicates"),
    )


def _reconcile_classification_rust(manifest: Mapping[str, object]) -> list[dict[str, object]]:
    result = _corpus_rust("reconcile_classification", manifest)
    if isinstance(result, toolbox.RustCoreToolboxRaised):
        if result.code == "demos_not_list":
            raise ValueError(_DEMOS_NOT_LIST)
        if result.code == "visuals_not_iterable":
            iter(_demo(manifest, result).get("visuals", []))
        if result.code == "classification_unhashable":
            visual = _demo(manifest, result)["visuals"][result.detail["visual_index"]]
            _ = visual.get("classification") in VISUAL_CLASSIFICATIONS
        raise toolbox.unexpected(result)
    demos: Any = manifest.get("demos")
    problems: list[dict[str, object]] = []
    for item in toolbox.require_list(result, dict, "problems"):
        demo = demos[toolbox.require(item.get("demo_index"), int, "demo_index")]
        visual = demo["visuals"][toolbox.require(item.get("visual_index"), int, "visual_index")]
        problems.append(
            {
                "visual": f"{demo.get('id')}.{visual.get('id')}",
                "problem": toolbox.require(item.get("problem"), str, "problem"),
            }
        )
    return problems


def _check_acceptance_evidence_rust(manifest: Mapping[str, object]) -> list[str]:
    result = _corpus_rust("check_acceptance_evidence", manifest)
    if isinstance(result, toolbox.RustCoreToolboxRaised):
        if result.code == "acceptance_unhashable":
            _ = manifest.get("acceptance") in ACCEPTANCE_VALUES
        if result.code == "acceptance_invalid":
            raise ValueError(f"acceptance must be one of {sorted(ACCEPTANCE_VALUES)}")
        raise toolbox.unexpected(result)
    return toolbox.require_list(result, str, "problems")


def count_visual_ids(manifest: Mapping[str, object]) -> tuple[int, list[str]]:
    return toolbox.dispatch(
        "corpus_reconciliation",
        lambda: _count_visual_ids_python(manifest),
        lambda: _count_visual_ids_rust(manifest),
    )


def reconcile_classification(manifest: Mapping[str, object]) -> list[dict[str, object]]:
    return toolbox.dispatch(
        "corpus_reconciliation",
        lambda: _reconcile_classification_python(manifest),
        lambda: _reconcile_classification_rust(manifest),
    )


def check_acceptance_evidence(manifest: Mapping[str, object]) -> list[str]:
    return toolbox.dispatch(
        "corpus_reconciliation",
        lambda: _check_acceptance_evidence_python(manifest),
        lambda: _check_acceptance_evidence_rust(manifest),
    )


def _count_visual_ids_python(manifest: Mapping[str, object]) -> tuple[int, list[str]]:
    ids: list[str] = []
    demos = manifest.get("demos")
    if not isinstance(demos, list):
        raise ValueError("manifest.demos must be a list")
    for demo in demos:
        if not isinstance(demo, Mapping):
            raise ValueError("each demo must be an object")
        visuals = demo.get("visuals")
        if not isinstance(visuals, list):
            raise ValueError(f"demo {demo.get('id')!r} must list visuals")
        for visual in visuals:
            if not isinstance(visual, Mapping) or not isinstance(visual.get("id"), str):
                raise ValueError("each visual must have a string id")
            ids.append(visual["id"])
    counts = Counter(ids)
    duplicates = sorted(vid for vid, count in counts.items() if count > 1)
    return len(ids), duplicates


def _reconcile_classification_python(manifest: Mapping[str, object]) -> list[dict[str, object]]:
    problems: list[dict[str, object]] = []
    demos = manifest.get("demos")
    if not isinstance(demos, list):
        raise ValueError("manifest.demos must be a list")
    for demo in demos:
        if not isinstance(demo, Mapping):
            continue
        demo_id = demo.get("id")
        for visual in demo.get("visuals", []):
            if not isinstance(visual, Mapping):
                continue
            vid = visual.get("id")
            label = f"{demo_id}.{vid}"
            classification = visual.get("classification")
            if classification not in VISUAL_CLASSIFICATIONS:
                problems.append(
                    {
                        "visual": label,
                        "problem": f"classification must be one of {sorted(VISUAL_CLASSIFICATIONS)}",
                    }
                )
                continue
            has_oracle = isinstance(visual.get("oracle"), str) and bool(
                visual["oracle"].strip()
            )
            cause = visual.get("classification_cause")
            if not isinstance(cause, str) or not cause.strip():
                problems.append(
                    {"visual": label, "problem": "classification_cause must be a non-empty string"}
                )
            if not has_oracle:
                problems.append({"visual": label, "problem": "oracle identifier is required"})
    return problems


def _check_acceptance_evidence_python(manifest: Mapping[str, object]) -> list[str]:
    acceptance = manifest.get("acceptance")
    if acceptance not in ACCEPTANCE_VALUES:
        raise ValueError(f"acceptance must be one of {sorted(ACCEPTANCE_VALUES)}")
    if acceptance != "accepted":
        return []
    reconciliation = manifest.get("reconciliation")
    captures = (
        reconciliation.get("capture_evidence", [])
        if isinstance(reconciliation, Mapping)
        else []
    )
    problems: list[str] = []
    if not isinstance(captures, list) or not captures:
        problems.append("accepted corpus requires non-empty reconciliation.capture_evidence")
        return problems
    for entry in captures:
        if not isinstance(entry, Mapping) or not isinstance(entry.get("sha256"), str):
            problems.append("each capture_evidence entry requires a sha256 hash")
        if not isinstance(entry, Mapping) or not isinstance(entry.get("visual_id"), str):
            problems.append("each capture_evidence entry requires a visual_id")
    return problems


def load_manifest(root: Path) -> Mapping[str, object]:
    import json

    path = root / "tests" / "fixtures" / "dataviz_fidelity" / "manifest.json"
    with path.open(encoding="utf-8") as handle:
        data = json.load(handle)
    if not isinstance(data, Mapping):
        raise ValueError("manifest must be a JSON object")
    return data

__all__ = [
    "VISUAL_CLASSIFICATIONS",
    "check_acceptance_evidence",
    "count_visual_ids",
    "load_manifest",
    "reconcile_classification",
]
