from __future__ import annotations

import copy
import json
import subprocess
import sys
import threading
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

import pytest

from core.compilers.pbip.adapter import PBIPAdapter, PBIPFile, PBIPProject
from core.contracts.capabilities import EvidenceRef
from core.contracts.dataset import Dataset
from core.contracts.fidelity import FidelityReport
from core.contracts.interaction_ir import (
    CrossFilterBehavior,
    CrossFilterRule,
    FilterCondition,
    FilterOperator,
    FilterScope,
    InteractionIR,
    PageInteractionSpec,
)
from core.contracts.presentation_ir import (
    DataBinding,
    FieldRole,
    PagePresentation,
    PresentationIR,
    VisualGeometry,
    VisualIntentKind,
    VisualPresentation,
)
from core.contracts.semantic_ir import (
    MODEL_SCHEMA_VERSION,
    DataType,
    Entity,
    Expression,
    Field,
    Filter,
    Metric,
    Parameter,
    Relationship,
    SemanticModel,
)
from core.rust_binary import workspace_binary
from core.validation import fidelity_oracle as oracle_module
from core.validation import rust_fidelity_oracle as bridge
from core.validation.fidelity_oracle import (
    FidelityOracle,
    ForecastAssessment,
    Tolerances,
    ValueCheck,
)

ROOT = Path(__file__).resolve().parents[2]
BINARY = workspace_binary("dataviz-fidelity-oracle")


def _forbidden(*args, **kwargs):
    raise AssertionError("Python oracle must not run in native tests")


@pytest.fixture
def native(monkeypatch):
    assert BINARY.is_file(), "Build the locked offline fidelity-oracle worker first"
    monkeypatch.setenv("DATAVIZ_FIDELITY_ORACLE_MODE", "rust")
    monkeypatch.setenv("DATAVIZ_FIDELITY_ORACLE_BINARY", str(BINARY))
    monkeypatch.setattr(FidelityOracle, "_assess_python", _forbidden)
    for fn in (
        "build_index",
        "assess_structure",
        "assess_filters",
        "assess_presentation",
        "assess_context",
        "assess_values",
        "assess_forecasts",
    ):
        monkeypatch.setattr(oracle_module, fn, _forbidden)
    return FidelityOracle(origin="tableau")


def _field(name: str, *, key: bool = False, dtype: DataType = DataType.DECIMAL) -> Field:
    return Field(name=name, data_type=dtype, is_key=key)


def _sum_measure(name: str, entity: str, column: str) -> Metric:
    return Metric(
        name=name,
        entity=entity,
        expression=Expression(
            kind="agg",
            name="sum",
            children=(Expression(kind="field_ref", entity=entity, name=column),),
        ),
    )


def _model() -> SemanticModel:
    return SemanticModel(
        schema_version=MODEL_SCHEMA_VERSION,
        name="SalesModel",
        entities=[
            Entity(
                name="Orders",
                fields=[
                    _field("OrderID", key=True),
                    _field("Amount"),
                    _field("Region", dtype=DataType.STRING),
                ],
            ),
            Entity(name="Customers", fields=[_field("CustID", key=True)]),
        ],
        metrics=[_sum_measure("TotalSales", "Orders", "Amount")],
        relationships=[
            Relationship(
                name="orders_to_cust",
                from_entity="Orders",
                from_fields=["OrderID"],
                to_entity="Customers",
                to_fields=["CustID"],
            )
        ],
        parameters=[Parameter(name="YearParam", data_type=DataType.INTEGER)],
        filters=[
            Filter(
                name="RegionFilter",
                target=Expression(kind="field_ref", entity="Orders", name="Region"),
                operator="eq",
                values=["West"],
            )
        ],
    )


def _presentation() -> PresentationIR:
    return PresentationIR(
        schema_version="1.0.0",
        doc_id="doc1",
        pages=(
            PagePresentation(
                page_id="p1",
                name="Overview",
                display_name="Sales Overview",
                width=1280,
                height=720,
                visuals=(
                    VisualPresentation(
                        visual_id="v1",
                        intent=VisualIntentKind.BAR,
                        title="Sales By Region",
                        geometry=VisualGeometry(x=10.0, y=20.0, width=400.0, height=300.0),
                        bindings=(
                            DataBinding("cat", "Region", FieldRole.X_AXIS),
                            DataBinding("val", "TotalSales", FieldRole.Y_AXIS),
                        ),
                    ),
                    VisualPresentation(
                        visual_id="v2",
                        intent=VisualIntentKind.KPI_CARD,
                        title="KPI",
                        geometry=VisualGeometry(x=420.0, y=20.0, width=200.0, height=100.0),
                        bindings=(DataBinding("val", "TotalSales", FieldRole.VALUE),),
                    ),
                ),
            ),
        ),
    )


def _interaction() -> InteractionIR:
    return InteractionIR(
        schema_version="1.0.0",
        doc_id="doc1",
        global_filters=(
            FilterCondition(
                filter_id="gf1",
                name="GlobalRegion",
                target_field="Region",
                operator=FilterOperator.EQUALS,
                values=("West",),
            ),
        ),
        pages=(
            PageInteractionSpec(
                page_id="p1",
                filters=(
                    FilterCondition(
                        filter_id="pf1",
                        name="PageRegion",
                        target_field="Region",
                        operator=FilterOperator.EQUALS,
                        values=("East",),
                        scope=FilterScope.PAGE,
                    ),
                ),
                cross_filters=(
                    CrossFilterRule(
                        rule_id="cf1",
                        source_visual_id="v1",
                        target_visual_ids=("v2",),
                        behavior=CrossFilterBehavior.FILTER,
                        bidirectional=True,
                    ),
                ),
            ),
        ),
    )


def _pbip_project(
    model: SemanticModel, pres: PresentationIR | None = None, inter: InteractionIR | None = None
) -> PBIPProject:
    ds = {
        e.name: Dataset.from_records(
            e.name,
            [{fld.name: (1 if fld.data_type == DataType.DECIMAL else "West") for fld in e.fields}],
        )
        for e in model.entities
    }
    adapter = PBIPAdapter(
        datasets=ds,
        origin="tableau",
        presentation=pres,
        interaction=inter,
        display_name="Sales",
    )
    return adapter.build_project(model)


def _assert_parity(
    monkeypatch,
    oracle: FidelityOracle,
    model: SemanticModel,
    project: PBIPProject,
    **kwargs,
) -> FidelityReport:
    monkeypatch.setenv("DATAVIZ_FIDELITY_ORACLE_MODE", "python")
    py_report = oracle.assess(model, project, **kwargs)
    monkeypatch.setenv("DATAVIZ_FIDELITY_ORACLE_MODE", "rust")
    monkeypatch.setenv("DATAVIZ_FIDELITY_ORACLE_BINARY", str(BINARY))
    rust_report = oracle.assess(model, project, **kwargs)
    assert rust_report.to_dict() == py_report.to_dict()
    return rust_report


def test_full_end_to_end_parity_and_single_rpc(monkeypatch):
    calls = []
    orig_invoke = bridge._invoke

    def counting_invoke(payload: bytes) -> bytes:
        calls.append(len(payload))
        return orig_invoke(payload)

    monkeypatch.setattr(bridge, "_invoke", counting_invoke)
    model = _model()
    pres = _presentation()
    inter = _interaction()
    project = _pbip_project(model, pres, inter)
    value_checks = (
        ValueCheck(name="TotalSales", expected=100.0, actual=100.0),
        ValueCheck(name="BadCheck", expected=100.0, actual=250.0, element_kind="calculated_field"),
    )
    forecasts = (
        ForecastAssessment(
            name="fc_with_trace",
            spec={"time_field": "Date", "value_field": "Amount", "period": "month", "horizon": 3},
            metadata={
                "algorithm": "statsmodels.ETSModel",
                "fidelity": "approximate",
                "limitations": ["approx"],
            },
            trace_path="logs/swarm/trace.json",
        ),
        ForecastAssessment(
            name="fc_no_trace",
            spec={"time_field": "Date", "value_field": "Amount", "period": "month", "horizon": 3},
            metadata={"algorithm": "ets", "fidelity": "approximate", "limitations": []},
        ),
    )
    oracle = FidelityOracle(
        origin="tableau", tolerances=Tolerances(value_abs=1e-6, geometry_abs=1.0)
    )
    report = _assert_parity(
        monkeypatch,
        oracle,
        model,
        project,
        presentation=pres,
        interaction=inter,
        value_checks=value_checks,
        forecasts=forecasts,
        accepted=True,
        evidence=(EvidenceRef(kind="test_output", locator="logs/swarm/run.log", description="ok"),),
        reviewed_by="qa",
        notes="parity check",
    )
    assert len(calls) == 1
    assert report.accepted is True
    assert report.summary.total == len(report.profile.verdicts)


def test_native_mode_never_invokes_python_oracle(native):
    model = _model()
    pres = _presentation()
    inter = _interaction()
    project = _pbip_project(model, pres, inter)
    report = native.assess(
        model,
        project,
        presentation=pres,
        interaction=inter,
        value_checks=(ValueCheck(name="vc", expected=1.0, actual=1.0),),
        accepted=True,
    )
    assert report.accepted is True
    assert report.summary.native > 0
    assert report.summary.approximate > 0


def test_synthetic_tmdl_and_pbir_parity_all_branches(monkeypatch):
    model = SemanticModel(
        schema_version=MODEL_SCHEMA_VERSION,
        name="Mixed\x1cModel",
        entities=[
            Entity("Orders", [_field("Amount"), _field("MissingCol")]),
            Entity("DimA", [_field("Id")]),
            Entity("DimB", [_field("Id")]),
            Entity("DimC", [_field("Id")]),
            Entity("MissingTable", [_field("X")]),
        ],
        metrics=[
            _sum_measure("M1", "Orders", "Amount"),
            _sum_measure("MissingM", "Orders", "Amount"),
        ],
        relationships=[
            Relationship("r_old", "Orders", ["Amount"], "DimA", ["Id"]),
            Relationship("r_new", "Orders", ["Amount"], "DimB", ["Id"]),
            Relationship("r_missing", "Orders", ["Amount"], "DimC", ["Id"]),
        ],
        parameters=[Parameter("P1", DataType.STRING)],
        filters=[
            Filter("F_ok", Expression(kind="field_ref", name="Amount"), "eq", [1]),
            Filter("F_op", Expression(kind="field_ref", name="Amount"), "ends_with", ["a"]),
            Filter("F_miss", Expression(kind="field_ref", name="Amount"), "eq", [2]),
        ],
    )
    pres = PresentationIR(
        schema_version="1.0.0",
        doc_id="d",
        pages=(
            PagePresentation(
                page_id="p_ok",
                name="PageOne",
                display_name="Page One",
                width=1280,
                height=720.5,
                visuals=(
                    VisualPresentation(
                        visual_id="v_match_sig",
                        intent=VisualIntentKind.BAR,
                        title="",
                        geometry=VisualGeometry(x=0, y=0, width=100, height=100),
                        bindings=(DataBinding("a", "Amount", FieldRole.Y_AXIS),),
                    ),
                    VisualPresentation(
                        visual_id="v_bad_geom",
                        intent=VisualIntentKind.BAR,
                        title="BadGeom",
                        geometry=VisualGeometry(x=0, y=0, width=100, height=100),
                        bindings=(DataBinding("a", "Amount", FieldRole.Y_AXIS),),
                    ),
                    VisualPresentation(
                        visual_id="v_bad_bind",
                        intent=VisualIntentKind.BAR,
                        title="BadBind",
                        geometry=VisualGeometry(x=0, y=0, width=100, height=100),
                        bindings=(
                            DataBinding("a", "Amount", FieldRole.Y_AXIS),
                            DataBinding("b", "Extra", FieldRole.X_AXIS),
                        ),
                    ),
                    VisualPresentation(
                        visual_id="v_nonnative",
                        intent=VisualIntentKind.KPI_CARD,
                        title="NonNative",
                        geometry=VisualGeometry(x=0, y=0, width=100, height=100),
                        bindings=(),
                    ),
                    VisualPresentation(
                        visual_id="v_missing",
                        intent=VisualIntentKind.LINE,
                        title="MissingVis",
                    ),
                ),
            ),
            PagePresentation(
                page_id="p_miss",
                name="MissingPage",
                display_name="Missing Page",
                visuals=(VisualPresentation("vx", VisualIntentKind.BAR),),
            ),
        ),
    )
    inter = InteractionIR(
        schema_version="1.0.0",
        doc_id="d",
        global_filters=(
            FilterCondition("g1", "GF_op", "Amount", FilterOperator.TOP_N, values=(5,)),
            FilterCondition("g2", "GF_miss", "Amount", FilterOperator.EQUALS, values=(1,)),
        ),
        pages=(
            PageInteractionSpec(
                page_id="p_ok",
                filters=(
                    FilterCondition("pf1", "PF_ok", "Amount", FilterOperator.EQUALS, values=(1,)),
                    FilterCondition("pf2", "PF_op", "Amount", FilterOperator.TOP_N, values=(3,)),
                    FilterCondition("pf3", "PF_miss", "Amount", FilterOperator.EQUALS, values=(2,)),
                ),
                cross_filters=(
                    CrossFilterRule(
                        "cf_missing", "v_match_sig", ("v_bad_geom",), CrossFilterBehavior.FILTER
                    ),
                    CrossFilterRule("cf_incomplete", "v_match_sig", (), CrossFilterBehavior.FILTER),
                ),
            ),
            PageInteractionSpec(
                page_id="unknown_page",
                cross_filters=(
                    CrossFilterRule("cf_orphan", "v1", ("v2",), CrossFilterBehavior.HIGHLIGHT),
                ),
            ),
        ),
    )
    files = (
        PBIPFile(
            relative_path="S.SemanticModel/definition/model.tmdl",
            kind="tmdl",
            content="model Model\n\trelationship 'Orders'[Amount] to 'DimA'[Id]\n",
        ),
        PBIPFile(
            relative_path="S.SemanticModel/definition/relationships.tmdl",
            kind="tmdl",
            content="relationship r2\r\n\tfromColumn: 'Orders'.Amount\r\n\ttoColumn: DimB.Id\r\n",
        ),
        PBIPFile(
            relative_path="S.SemanticModel/definition/tables/Orders.tmdl",
            kind="tmdl",
            content="table 'Orders'\n\tcolumn Amount\n\tmeasure 'M1' = 1\n",
        ),
        PBIPFile(
            relative_path="S.Report/definition/report.json",
            kind="pbir_json",
            content=json.dumps(
                {"filterConfig": {"filters": [{"displayName": "F_ok"}, {"name": "GF_op"}]}}
            ),
        ),
        PBIPFile(
            relative_path="S.Report/definition/pages/pg1/page.json",
            kind="pbir_json",
            content=json.dumps(
                {
                    "name": "pg1",
                    "displayName": "Page One",
                    "width": 1024,
                    "height": 768.0,
                    "filterConfig": {
                        "filters": [{"displayName": "F_op"}, {"displayName": "PF_ok"}]
                    },
                    "visualInteractions": [],
                }
            ),
        ),
        PBIPFile(
            relative_path="S.Report/definition/pages/pg1/visuals/v1/visual.json",
            kind="pbir_json",
            content=json.dumps(
                {
                    "name": "v1",
                    "position": {"x": 0, "y": 0, "width": 100, "height": 100},
                    "filterConfig": {"filters": [{"displayName": "PF_op"}]},
                    "visual": {
                        "visualType": "clusteredBarChart",
                        "query": {
                            "queryState": {
                                "Y": {
                                    "projections": [{"field": {"Measure": {"Property": "Amount"}}}]
                                }
                            }
                        },
                    },
                }
            ),
        ),
        PBIPFile(
            relative_path="S.Report/definition/pages/pg1/visuals/v2/visual.json",
            kind="pbir_json",
            content=json.dumps(
                {
                    "name": "v2",
                    "position": {"x": 500, "y": 0, "width": 100, "height": 100},
                    "visual": {
                        "visualType": "clusteredBarChart",
                        "visualContainerObjects": {
                            "title": [
                                {
                                    "properties": {
                                        "text": {"expr": {"Literal": {"Value": "'BadGeom'"}}}
                                    }
                                }
                            ]
                        },
                        "query": {
                            "queryState": {
                                "Y": {
                                    "projections": [{"field": {"Column": {"Property": "Amount"}}}]
                                }
                            }
                        },
                    },
                }
            ),
        ),
        PBIPFile(
            relative_path="S.Report/definition/pages/pg1/visuals/v3/visual.json",
            kind="pbir_json",
            content=json.dumps(
                {
                    "name": "v3",
                    "position": {"x": 0, "y": 0, "width": 100, "height": 100},
                    "visual": {
                        "visualType": "clusteredBarChart",
                        "visualContainerObjects": {
                            "title": [
                                {
                                    "properties": {
                                        "text": {"expr": {"Literal": {"Value": "'BadBind'"}}}
                                    }
                                }
                            ]
                        },
                        "query": {
                            "queryState": {
                                "Y": {
                                    "projections": [{"field": {"Column": {"Property": "Amount"}}}]
                                }
                            }
                        },
                    },
                }
            ),
        ),
        PBIPFile(
            relative_path="S.Report/definition/pages/pg1/visuals/v4/visual.json",
            kind="pbir_json",
            content=json.dumps(
                {
                    "name": "v4",
                    "position": {"x": 0, "y": 0, "width": 100, "height": 100},
                    "visual": {
                        "visualType": "card",
                        "visualContainerObjects": {
                            "title": [
                                {
                                    "properties": {
                                        "text": {"expr": {"Literal": {"Value": "'NonNative'"}}}
                                    }
                                }
                            ]
                        },
                    },
                }
            ),
        ),
        PBIPFile(
            relative_path="S.Report/definition/pages/pg1/visuals/bad/visual.json",
            kind="pbir_json",
            content="{not valid json",
        ),
    )
    project = PBIPProject(
        schema_version="1.0.0",
        display_name="Mixed",
        origin="tableau",
        source_model=model.name,
        files=files,
    )
    _assert_parity(
        monkeypatch,
        FidelityOracle(origin="tableau"),
        model,
        project,
        presentation=pres,
        interaction=inter,
        value_checks=(
            ValueCheck("vc_zero", expected=-0.0, actual=0.0),
            ValueCheck("vc_sci", expected=1e16, actual=1e-5),
            ValueCheck("vc_int", expected=1, actual=2),
        ),
    )


def test_nonprinting_unicode_repr_parity(monkeypatch):
    text = "bad\u200b\ue000\u00a0\x1c'\"\\"
    model = SemanticModel(
        schema_version=MODEL_SCHEMA_VERSION,
        name=text,
        entities=[Entity(text, [_field(text)])],
        metrics=[_sum_measure(text, text, text)],
        parameters=[Parameter(text, DataType.STRING)],
    )
    project = PBIPProject(
        schema_version="1.0.0",
        display_name="Uni",
        origin="unknown",
        source_model=text,
        files=(),
    )
    _assert_parity(monkeypatch, FidelityOracle(), model, project)


def test_accepted_without_evidence_fails_in_both_modes(native, monkeypatch):
    empty_model = SemanticModel(schema_version=MODEL_SCHEMA_VERSION, name="empty")
    empty_project = PBIPProject(
        schema_version="1.0.0", display_name="x", origin="unknown", source_model="empty", files=()
    )
    with pytest.raises(ValueError, match="evidence"):
        native.assess(empty_model, empty_project, accepted=True)


def test_shadow_mode_statuses_and_exception_preservation(monkeypatch, caplog):
    model = _model()
    project = _pbip_project(model)
    oracle = FidelityOracle(origin="tableau")
    monkeypatch.setenv("DATAVIZ_FIDELITY_ORACLE_MODE", "shadow")
    monkeypatch.setenv("DATAVIZ_FIDELITY_ORACLE_BINARY", str(BINARY))

    caplog.clear()
    with caplog.at_level("INFO", logger=bridge.__name__):
        matched = oracle.assess(model, project)
    assert caplog.messages == ["rust_fidelity_oracle status=match"]
    assert matched.summary.total > 0

    caplog.clear()
    different = FidelityReport.from_profile(matched.profile, notes="altered")
    monkeypatch.setattr(oracle, "_assess_python", lambda *args, **kwargs: different)
    with caplog.at_level("INFO", logger=bridge.__name__):
        assert oracle.assess(model, project) is different
    assert caplog.messages == ["rust_fidelity_oracle status=mismatch"]

    caplog.clear()
    monkeypatch.setenv("DATAVIZ_FIDELITY_ORACLE_BINARY", "relative.exe")
    with caplog.at_level("INFO", logger=bridge.__name__):
        assert oracle.assess(model, project) is different
    assert caplog.messages == ["rust_fidelity_oracle status=rejected"]

    caplog.clear()
    secret_err = ValueError("private fixture text")

    def boom(*args, **kwargs):
        raise secret_err

    monkeypatch.setattr(oracle, "_assess_python", boom)
    with caplog.at_level("INFO", logger=bridge.__name__):
        with pytest.raises(ValueError) as caught:
            oracle.assess(model, project)
    assert caught.value is secret_err
    assert caplog.messages == ["rust_fidelity_oracle status=python_error"]
    assert "private fixture text" not in caplog.text


def test_shadow_propagates_native_cancellation(monkeypatch):
    monkeypatch.setenv("DATAVIZ_FIDELITY_ORACLE_MODE", "shadow")
    err = KeyboardInterrupt()

    def cancel(*args, **kwargs):
        raise err

    monkeypatch.setattr(bridge, "assess_native", cancel)
    model = _model()
    with pytest.raises(KeyboardInterrupt) as caught:
        FidelityOracle().assess(model, _pbip_project(model))
    assert caught.value is err


@pytest.mark.parametrize(
    "kind",
    ["cycle", "depth", "nodes", "string", "file_bytes", "nan", "big_int", "surrogate"],
)
def test_prespawn_admission_rejects_before_json_or_spawn(native, monkeypatch, kind):
    monkeypatch.setattr(bridge, "_invoke", _forbidden)
    monkeypatch.setattr(json.JSONEncoder, "iterencode", _forbidden)
    model = _model()
    project = PBIPProject("1.0.0", "P", "tableau", model.name, ())
    kwargs: dict = {}

    if kind == "cycle":
        cyclic: dict = {}
        cyclic["self"] = cyclic
        kwargs["forecasts"] = (
            ForecastAssessment(
                name="fc",
                spec={"time_field": "D", "value_field": "V", "period": "month", "horizon": 1},
                metadata={"algorithm": "ets", "fidelity": "approximate", "cyclic": cyclic},
            ),
        )
    elif kind == "depth":
        nested: dict = {"algorithm": "ets", "fidelity": "approximate"}
        cur = nested
        for _ in range(70):
            nxt: dict = {}
            cur["n"] = nxt
            cur = nxt
        kwargs["forecasts"] = (
            ForecastAssessment(
                name="fc",
                spec={"time_field": "D", "value_field": "V", "period": "month", "horizon": 1},
                metadata=nested,
            ),
        )
    elif kind == "nodes":
        monkeypatch.setattr(bridge, "MAX_NODES", 25)
    elif kind == "string":
        kwargs["notes"] = "x" * (bridge.MAX_STRING + 1)
    elif kind == "file_bytes":
        project = PBIPProject(
            "1.0.0",
            "P",
            "tableau",
            model.name,
            (PBIPFile("a.tmdl", "x" * (bridge.MAX_FILE_BYTES + 1), "tmdl"),),
        )
    elif kind == "nan":
        kwargs["value_checks"] = (ValueCheck(name="bad", expected=float("nan"), actual=0.0),)
    elif kind == "big_int":
        kwargs["value_checks"] = (ValueCheck(name="bad", expected=10**1100, actual=0.0),)
    elif kind == "surrogate":
        kwargs["notes"] = "\ud800"

    with pytest.raises(bridge.RustFidelityOracleError):
        native.assess(model, project, **kwargs)


@pytest.mark.parametrize(
    "mutation",
    [
        "dropped_verdict",
        "extra_verdict",
        "reordered",
        "forged_destination",
        "forged_origin",
        "forged_accepted",
        "forged_summary",
        "promote_parameter",
        "promote_value_check",
        "forged_value_tolerance",
        "promote_forecast",
        "forged_forecast_evidence",
        "unknown_tmdl_path",
        "traversal_path",
        "bool_confidence",
        "noncanonical_key",
    ],
)
def test_tampered_worker_response_is_rejected(native, monkeypatch, mutation):
    model = _model()
    pres = _presentation()
    project = _pbip_project(model, pres)
    vc = (ValueCheck(name="vc1", expected=10.0, actual=10.0),)
    fc = (
        ForecastAssessment(
            name="fc1",
            spec={"time_field": "D", "value_field": "V", "period": "month", "horizon": 1},
            metadata={"algorithm": "ets", "fidelity": "approximate", "limitations": ["limit"]},
            trace_path="logs/swarm/t.json",
        ),
    )
    payload = bridge._request(
        native,
        model,
        project,
        presentation=pres,
        interaction=None,
        value_checks=vc,
        forecasts=fc,
        accepted=False,
        evidence=(),
        reviewed_by="",
        notes="",
    )
    response = json.loads(bridge._invoke(payload))
    report = response["report"]
    verdicts = report["profile"]["verdicts"]

    if mutation == "dropped_verdict":
        verdicts.pop()
    elif mutation == "extra_verdict":
        extra = copy.deepcopy(verdicts[-1])
        extra["element"]["source_id"] = "extra:1"
        verdicts.append(extra)
    elif mutation == "reordered":
        verdicts[0], verdicts[1] = verdicts[1], verdicts[0]
    elif mutation == "forged_destination":
        report["profile"]["destination"] = "other_dest"
        for v in verdicts:
            v["destination"] = "other_dest"
    elif mutation == "forged_origin":
        report["profile"]["origin"] = "power_bi"
    elif mutation == "forged_accepted":
        report["accepted"] = True
    elif mutation == "forged_summary":
        report["summary"]["native"] += 1
        report["summary"]["total"] += 1
    elif mutation == "promote_parameter":
        for v in verdicts:
            if v["element"]["source_id"].startswith("parameter:"):
                v["support_level"] = "native"
                v["reason_code"] = "none"
                v["reason"] = ""
    elif mutation == "promote_value_check":
        for v in verdicts:
            if v["element"]["source_id"].startswith("value:"):
                v["support_level"] = "native"
                v["reason_code"] = "none"
                v["reason"] = ""
    elif mutation == "forged_value_tolerance":
        for v in verdicts:
            if v["element"]["source_id"].startswith("value:"):
                v["support_level"] = "unsupported"
                v["reason_code"] = "semantic_mismatch"
                v["confidence"] = 0.1
    elif mutation == "promote_forecast":
        for v in verdicts:
            if v["element"]["source_id"].startswith("forecast:"):
                v["support_level"] = "native"
                v["reason_code"] = "none"
                v["reason"] = ""
    elif mutation == "forged_forecast_evidence":
        for v in verdicts:
            if v["element"]["source_id"].startswith("forecast:"):
                v["evidence"][0]["locator"] = "logs/swarm/other.json"
    elif mutation == "unknown_tmdl_path":
        for v in verdicts:
            if v["element"]["source_id"] == "entity:Orders":
                v["evidence"][0]["locator"] = "forged/Orders.tmdl"
                break
        for v in verdicts:
            if v["element"]["source_id"].startswith("field:Orders:"):
                v["evidence"][0]["locator"] = "forged/Orders.tmdl"
    elif mutation == "traversal_path":
        for v in verdicts:
            if v["evidence"]:
                v["evidence"][0]["locator"] = "../secret.txt"
                break
    elif mutation == "bool_confidence":
        verdicts[0]["confidence"] = True
    elif mutation == "noncanonical_key":
        report["extra_key"] = 1

    monkeypatch.setattr(bridge, "_invoke", lambda _: json.dumps(response).encode())
    with pytest.raises(bridge.RustFidelityOracleError):
        native.assess(model, project, presentation=pres, value_checks=vc, forecasts=fc)


@pytest.mark.parametrize(
    "raw",
    [
        b'{"protocol":"dataviz.fidelity_oracle.v1","protocol":"dataviz.fidelity_oracle.v1","status":"ok","report":{}}',
        b'{"protocol":"dataviz.fidelity_oracle.v1","status":"ok","report":NaN}',
        b'{"protocol":"dataviz.fidelity_oracle.v1","status":"ok","report":Infinity}',
        b"{}",
        b"garbage",
        b"[]",
    ],
)
def test_malformed_response_is_rejected(native, monkeypatch, raw):
    monkeypatch.setattr(bridge, "_invoke", lambda _: raw)
    model = _model()
    with pytest.raises(bridge.RustFidelityOracleError):
        native.assess(model, _pbip_project(model))


def test_native_worker_rejects_duplicate_unknown_wrong_types_and_bounds():
    model = _model()
    project = _pbip_project(model)
    valid_raw = bridge._request(
        FidelityOracle(origin="tableau"),
        model,
        project,
        presentation=None,
        interaction=None,
        value_checks=(),
        forecasts=(),
        accepted=False,
        evidence=(),
        reviewed_by="",
        notes="",
    )
    valid_obj = json.loads(valid_raw)
    altered_unknown = copy.deepcopy(valid_obj)
    altered_unknown["model"]["extra"] = 1
    altered_type = copy.deepcopy(valid_obj)
    altered_type["accepted"] = 1

    bad_payloads = [
        valid_raw.replace(b'"protocol":', b'"protocol":"dup","protocol":', 1),
        json.dumps(altered_unknown).encode(),
        json.dumps(altered_type).encode(),
        b"[" * 65 + b"0" + b"]" * 65,
        b" " * (bridge.MAX_BYTES + 1),
    ]
    for payload in bad_payloads:
        proc = subprocess.run(
            [str(BINARY)], input=payload, capture_output=True, timeout=5, check=True
        )
        resp = json.loads(proc.stdout)
        assert resp["protocol"] == bridge.PROTOCOL
        assert resp["status"] == "error"
        assert not proc.stderr


@pytest.mark.parametrize("failure", ["flood", "timeout", "crash", "cancel"])
def test_process_failures_cleanup_and_reap(native, monkeypatch, failure):
    real_popen = subprocess.Popen
    children = []
    code = {
        "flood": "import sys; sys.stdout.buffer.write(b'x' * 17000000); sys.stdout.flush()",
        "timeout": "import time; time.sleep(30)",
        "crash": "import sys; sys.exit(7)",
        "cancel": "import time; time.sleep(30)",
    }[failure]

    def launch(args, **kwargs):
        if args != [str(BINARY)]:
            return real_popen(args, **kwargs)
        assert kwargs["env"].keys() <= {"SystemRoot", "WINDIR", "TEMP", "TMP"}
        child = real_popen([sys.executable, "-c", code], **kwargs)
        children.append(child)
        return child

    monkeypatch.setattr(bridge.subprocess, "Popen", launch)
    monkeypatch.setattr(bridge, "TIMEOUT_SECONDS", 0.15)
    if failure == "cancel":
        original_wait = real_popen.wait
        cancelled = False

        def wait(process, timeout=None):
            nonlocal cancelled
            if process in children and not cancelled:
                cancelled = True
                raise KeyboardInterrupt
            return original_wait(process, timeout=timeout)

        monkeypatch.setattr(real_popen, "wait", wait)

    initial_threads = set(threading.enumerate())
    model = _model()
    project = _pbip_project(model)
    with pytest.raises(
        KeyboardInterrupt if failure == "cancel" else bridge.RustFidelityOracleError
    ):
        native.assess(model, project)
    assert children and all(child.poll() is not None for child in children)
    assert set(threading.enumerate()) == initial_threads


def test_concurrent_native_assessments_are_isolated(native):
    model = _model()
    pres = _presentation()
    project = _pbip_project(model, pres)

    def run(index: int) -> None:
        vc = (ValueCheck(name=f"check_{index}", expected=float(index), actual=float(index)),)
        report = native.assess(model, project, presentation=pres, value_checks=vc)
        names = [
            v.element.name for v in report.profile.verdicts if v.element.name.startswith("check_")
        ]
        assert names == [f"check_{index}"]

    with ThreadPoolExecutor(max_workers=4) as pool:
        list(pool.map(run, range(4)))


def test_large_bounded_pbip_project_within_budget(native):
    model = _model()
    big_tmdl = "table Orders\n" + "".join(f"\tcolumn Extra{i}\n" for i in range(500))
    project = PBIPProject(
        schema_version="1.0.0",
        display_name="Big",
        origin="tableau",
        source_model=model.name,
        files=(
            PBIPFile(
                "Model/definition/tables/Orders.tmdl",
                big_tmdl
                + "\tcolumn Amount\n\tcolumn OrderID\n\tcolumn Region\n\tmeasure 'TotalSales' = 1\n",
                "tmdl",
            ),
            PBIPFile(
                "Model/definition/tables/Customers.tmdl",
                "table Customers\n\tcolumn CustID\n",
                "tmdl",
            ),
            PBIPFile(
                "Model/definition/relationships.tmdl",
                "relationship r1\n\tfromColumn: Orders.OrderID\n\ttoColumn: Customers.CustID\n",
                "tmdl",
            ),
        ),
    )
    report = native.assess(model, project)
    assert report.summary.native >= 6
