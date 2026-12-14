from __future__ import annotations

from dataclasses import dataclass
from typing import Any

from core.validation.rust_dax_result_comparator import (
    dispatch_compare_corpus,
    dispatch_compare_visual,
)


@dataclass
class ComparisonResult:

    visual_id: str
    measure: str
    status: str
    detail: str


def _compare_visual_python(
    visual_id: str,
    measure: str,
    expected_value: float | None,
    tolerance: float,
    dax_value: float | None,
) -> ComparisonResult:
    if expected_value is None or dax_value is None:
        missing = "expected_value" if expected_value is None else "dax_value"
        return ComparisonResult(visual_id, measure, "not_evaluable", f"missing {missing}")
    if abs(dax_value - expected_value) <= tolerance * max(1.0, abs(expected_value)):
        return ComparisonResult(visual_id, measure, "match", "")
    return ComparisonResult(
        visual_id, measure, "mismatch", f"expected={expected_value} dax={dax_value}"
    )


def compare_visual(
    visual_id: str,
    measure: str,
    expected_value: float | None,
    tolerance: float,
    dax_value: float | None,
) -> ComparisonResult:
    return dispatch_compare_visual(
        visual_id,
        measure,
        expected_value,
        tolerance,
        dax_value,
        _compare_visual_python,
    )


def _compare_corpus_python(
    oracles: list[dict[str, Any]],
    queries: list[dict[str, Any]],
    results: dict[str, float | None],
) -> list[ComparisonResult]:
    query_measures = {q["visual_id"]: q.get("measure", "") for q in queries}
    return [
        _compare_visual_python(
            oracle["visual_id"],
            oracle.get("measure") or query_measures.get(oracle["visual_id"], ""),
            oracle.get("expected_value"),
            oracle.get("tolerance", 0.001),
            results.get(oracle["visual_id"]),
        )
        for oracle in oracles
    ]


def compare_corpus(
    oracles: list[dict[str, Any]],
    queries: list[dict[str, Any]],
    results: dict[str, float | None],
) -> list[ComparisonResult]:
    return dispatch_compare_corpus(
        oracles,
        queries,
        results,
        _compare_corpus_python,
    )


__all__ = ["ComparisonResult", "compare_corpus", "compare_visual"]
