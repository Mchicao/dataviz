from __future__ import annotations

import json

import pytest

from apps.dataviz_service.runtime.materializer import RuntimeMaterializationChangedError
from apps.dataviz_service.storage import postgres as pg
from apps.dataviz_service.tests import test_enterprise_refresh_postgres as refresh_pg
from core.compilers.render_plan import SCHEMA_VERSION as RENDER_VERSION

pytestmark = pytest.mark.skipif(not refresh_pg.ADMIN_DSN, reason="isolated priority134 PostgreSQL not enabled")
database = refresh_pg.database

PLAN = {"schema_version": RENDER_VERSION, "visuals": [
    {"name": "kpi", "kind": "card", "page": "Overview"},
    {"name": "blank", "kind": "card", "page": ""},
    {"name": "unpaged", "kind": "card"},
    {"name": "trend", "kind": "line", "page": "Forecast"},
    {"name": "notes", "kind": "table", "page": "Details & notes"},
]}
RESULTS = {
    "schema_version": "2.0.0",
    "generated": {"rows": 3},
    "visuals": {name: {"measure:total": index} for index, name in enumerate(
        ["kpi", "blank", "unpaged", "trend", "notes", "orphan"], start=1)},
    "forecast_models": {"trend": {"horizon": 3}, "kpi": {"horizon": 1}, "orphan": {"horizon": 9}},
}
PAGES = {"Overview": {"kpi", "blank", "unpaged"}, "Forecast": {"trend"}, "Details & notes": {"notes"}}


def page_slice(results: dict, names: set[str]) -> dict:
    return {key: {name: entry for name, entry in value.items() if name in names}
            if key in {"visuals", "forecast_models"} else value for key, value in results.items()}


def test_page_sql_projects_only_the_page_visuals_and_keeps_whole_report_bytes(database) -> None:
    store, _, _, principal, _, _ = database
    tenant = principal.tenant_id
    store.materialize_version(tenant, "version", render_plan=PLAN, runtime_results=RESULTS)

    whole = store.get_runtime_payload(tenant, "version")
    assert json.dumps(whole["results"], sort_keys=True) == json.dumps(RESULTS, sort_keys=True)
    assert whole["plan"] == PLAN
    assert "page_id" not in whole and "materialization_token" not in whole

    tokens = set()
    for page, names in PAGES.items():
        with store.transaction(tenant) as cursor:
            cursor.execute(pg._RUNTIME_PAGE_SQL, (page, tenant, "version"))
            row = cursor.fetchone()
        assert row["runtime_results"] == page_slice(RESULTS, names)
        assert set(row["runtime_results"]["visuals"]) == names
        selected = store.get_runtime_payload(tenant, "version", page_id=page)
        tokens.add(selected.pop("materialization_token"))
        assert selected == {**whole, "page_id": page, "results": page_slice(RESULTS, names)}
    assert len(tokens) == 1

    first = store.get_runtime_payload(tenant, "version", first_page=True)
    assert first["page_id"] == "Overview"
    assert first["results"] == page_slice(RESULTS, PAGES["Overview"])
    with pytest.raises(pg.ResourceNotFoundError):
        store.get_runtime_payload(tenant, "version", page_id="Missing")

    token = tokens.pop()
    store.materialize_version(tenant, "version", render_plan=PLAN, runtime_results={
        **RESULTS, "visuals": {**RESULTS["visuals"], "notes": {"measure:total": 99}},
    })
    with pytest.raises(RuntimeMaterializationChangedError):
        store.get_runtime_payload(tenant, "version", page_id="Details & notes", materialization_token=token)
    updated = store.get_runtime_payload(tenant, "version", page_id="Details & notes")
    assert updated["results"]["visuals"] == {"notes": {"measure:total": 99}}
    assert updated["materialization_token"] != token
