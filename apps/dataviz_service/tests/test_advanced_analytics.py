from __future__ import annotations

import itertools

import numpy as np
import pytest
import statsmodels.api as sm
from statsmodels.stats.multitest import multipletests

from apps.dataviz_service.analysis.advanced import (
    AnalysisRequestError,
    compute,
    decomposition,
    key_influencers,
)
from core.contracts.dataset import Dataset
from core.rust_binary import workspace_binary

pytestmark = pytest.mark.skipif(
    not workspace_binary("dataviz-advanced-analytics").exists(),
    reason="advanced analytics release worker is not built",
)

REGIONS = ["Central", "East", "South", "West"]
SEGMENTS = ["Consumer", "Corporate", "Home Office"]
EFFECT = {"Central": 0.0, "East": 0.2, "South": -0.1, "West": 1.1, "Consumer": 0.0, "Corporate": -0.6,
          "Home Office": 0.05}


def _counts(seed: int = 7) -> list[dict]:
    rng = np.random.default_rng(seed)
    weights = {"Central": 900, "East": 700, "South": 500, "West": 600}
    rows = []
    for region, segment in itertools.product(REGIONS, SEGMENTS):
        n = weights[region] // (1 + SEGMENTS.index(segment))
        rate = 1 / (1 + np.exp(-(-0.4 + EFFECT[region] + EFFECT[segment])))
        hits = int(rng.binomial(n, rate))
        rows.append({"outcome": "Yes", "members": [region, segment], "count": hits})
        rows.append({"outcome": "No", "members": [region, segment], "count": n - hits})
    return rows


def _oracle(rows: list[dict], references: dict[str, str]):
    cells: dict[tuple[str, str], list[float]] = {}
    for row in rows:
        cell = cells.setdefault(tuple(row["members"]), [0.0, 0.0])
        cell[0] += row["count"]
        cell[1] += row["count"] if row["outcome"] == "Yes" else 0
    columns = [("Region", r) for r in REGIONS if r != references["Region"]]
    columns += [("Segment", s) for s in SEGMENTS if s != references["Segment"]]
    design, response = [], []
    for (region, segment), (n, hits) in cells.items():
        design.append([1.0] + [float(value == (region if factor == "Region" else segment))
                               for factor, value in columns])
        response.append([hits, n - hits])
    fitted = sm.GLM(np.array(response), np.array(design), family=sm.families.Binomial()).fit()
    return columns, fitted


def test_key_influencers_matches_statsmodels_glm():
    rows = _counts()
    result = compute({"operation": "key_influencers", "factors": ["Region", "Segment"], "target": "Yes",
                      "rows": rows, "alpha": 0.05, "min_group": 10})
    influencers = {(i["factor"], i["member"]): i for i in result["influencers"]}
    references = {factor: next(i["reference"] for i in result["influencers"] if i["factor"] == factor)
                  for factor in ("Region", "Segment")}
    columns, fitted = _oracle(rows, references)
    assert result["model"]["converged"] is True
    assert result["model"]["deviance"] == pytest.approx(fitted.deviance, rel=1e-9, abs=1e-9)
    assert result["model"]["null_deviance"] == pytest.approx(fitted.null_deviance, rel=1e-9)
    tested_p = []
    for index, column in enumerate(columns, start=1):
        item = influencers[column]
        assert item["status"] == "adjusted"
        assert item["coefficient"] == pytest.approx(fitted.params[index], rel=1e-7, abs=1e-9)
        assert item["std_error"] == pytest.approx(fitted.bse[index], rel=1e-7)
        assert item["p_value"] == pytest.approx(fitted.pvalues[index], rel=1e-6, abs=1e-15)
        low, high = np.exp(fitted.conf_int(alpha=0.05)[index])
        assert item["ci_low"] == pytest.approx(low, rel=1e-7)
        assert item["ci_high"] == pytest.approx(high, rel=1e-7)
        tested_p.append(item["p_value"])
    lr = fitted.null_deviance - fitted.deviance
    assert result["model"]["lr_statistic"] == pytest.approx(lr, rel=1e-9)
    west = influencers[("Region", "West")]
    assert west["significant"] is True and west["odds_ratio"] > 2
    assert result["segments"][0]["conditions"][0] == {"factor": "Region", "op": "eq", "value": "West"}
    all_p = [i["p_value"] for i in result["influencers"] if "p_value" in i]
    expected = multipletests(all_p, method="fdr_bh")[1]
    observed = [i["p_adjusted"] for i in result["influencers"] if "p_value" in i]
    assert observed == pytest.approx(list(expected), rel=1e-12)


def test_key_influencers_flags_separation_instead_of_diverging():
    rows = [{"outcome": True, "members": ["A"], "count": 40}, {"outcome": False, "members": ["B"], "count": 40},
            {"outcome": True, "members": ["C"], "count": 25}, {"outcome": False, "members": ["C"], "count": 15}]
    result = compute({"operation": "key_influencers", "factors": ["Group"], "target": True, "rows": rows})
    statuses = {i["member"]: i["status"] for i in result["influencers"]}
    assert statuses["A"] == "separated" and statuses["B"] == "separated"
    assert all(abs(i.get("coefficient", 0)) < 30 for i in result["influencers"])


def _contingency_query() -> dict:
    field = {"kind": "field_ref", "name": ""}
    return {"from_datasource": "orders", "select": [
        {"alias": "Churn", "expression": {**field, "name": "Churn"}},
        {"alias": "Region", "expression": {**field, "name": "Region"}},
        {"alias": "__observations", "expression": {"kind": "agg", "name": "count",
                                                    "children": [{**field, "name": "Churn"}]}},
    ], "group_by": [{**field, "name": "Churn"}, {**field, "name": "Region"}], "filters": [], "sort_by": []}


def test_service_fails_closed_when_contingency_input_is_truncated():
    def run(queries):
        assert queries[0].limit == 50_001
        return [Dataset(name="x", columns=("Churn",), rows=tuple({"Churn": "Yes"} for _ in range(50_001)))]

    body = {"operation": "key_influencers", "query": _contingency_query(), "outcome": "Churn",
            "factors": ["Region"], "count": "__observations", "target": "Yes"}
    with pytest.raises(AnalysisRequestError) as error:
        key_influencers(body, run)
    assert error.value.code == "ANALYSIS_INPUT_TRUNCATED" and error.value.status == 413


def test_service_rejects_non_contingency_queries():
    query = _contingency_query()
    query["group_by"] = query["group_by"][:1]
    body = {"operation": "key_influencers", "query": query, "outcome": "Churn", "factors": ["Region"],
            "count": "__observations", "target": "Yes"}
    with pytest.raises(AnalysisRequestError):
        key_influencers(body, lambda queries: [])


def test_decomposition_executes_one_governed_query_per_candidate_with_branch_filters():
    seen = []

    def run(queries):
        seen.extend(queries)
        return [Dataset(name="x", columns=("Segment", "Sales"), rows=(
            {"Segment": "Consumer", "Sales": 70}, {"Segment": "Corporate", "Sales": 30}))]

    body = {"operation": "decomposition", "mode": "high", "value": "Sales",
            "query": {"from_datasource": "orders", "select": [{"alias": "Sales", "expression": {
                "kind": "measure_ref", "name": "Sales"}}], "group_by": [], "filters": [], "sort_by": []},
            "candidates": [{"alias": "Segment", "field": {"name": "Segment"}}],
            "path": [{"field": {"name": "Region"}, "value": "West"}]}
    output = decomposition(body, run)
    assert output["result"]["recommendation"] == {"alias": "Segment", "value": "Consumer", "metric": 70,
                                                  "share": 0.7, "members": 2}
    assert [(p.op, p.expression.name, p.values) for p in seen[0].filters] == [("eq", "Region", ["West"])]
    assert seen[0].limit == 10_001
