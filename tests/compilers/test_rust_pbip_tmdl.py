from __future__ import annotations

import base64
import gzip
import json
import logging
import subprocess
from datetime import UTC, date, datetime
from decimal import Decimal
from pathlib import Path
from types import SimpleNamespace
from typing import Any

import pytest

from core.compilers.pbip import rust_dax, tmdl
from core.compilers.pbip import rust_tmdl as bridge
from core.contracts.dataset import Dataset
from core.contracts.semantic_ir import (
    MODEL_SCHEMA_VERSION,
    DataType,
    Entity,
    Expression,
    Field,
    Metric,
    Parameter,
    Relationship,
    SemanticModel,
)
from core.rust_binary import workspace_binary

ROOT = Path(__file__).resolve().parents[2]
BINARY = workspace_binary("dataviz-pbip-tmdl")
LOGGER = "core.compilers.pbip.rust_tmdl"


@pytest.fixture(autouse=True)
def worker(monkeypatch: pytest.MonkeyPatch) -> None:
    assert BINARY.is_file()
    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    monkeypatch.setenv(bridge.BINARY_ENV, str(BINARY))


def _check_all_modes(
    monkeypatch: pytest.MonkeyPatch,
    caplog: pytest.LogCaptureFixture,
    fn_name: str,
    oracle_name: str,
    *args: Any,
    **kwargs: Any,
) -> tuple[str, list[str]]:
    fn = getattr(tmdl, fn_name)
    oracle = getattr(tmdl, oracle_name)
    expected = oracle(*args, **kwargs)

    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    default_result = fn(*args, **kwargs)
    assert default_result == expected

    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    rust_result = fn(*args, **kwargs)
    assert bridge._same_tmdl(rust_result, expected), (rust_result, expected)

    caplog.clear()
    monkeypatch.setenv(bridge.MODE_ENV, "shadow")
    with caplog.at_level(logging.INFO, logger=LOGGER):
        shadow_result = fn(*args, **kwargs)
    assert shadow_result == expected
    assert caplog.messages == ["rust_pbip_tmdl status=match"]
    return expected


def test_public_all_matches_three_functions() -> None:
    assert set(tmdl.__all__) == {
        "render_model_tmdl",
        "render_relationships_tmdl",
        "render_table_tmdl",
    }


def test_same_tmdl_gzip_payload_comparison() -> None:
    rec_a = [{"a": 1, "b": 2.5}]
    rec_b = [{"a": 1, "b": 2.5}]
    rec_diff = [{"a": 1, "b": 3.5}]
    rec_reordered = [{"b": 2.5, "a": 1}]

    def make_line(records: list[dict[str, Any]], level: int) -> str:
        raw = json.dumps(records, separators=(",", ":")).encode("utf-8")
        b64 = base64.b64encode(gzip.compress(raw, compresslevel=level, mtime=0)).decode("ascii")
        return f'\t\t\t\tPayload = Binary.FromText("{b64}", BinaryEncoding.Base64),'

    line_lvl1 = make_line(rec_a, 1)
    line_lvl9 = make_line(rec_b, 9)
    line_diff = make_line(rec_diff, 9)
    line_reordered = make_line(rec_reordered, 9)

    assert bridge._same_tmdl((f"head\n{line_lvl1}\ntail\n", []), (f"head\n{line_lvl9}\ntail\n", []))
    assert not bridge._same_tmdl(
        (f"head\n{line_lvl1}\ntail\n", []), (f"head\n{line_diff}\ntail\n", [])
    )
    assert not bridge._same_tmdl(
        (f"head\n{line_lvl1}\ntail\n", []), (f"head\n{line_reordered}\ntail\n", [])
    )
    assert not bridge._same_tmdl(
        (f"head\n{line_lvl1}\ntail\n", []),
        ('head\n\t\t\t\tPayload = Binary.FromText("not_valid_b64!", BinaryEncoding.Base64),\ntail\n', []),
    )
    assert not bridge._same_tmdl(("a\nb\n", ["n1"]), ("a\nb\n", ["n2"]))


def test_render_table_tmdl_parity_across_modes(
    monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture
) -> None:
    entity = Entity(
        name="O'Brien Sales",
        fields=[
            Field("Order Id", DataType.STRING, is_key=True),
            Field("Qty", DataType.INTEGER),
            Field("Amount", DataType.DECIMAL),
            Field("Active", DataType.BOOLEAN),
            Field("Order Date", DataType.DATE),
            Field("Created At", DataType.DATETIME),
            Field("Cut Off", DataType.TIME),
            Field("Raw", DataType.BINARY),
            Field("Missing Physical", DataType.UNKNOWN),
            Field(
                "__bridge_case_manuf",
                DataType.STRING,
                hidden=True,
                description='case_sensitive_surrogate_for:Manuf "A"',
            ),
            Field(
                "Full Label",
                DataType.STRING,
                expression=Expression(
                    kind="binary",
                    op="add",
                    data_type=DataType.STRING,
                    children=(
                        Expression(kind="field_ref", name="Order Id", entity="O'Brien Sales"),
                        Expression(kind="literal", value=" - OK", data_type=DataType.STRING),
                    ),
                ),
            ),
            Field(
                "MultiLineCalc",
                DataType.DECIMAL,
                expression=Expression(
                    kind="opaque",
                    name="dax",
                    value="VAR x = 1\nRETURN x + 2",
                ),
            ),
        ],
    )
    dataset = Dataset.from_records(
        "O'Brien Sales",
        [
            {
                "Order Id": "A1",
                "Qty": 5,
                "Amount": 12.5,
                "Active": True,
                "Order Date": date(2026, 1, 2),
                "Created At": datetime(2026, 1, 2, 3, 4, 5, tzinfo=UTC),
                "Cut Off": "03:04:05",
                "Raw": b"\x00\x01",
                "__bridge_case_manuf": "manuf a",
                'Col"Quote': Decimal("4.25"),
            },
            {
                "Order Id": "A2",
                "Qty": None,
                "Amount": float("nan"),
                "Active": False,
                "Order Date": float("inf"),
                "Created At": float("-inf"),
                "Cut Off": -0.0,
                "Raw": None,
                "__bridge_case_manuf": "manuf b",
                'Col"Quote': None,
            },
        ],
        columns=(
            "Order Id",
            "Qty",
            "Amount",
            "Active",
            "Order Date",
            "Created At",
            "Cut Off",
            "Raw",
            "__bridge_case_manuf",
            'Col"Quote',
        ),
    )
    measures = [
        Metric(
            name="Total Amount",
            entity="O'Brien Sales",
            data_type=DataType.DECIMAL,
            format_string="#,##0.00",
            expression=Expression(
                kind="agg",
                name="sum",
                children=(Expression(kind="field_ref", name="Amount", entity="O'Brien Sales"),),
            ),
        ),
        Metric(
            name="Long Multi Measure",
            entity="O'Brien Sales",
            hidden=True,
            data_type=DataType.STRING,
            expression=Expression(
                kind="opaque",
                name="dax",
                value="CALCULATE(\nSUM('O''Brien Sales'[Amount]),\nALL('O''Brien Sales')\n)"
                + " + 0" * 15,
            ),
        ),
    ]
    parameters = [
        Parameter(name="Top N", data_type=DataType.INTEGER, default_value=10),
        Parameter(
            name="Region Param",
            data_type=DataType.STRING,
            default_value="North",
        ),
        Parameter(
            name="Nullable Param",
            data_type=DataType.DECIMAL,
            default_value=None,
        ),
    ]
    _check_all_modes(
        monkeypatch,
        caplog,
        "render_table_tmdl",
        "_render_table_tmdl_python",
        entity,
        dataset,
        measures=measures,
        parameters=parameters,
    )

    empty_entity = Entity(name="empty'table\u200b", fields=[])
    empty_ds = Dataset(name="empty'table\u200b", columns=(), rows=())
    _check_all_modes(
        monkeypatch,
        caplog,
        "render_table_tmdl",
        "_render_table_tmdl_python",
        empty_entity,
        empty_ds,
    )


def test_render_table_tmdl_parameter_definition_and_empty_literal(
    monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture
) -> None:
    param_def = Parameter(
        name="Empty'Text",
        data_type=DataType.STRING,
        default_value="",
        allowed_values=["", "Alpha", "Beta"],
        description="Prompt text",
    )
    entity = Entity(name="_Parameter_Empty'Text", fields=[Field("Value", DataType.STRING)])
    ds = Dataset.from_records("_Parameter_Empty'Text", [{"Value": ""}])
    text, _ = _check_all_modes(
        monkeypatch,
        caplog,
        "render_table_tmdl",
        "_render_table_tmdl_python",
        entity,
        ds,
        parameter_definition=param_def,
    )
    assert 'Source = #table({"Value"}, {{""}})' in text
    assert "BI_Bridge_NeutralParameter" in text

    set_param_def = Parameter(
        name="Region Set",
        data_type=DataType.STRING,
        is_set=True,
        default_value=("East", "West"),
        allowed_values=["East", "West", "North"],
        description="Set param",
    )
    set_entity = Entity(name="_Parameter_Region Set", fields=[Field("Value", DataType.STRING)])
    set_ds = Dataset.from_records("_Parameter_Region Set", [{"Value": "East"}])
    _check_all_modes(
        monkeypatch,
        caplog,
        "render_table_tmdl",
        "_render_table_tmdl_python",
        set_entity,
        set_ds,
        parameter_definition=set_param_def,
    )


def test_render_table_tmdl_respects_dax_mode_without_nested_spawns(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    dax_calls: list[str] = []
    orig_dax_dispatch = rust_dax.dispatch

    def spy_dispatch(
        expr: Expression, oracle: Any, *, default_entity: str = ""
    ) -> tuple[str, list[str]]:
        dax_calls.append(default_entity)
        return orig_dax_dispatch(expr, oracle, default_entity=default_entity)

    monkeypatch.setattr("core.compilers.pbip.dax.dispatch", spy_dispatch)
    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    entity = Entity(
        name="sales",
        fields=[
            Field("amount", DataType.DECIMAL),
            Field(
                "doubled",
                DataType.DECIMAL,
                expression=Expression(
                    kind="binary",
                    op="mul",
                    children=(
                        Expression(kind="field_ref", name="amount", entity="sales"),
                        Expression(kind="literal", value=2),
                    ),
                ),
            ),
        ],
    )
    ds = Dataset.from_records("sales", [{"amount": 10.0}])
    measure = Metric(
        name="Total",
        entity="sales",
        data_type=DataType.DECIMAL,
        expression=Expression(
            kind="agg",
            name="sum",
            children=(Expression(kind="field_ref", name="amount", entity="sales"),),
        ),
    )
    rendered, _ = tmdl.render_table_tmdl(entity, ds, measures=[measure])
    assert "column 'doubled' = ('sales'[amount] * 2)" in rendered
    assert "measure 'Total' = SUM('sales'[amount])" in rendered
    assert dax_calls == ["sales", "sales"]


@pytest.mark.parametrize("bad_type", [DataType.UNKNOWN, DataType.VARIANT])
def test_unsupported_column_types_raise_value_error_parity(
    monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture, bad_type: DataType
) -> None:
    entity = Entity(
        name="items",
        fields=[
            Field("value", bad_type),
            Field(
                "later_calc",
                DataType.STRING,
                expression=Expression(kind="field_ref", name="value", entity="items"),
            ),
        ],
    )
    ds = Dataset.from_records("items", [], columns=("value",))

    monkeypatch.delenv(bridge.MODE_ENV, raising=False)
    with pytest.raises(ValueError) as py_exc:
        tmdl.render_table_tmdl(entity, ds)
    assert type(py_exc.value) is ValueError

    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    with pytest.raises(ValueError) as rust_exc:
        tmdl.render_table_tmdl(entity, ds)
    assert type(rust_exc.value) is ValueError
    assert str(rust_exc.value) == str(py_exc.value)

    caplog.clear()
    monkeypatch.setenv(bridge.MODE_ENV, "shadow")
    with caplog.at_level(logging.INFO, logger=LOGGER):
        with pytest.raises(ValueError) as shadow_exc:
            tmdl.render_table_tmdl(entity, ds)
    assert str(shadow_exc.value) == str(py_exc.value)
    assert caplog.messages == ["rust_pbip_tmdl status=python_error"]


def test_render_relationships_tmdl_parity_across_modes(
    monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture
) -> None:
    empty_model = SemanticModel(schema_version=MODEL_SCHEMA_VERSION, name="empty")
    _check_all_modes(
        monkeypatch,
        caplog,
        "render_relationships_tmdl",
        "_render_relationships_tmdl_python",
        empty_model,
    )

    rels = [
        Relationship(
            name="r_many_to_one",
            from_entity="sales",
            from_fields=["customer_id"],
            to_entity="customer",
            to_fields=["id"],
            cardinality="many_to_one",
            cross_filter="single",
            active=True,
        ),
        Relationship(
            name="r_one_to_many",
            from_entity="Order Header",
            from_fields=["O'Brien Key"],
            to_entity="123target",
            to_fields=["españa_key"],
            cardinality="one_to_many",
            cross_filter="both",
            active=False,
        ),
        SimpleNamespace(
            name="r_one_to_one",
            from_entity="sales",
            from_fields=["a", "b"],
            to_entity="customer",
            to_fields=["a", "b"],
            cardinality="one_to_one",
            cross_filter="oneDirection",
            active=True,
        ),
        Relationship(
            name="r_many_to_many",
            from_entity="sales",
            from_fields=["c"],
            to_entity="customer",
            to_fields=["d"],
            cardinality="many_to_many",
            cross_filter="single",
        ),
        SimpleNamespace(
            name="r_empty_fields",
            from_entity="sales",
            from_fields=[],
            to_entity="customer",
            to_fields=["id"],
            cardinality="many_to_one",
            cross_filter="single",
            active=True,
        ),
        SimpleNamespace(
            name="r_weird'meta\u200b",
            from_entity="sales",
            from_fields=["x"],
            to_entity="customer",
            to_fields=["y"],
            cardinality="custom_card",
            cross_filter="custom_cf",
            active=True,
        ),
    ]
    pseudo_model: Any = SimpleNamespace(relationships=rels)
    _check_all_modes(
        monkeypatch,
        caplog,
        "render_relationships_tmdl",
        "_render_relationships_tmdl_python",
        pseudo_model,
    )


def test_render_relationships_tmdl_join_key_mode_parity_across_modes(
    monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture
) -> None:
    model = SemanticModel(
        schema_version=MODEL_SCHEMA_VERSION,
        name="date_part",
        entities=[
            Entity(
                name="Sales",
                fields=[Field("Order Date", DataType.DATETIME), Field("Region", DataType.STRING)],
            ),
            Entity(name="Calendar", fields=[Field("Date", DataType.DATE)]),
            Entity(name="Region", fields=[Field("Key", DataType.STRING)]),
        ],
        relationships=[
            Relationship(
                name="r_region",
                from_entity="Sales",
                from_fields=["Region"],
                to_entity="Region",
                to_fields=["Key"],
            ),
            Relationship(
                name="r_date",
                from_entity="Sales",
                from_fields=["Order Date"],
                to_entity="Calendar",
                to_fields=["Date"],
                join_key_mode="date_part",
            ),
            Relationship(
                name="r_date_inactive",
                from_entity="Sales",
                from_fields=["Order Date"],
                to_entity="Calendar",
                to_fields=["Date"],
                cross_filter="both",
                active=False,
                join_key_mode="date_part",
            ),
        ],
    )
    result = _check_all_modes(
        monkeypatch,
        caplog,
        "render_relationships_tmdl",
        "_render_relationships_tmdl_python",
        model,
    )
    assert result == (
        "relationship 'r_region'\n"
        "\tfromColumn: Sales.Region\n"
        "\ttoColumn: Region.Key\n"
        "\n"
        "relationship 'r_date'\n"
        "\tjoinOnDateBehavior: datePartOnly\n"
        "\tfromColumn: Sales.'Order Date'\n"
        "\ttoColumn: Calendar.Date\n"
        "\n"
        "relationship 'r_date_inactive'\n"
        "\tcrossFilteringBehavior: bothDirections\n"
        "\tisActive: false\n"
        "\tjoinOnDateBehavior: datePartOnly\n"
        "\tfromColumn: Sales.'Order Date'\n"
        "\ttoColumn: Calendar.Date\n",
        [],
    )


@pytest.mark.parametrize("mode", ["dateAndTime", "datePartOnly", "DATE_PART", ""])
def test_render_relationships_tmdl_rejects_unknown_join_key_mode_across_modes(
    monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture, mode: str
) -> None:
    rel = SimpleNamespace(
        name="r_bad",
        from_entity="Sales",
        from_fields=["Order Date"],
        to_entity="Calendar",
        to_fields=["Date"],
        cardinality="many_to_one",
        cross_filter="single",
        active=True,
        join_key_mode=mode,
    )
    model: Any = SimpleNamespace(relationships=[rel])
    expected = f"relationship 'r_bad': unsupported join_key_mode {mode!r}"

    with pytest.raises(ValueError) as py_exc:
        tmdl._render_relationships_tmdl_python(model)
    assert str(py_exc.value) == expected

    monkeypatch.setenv(bridge.MODE_ENV, "rust")
    with pytest.raises(ValueError) as rust_exc:
        tmdl.render_relationships_tmdl(model)
    assert type(rust_exc.value) is ValueError
    assert str(rust_exc.value) == expected

    caplog.clear()
    monkeypatch.setenv(bridge.MODE_ENV, "shadow")
    with caplog.at_level(logging.INFO, logger=LOGGER):
        with pytest.raises(ValueError) as shadow_exc:
            tmdl.render_relationships_tmdl(model)
    assert str(shadow_exc.value) == expected
    assert caplog.messages == ["rust_pbip_tmdl status=python_error"]


def test_render_model_tmdl_parity_and_errors_across_modes(
    monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture
) -> None:
    base_model = SemanticModel(
        schema_version=MODEL_SCHEMA_VERSION,
        name="sales_demo",
        entities=[
            Entity(name="sales", fields=[Field("id", DataType.STRING)]),
            Entity(name="O'Brien Customers", fields=[Field("id", DataType.STRING)]),
        ],
    )
    _check_all_modes(
        monkeypatch,
        caplog,
        "render_model_tmdl",
        "_render_model_tmdl_python",
        base_model,
        extra_table_names=("_measures", "_Parameter_Top N"),
    )
    _check_all_modes(
        monkeypatch,
        caplog,
        "render_model_tmdl",
        "_render_model_tmdl_python",
        base_model,
        relationship_strategy="materialized_federation",
    )

    rel_model = SemanticModel(
        schema_version=MODEL_SCHEMA_VERSION,
        name="sales_demo",
        entities=base_model.entities,
        relationships=[
            Relationship(
                name="rel1",
                from_entity="sales",
                from_fields=["id"],
                to_entity="O'Brien Customers",
                to_fields=["id"],
            )
        ],
    )
    _check_all_modes(
        monkeypatch,
        caplog,
        "render_model_tmdl",
        "_render_model_tmdl_python",
        rel_model,
    )

    for bad_model, bad_strategy in (
        (rel_model, "materialized_federation"),
        (base_model, "weird'strat\n\u200b"),
    ):
        monkeypatch.delenv(bridge.MODE_ENV, raising=False)
        with pytest.raises(ValueError) as py_exc:
            tmdl.render_model_tmdl(bad_model, relationship_strategy=bad_strategy)
        monkeypatch.setenv(bridge.MODE_ENV, "rust")
        with pytest.raises(ValueError) as rust_exc:
            tmdl.render_model_tmdl(bad_model, relationship_strategy=bad_strategy)
        assert type(rust_exc.value) is ValueError
        assert str(rust_exc.value) == str(py_exc.value)


def test_python_bridge_bounds_and_hostile_responses(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setenv(bridge.MODE_ENV, "rust")

    cyclic: list[Any] = []
    cyclic.append(cyclic)
    entity = Entity(name="items", fields=[Field("val", DataType.STRING)])
    ds_cyclic = Dataset(name="items", columns=("val",), rows=({"val": cyclic},))
    with pytest.raises(bridge.RustPbipTmdlError, match="cycle"):
        tmdl.render_table_tmdl(entity, ds_cyclic)

    deep: dict[str, Any] = {"leaf": 1}
    for _ in range(bridge.MAX_REQUEST_DEPTH + 2):
        deep = {"nested": deep}
    ds_deep = Dataset(name="items", columns=("val",), rows=({"val": deep},))
    with pytest.raises(bridge.RustPbipTmdlError, match="depth"):
        tmdl.render_table_tmdl(entity, ds_deep)

    ds_big_int = Dataset(name="items", columns=("val",), rows=({"val": 1 << 70},))
    with pytest.raises(bridge.RustPbipTmdlError, match="integer"):
        tmdl.render_table_tmdl(entity, ds_big_int)

    model = SemanticModel(schema_version=MODEL_SCHEMA_VERSION, name="demo")
    with pytest.raises(bridge.RustPbipTmdlError, match="sequence"):
        tmdl.render_model_tmdl(model, extra_table_names=("t",) * (bridge.MAX_ITEMS + 1))

    for bad_payload in (
        b"",
        b"not json",
        b'{"protocol":"dataviz.pbip_tmdl.v1","status":"ok","tmdl":"x","tmdl":"y","notes":[]}',
        b'{"protocol":"dataviz.pbip_tmdl.v1","status":"ok","tmdl":NaN,"notes":[]}',
        b'{"protocol":"wrong","status":"ok","tmdl":"","notes":[]}',
        b'{"protocol":"dataviz.pbip_tmdl.v1","status":"ok","tmdl":123,"notes":[]}',
        b'{"protocol":"dataviz.pbip_tmdl.v1","status":"ok","tmdl":"","notes":[],"extra":1}',
        b'{"protocol":"dataviz.pbip_tmdl.v1","status":"rejected","reason":"Bad Reason!"}',
        b'{"protocol":"dataviz.pbip_tmdl.v1","status":"oracle_error","class":"RuntimeError","message":"x"}',
        b'{"protocol":"dataviz.pbip_tmdl.v1","status":"mystery"}',
    ):
        monkeypatch.setattr(bridge, "_invoke", lambda *_args, raw=bad_payload: raw)
        with pytest.raises(bridge.RustPbipTmdlError):
            bridge.render_model_tmdl_native(model)

    oversized_depth = b"[" * (bridge.MAX_RESPONSE_DEPTH + 1) + b"]" * (
        bridge.MAX_RESPONSE_DEPTH + 1
    )
    with pytest.raises(bridge.RustPbipTmdlError, match="nesting budget"):
        bridge.parse_response(oversized_depth)


def test_worker_binary_direct_cli_contracts() -> None:
    valid_req = json.dumps(
        {
            "protocol": bridge.PROTOCOL,
            "op": "render_model_tmdl",
            "entity_names": ["sales"],
            "has_relationships": False,
            "extra_table_names": [],
            "relationship_strategy": "",
            "escapes": {},
        }
    ).encode("utf-8")
    res = subprocess.run([str(BINARY)], input=valid_req, capture_output=True, check=False)
    assert res.returncode == 0
    model = SemanticModel(
        schema_version=MODEL_SCHEMA_VERSION,
        name="demo",
        entities=[Entity(name="sales", fields=[])],
    )
    expected_tmdl, expected_notes = tmdl._render_model_tmdl_python(model)
    assert json.loads(res.stdout) == {
        "protocol": bridge.PROTOCOL,
        "status": "ok",
        "tmdl": expected_tmdl,
        "notes": expected_notes,
    }

    for payload, expected_reason in (
        (b'{"a":1,"a":2}', "json_duplicate_key"),
        (b'{"a":1} trailing', "json_trailing_data"),
        (b'{"a":"\\ud800"}', "json_lone_surrogate"),
        (b'{"protocol":"wrong","op":"render_model_tmdl"}', "protocol_mismatch"),
        (b'{"protocol":"dataviz.pbip_tmdl.v1","op":"nope"}', "unknown_op"),
    ):
        rejected = subprocess.run([str(BINARY)], input=payload, capture_output=True, check=False)
        assert rejected.returncode == 0
        body = json.loads(rejected.stdout)
        assert body["protocol"] == bridge.PROTOCOL
        assert body["status"] == "rejected"
        assert body["reason"] == expected_reason
