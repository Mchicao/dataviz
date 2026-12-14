from dataclasses import replace
from decimal import Decimal

import pytest

from apps.dataviz_service.runtime.duckdb_executor import (
    DuckDBLimits,
    DuckDBQueryExecutor,
    QueryResultTooLargeError,
    WindowedDataset,
)
from apps.dataviz_service.runtime.errors import QueryInputTooLargeError, RuntimeMaterializationError
from apps.dataviz_service.server import JsonModelEncoder
from apps.dataviz_service.tests.test_relationship_rls import (
    BY_REGION,
    BY_SEGMENT,
    LOOKUP,
    MANAGERS,
    OWNERS,
    PRINCIPAL,
    SEGMENT,
    TOTAL,
    data,
    eq,
    literal,
    ref,
    secured,
    store_for,
    who,
)
from core.contracts.dataset import Dataset
from core.contracts.query_ast import Predicate, QuerySpec, SelectItem, SortKey
from core.contracts.semantic_ir import (
    DataType,
    Entity,
    Expression,
    Field,
    Metric,
    Relationship,
    RLSIntent,
)


def measure(name):
    return Expression(kind="measure_ref", name=name)


def agg(name, child):
    return Expression(kind="agg", name=name, children=[child])


ALICE_SHARE = Metric("alice_share", agg("sum", Expression(kind="conditional", children=[
    eq(ref("fact", "owner"), literal("alice")), ref("fact", "amount"), literal(None)])), entity="fact")
OPEN_DAYS = Metric("open_days", agg("avg", Expression(kind="func", name="date_diff", children=[
    ref("fact", "opened"), ref("fact", "closed")])), entity="fact")
DAY_SPAN = Metric("day_span", agg("sum", Expression(kind="func", name="date_diff", children=[
    ref("fact", "start"), ref("fact", "end")])), entity="fact")
KNOWN = Metric("known", agg("sum", Expression(kind="conditional", children=[
    eq(ref("fact", "key"), literal(None)), literal(None), literal(1)])), entity="fact")


def model(*policies, relationships=(LOOKUP, SEGMENT)):
    base = secured(*policies, relationships=relationships)
    fact = next(entity for entity in base.entities if entity.name == "fact")
    temporal = [Field("opened"), Field("closed"), Field("start"), Field("end")]
    entities = [Entity("fact", [*fact.fields, *temporal]) if entity.name == "fact" else entity
                for entity in base.entities]
    return replace(base, entities=entities, metrics=[*base.metrics, ALICE_SHARE, OPEN_DAYS, DAY_SPAN, KNOWN])


def datasets():
    from datetime import date

    values = data()
    stamps = [("2020-01-01T00:00:00", "2020-03-01T12:00:00"), ("2020-01-05", "2020-01-04T23:59:59"),
              ("2020-02-01 08:30", "2020-02-11 08:29:59.5"), (None, "2020-01-01"),
              ("2021-06-01T00:00:00", "2021-06-01T00:00:00"), ("2020-02-28", "2020-03-01")]
    days = [(date(2020, 1, 1), date(2020, 3, 1)), (date(2020, 1, 5), date(2020, 1, 4)), (None, None),
            (date(2021, 1, 1), date(2022, 1, 1)), (date(2020, 2, 1), None), (date(2024, 2, 28), date(2024, 3, 1))]
    rows = [{**row, "opened": opened, "closed": closed, "start": start, "end": end}
            for row, (opened, closed), (start, end) in zip(values["fact"].rows, stamps, days, strict=True)]
    values["fact"] = Dataset.from_records("physical-facts", rows)
    return values


def pair(tmp_path, semantic, *, values=None, roles=None, cap=1):
    python, _, _ = store_for(tmp_path / "python", semantic, roles=roles, datasets=values or datasets())
    python._duckdb_executor = None
    duck, _, _ = store_for(tmp_path / "duck", semantic, roles=roles, datasets=values or datasets())
    duck._duckdb_executor = DuckDBQueryExecutor(work_dir=tmp_path / "worker")
    duck._max_query_rows = cap
    return python, duck


def both(python, duck, query, user="alice"):
    expected = python.execute_query("tenant", "v1", query, principal=who(user))
    actual = duck.execute_query("tenant", "v1", query, principal=who(user))
    assert actual.columns == expected.columns
    assert actual.rows == expected.rows
    return actual


BY_BOTH = QuerySpec("fact", select=[SelectItem(ref("dim", "name"), "region"),
                                    SelectItem(ref("segment", "label"), "segment"), TOTAL,
                                    SelectItem(measure("alice_share"), "alice"),
                                    SelectItem(measure("open_days"), "days"),
                                    SelectItem(measure("day_span"), "span"),
                                    SelectItem(measure("known"), "known")],
                    group_by=[ref("dim", "name"), ref("segment", "label")])
QUERIES = {
    "single_hop_blank_member": BY_REGION,
    "second_lookup": BY_SEGMENT,
    "two_lookups_conditional_and_date_diff": BY_BOTH,
    "dimension_selection_and_fact_filter": replace(
        BY_REGION, selections=[Predicate("in", ref("dim", "name"), ["North", "West"])],
        filters=[Predicate("ne", ref("fact", "name"), ["f1"])]),
    "dimension_not_in_keeps_blank": replace(
        BY_REGION, filters=[Predicate("not_in", ref("dim", "name"), ["South"])]),
    "dimension_is_null": replace(BY_REGION, filters=[Predicate("is_null", ref("dim", "name"), [])]),
    "row_level_projection": QuerySpec("fact", select=[
        SelectItem(ref("fact", "name"), "fact"), SelectItem(ref("dim", "name"), "dim"),
        SelectItem(ref("dim", "tier"), "tier")]),
    "sorted_window": replace(BY_REGION, sort_by=[SortKey(ref("", "total"), "desc")], limit=2, offset=1),
    "ungrouped_total": QuerySpec("fact", select=[TOTAL, SelectItem(measure("known"), "known")],
                                 filters=[Predicate("eq", ref("segment", "label"), ["Alpha"])]),
}


@pytest.fixture(scope="module")
def default_pair(tmp_path_factory):
    return pair(tmp_path_factory.mktemp("default_pair"), model())


@pytest.mark.parametrize("name", sorted(QUERIES))
def test_duckdb_relationships_match_python_executor(default_pair, name):
    both(*default_pair, QUERIES[name])


def test_blank_member_and_window_metadata(tmp_path):
    python, duck = pair(tmp_path, model())
    result = both(python, duck, BY_REGION)
    assert {row["region"]: row["total"] for row in result.rows}[None] == Decimal("12.0000")
    window = both(python, duck, replace(BY_REGION, limit=2))
    assert isinstance(window, WindowedDataset) and window.has_more and window.total_rows is None
    tail = both(python, duck, replace(BY_REGION, limit=2, offset=2))
    assert (tail.has_more, tail.total_rows, len(tail.rows)) == (False, 4, 2)
    assert JsonModelEncoder.encode(tail)["has_more"] is False


@pytest.mark.parametrize("policies,roles", [
    ((MANAGERS,), {}),
    ((OWNERS,), {}),
    ((MANAGERS, OWNERS), {}),
    ((replace(MANAGERS, roles=["auditor"]),), {}),
    ((replace(MANAGERS, roles=["auditor"]),), {"alice": {"auditor"}}),
    ((RLSIntent("open", "dim", Expression(kind="field_ref", entity="dim", name="open",
                                          data_type=DataType.BOOLEAN)),), {}),
])
def test_relationship_rls_propagates_identically(tmp_path, policies, roles):
    python, duck = pair(tmp_path, model(*policies), roles=roles)
    for user in ("alice", "carol", "nobody"):
        for query in (BY_REGION, BY_BOTH, QUERIES["row_level_projection"]):
            both(python, duck, query, user)


def test_dimension_rls_drops_blank_and_unmatched_facts(tmp_path):
    python, duck = pair(tmp_path, model(MANAGERS))
    rows = both(python, duck, BY_REGION, "alice").rows
    assert {row["region"] for row in rows} == {"North", "West"}
    assert both(python, duck, BY_REGION, "nobody").rows == ()


def test_duplicate_lookup_keys_fail_in_both_engines(tmp_path):
    values = datasets()
    values["dim"] = Dataset.from_records("physical-dimensions", [*values["dim"].rows, {
        **values["dim"].rows[0], "name": "Duplicate"}])
    python, duck = pair(tmp_path, model(), values=values)
    for store in (python, duck):
        with pytest.raises(RuntimeMaterializationError, match="Duplicate lookup key"):
            store.execute_query("tenant", "v1", BY_REGION, principal=who("alice"))


def test_one_to_one_duplicate_fact_key_fails_in_both_engines(tmp_path):
    single = replace(LOOKUP, cardinality="one_to_one")
    python, duck = pair(tmp_path, model(relationships=(single, SEGMENT)))
    for store in (python, duck):
        with pytest.raises(RuntimeMaterializationError, match="one-to-one"):
            store.execute_query("tenant", "v1", BY_REGION, principal=who("alice"))


def test_unsupported_expressions_fall_back_to_the_capped_python_path(tmp_path):
    upper = QuerySpec("fact", select=[SelectItem(Expression(kind="func", name="upper", children=[
        ref("dim", "name")]), "region"), TOTAL], group_by=[Expression(kind="func", name="upper", children=[
            ref("dim", "name")])])
    python, duck = pair(tmp_path, model(MANAGERS), cap=1)
    with pytest.raises(QueryInputTooLargeError):
        duck.execute_query("tenant", "v1", upper, principal=who("alice"))
    duck._max_query_rows = 1000
    both(python, duck, upper)


def test_float_keys_are_refused_by_duckdb_and_served_by_python(tmp_path):
    values = datasets()
    values["fact"] = Dataset.from_records("physical-facts", [
        {**row, "fk": None if row["fk"] is None else float(row["fk"])} for row in values["fact"].rows])
    values["dim"] = Dataset.from_records("physical-dimensions", [
        {**row, "pk": None if row["pk"] is None else float(row["pk"])} for row in values["dim"].rows])
    python, duck = pair(tmp_path, model(), values=values, cap=1)
    with pytest.raises(QueryInputTooLargeError):
        duck.execute_query("tenant", "v1", BY_REGION, principal=who("alice"))
    duck._max_query_rows = 1000
    both(python, duck, BY_REGION)


def test_invalid_iso_text_never_reaches_a_duckdb_result(tmp_path):
    values = datasets()
    values["fact"] = Dataset.from_records("physical-facts", [
        {**row, "opened": "2020-1-5" if index == 0 else row["opened"]}
        for index, row in enumerate(values["fact"].rows)])
    python, duck = pair(tmp_path, model(), values=values, cap=1)
    query = QuerySpec("fact", select=[SelectItem(measure("open_days"), "days")])
    with pytest.raises(QueryInputTooLargeError):
        duck.execute_query("tenant", "v1", query, principal=who("alice"))
    duck._max_query_rows = 1000
    with pytest.raises(Exception) as python_error:
        python.execute_query("tenant", "v1", query, principal=who("alice"))
    with pytest.raises(type(python_error.value)):
        duck.execute_query("tenant", "v1", query, principal=who("alice"))


def test_window_cap_applies_per_window(tmp_path):
    python, duck = pair(tmp_path, model())
    duck._duckdb_executor = DuckDBQueryExecutor(limits=DuckDBLimits(max_result_rows=2), work_dir=tmp_path / "cap")
    rows = QUERIES["row_level_projection"]
    expected = python.execute_query("tenant", "v1", replace(rows, limit=2, offset=3), principal=who("alice"))
    actual = duck.execute_query("tenant", "v1", replace(rows, limit=2, offset=3), principal=who("alice"))
    assert actual.rows == expected.rows and actual.has_more and len(actual.rows) == 2
    with pytest.raises(QueryResultTooLargeError):
        duck.execute_query("tenant", "v1", rows, principal=who("alice"))
    with pytest.raises(QueryResultTooLargeError):
        duck.execute_query("tenant", "v1", replace(rows, limit=3), principal=who("alice"))


def test_inactive_relationships_are_ignored(tmp_path):
    inactive = Relationship("closing", "fact", ["part"], "segment", ["part"], active=False)
    python, duck = pair(tmp_path, model(relationships=(LOOKUP, SEGMENT, inactive)))
    both(python, duck, BY_SEGMENT)


def test_principal_literal_ordering_with_filters(tmp_path):
    policy = RLSIntent("managers", "dim", Expression(kind="binary", op="and", children=[
        eq(ref("dim", "manager"), PRINCIPAL), eq(ref("dim", "part"), literal("a"))]))
    python, duck = pair(tmp_path, model(policy))
    query = replace(BY_BOTH, filters=[Predicate("ne", ref("fact", "name"), ["f2"])],
                    selections=[Predicate("in", ref("dim", "name"), ["North", "West"])])
    assert both(python, duck, query).rows


def test_query_offset_contract_is_backward_compatible():
    plain = QuerySpec("fact", select=[TOTAL], limit=5)
    assert "offset" not in plain.to_dict() and "offset" not in plain.to_json()
    windowed = QuerySpec.from_dict({**plain.to_dict(), "offset": 10})
    assert windowed.offset == 10 and QuerySpec.from_json(windowed.to_json()) == windowed
    for invalid in (-1, True, 1.5, "2"):
        with pytest.raises(ValueError, match="offset"):
            QuerySpec("fact", offset=invalid)


def test_python_executor_applies_offset_after_sorting():
    from apps.dataviz_service.runtime.executor import QueryExecutor

    values = Dataset.from_records("t", [{"v": value} for value in (3, 1, 2, 5, 4)])
    query = QuerySpec("t", select=[SelectItem(ref("", "v"))], sort_by=[SortKey(ref("", "v"))])
    assert [row["v"] for row in QueryExecutor().execute(replace(query, limit=2, offset=1), values).rows] == [2, 3]
    assert [row["v"] for row in QueryExecutor().execute(replace(query, offset=3), values).rows] == [4, 5]


def test_sorting_by_a_selected_measure_or_aggregate_uses_its_output_column(tmp_path):
    from apps.dataviz_service.runtime.query_planner import sort_by_outputs

    python, duck = pair(tmp_path, model())
    by_measure = replace(BY_REGION, sort_by=[SortKey(measure("total"), "desc")], limit=3)
    assert [row["region"] for row in both(python, duck, by_measure).rows] == ["West", "North", None]
    count = agg("count", ref("fact", "name"))
    by_aggregate = QuerySpec("fact", select=[SelectItem(count, "n"), SelectItem(ref("dim", "name"), "region")],
                             group_by=[ref("dim", "name")], sort_by=[SortKey(count, "desc"), SortKey(ref("dim", "name"))])
    assert [row["n"] for row in both(python, duck, by_aggregate).rows] == [2, 2, 1, 1]
    shared = QuerySpec("fact", select=[SelectItem(count, "name"), SelectItem(ref("fact", "name"), "other")],
                       sort_by=[SortKey(count)])
    assert sort_by_outputs(shared) is shared
    unselected = QuerySpec("fact", select=[SelectItem(count, "n")], sort_by=[SortKey(measure("total"))])
    assert sort_by_outputs(unselected) is unselected


def test_planner_sorts_by_selected_measures_for_every_caller():
    from apps.dataviz_service.tests.test_relationship_rls import evaluate

    rows = evaluate(model(), replace(BY_REGION, sort_by=[SortKey(measure("total"), "desc")])).rows
    assert [row["region"] for row in rows] == ["West", "North", None, "South"]


def test_duckdb_bidirectional_and_many_to_many_semijoin_parity(tmp_path):
    tags_entity = Entity("tags", [Field("key", source_column="tk"), Field("part"),
                                  Field("tag", source_column="raw_tag"), Field("manager")])
    base_model = model(MANAGERS, relationships=(replace(LOOKUP, cross_filter="both"), SEGMENT))
    m2m_model = replace(
        base_model,
        entities=[*base_model.entities, tags_entity],
        relationships=[
            *base_model.relationships,
            Relationship("dim_tags", "dim", ["key", "part"], "tags", ["key", "part"], cardinality="many_to_many"),
        ],
        rls_intents=[
            MANAGERS,
            RLSIntent("tag_mgr", "tags", eq(ref("tags", "manager"), PRINCIPAL)),
        ],
    )
    values = {
        **datasets(),
        "tags": Dataset.from_records("physical-tags", [
            {"tk": 1, "part": "a", "raw_tag": "Promo", "manager": "alice"},
            {"tk": 1, "part": "a", "raw_tag": "Promo", "manager": "alice"},
            {"tk": 1, "part": "a", "raw_tag": "Holiday", "manager": "alice"},
            {"tk": 2, "part": "a", "raw_tag": "Promo", "manager": "carol"},
            {"tk": 1, "part": "b", "raw_tag": "Promo", "manager": "carol"},
            {"tk": None, "part": "a", "raw_tag": "Promo", "manager": "alice"},
        ]),
    }
    python, duck = pair(tmp_path / "m2m", m2m_model, values=values)
    for query in (
        replace(BY_REGION, filters=[Predicate("eq", ref("tags", "tag"), ["Promo"])]),
        replace(BY_REGION, filters=[Predicate("contains", ref("tags", "tag"), ["rom"])]),
        replace(BY_REGION, selections=[Predicate("in", ref("tags", "tag"), ["Promo", "Holiday"])],
                sort_by=[SortKey(ref("", "total"), "desc")], limit=1),
        QuerySpec("dim", select=[SelectItem(ref("dim", "name"), "region"),
                                 SelectItem(agg("sum", ref("dim", "tier")), "tiers")],
                  group_by=[ref("dim", "name")],
                  filters=[Predicate("in", ref("fact", "name"), ["f1", "f2", "f3"])]),
    ):
        for user in ("alice", "carol", "nobody"):
            both(python, duck, query, user)

    upper_semijoin = replace(BY_REGION, filters=[Predicate(
        "eq", Expression(kind="func", name="upper", children=[ref("tags", "tag")]), ["PROMO"])])
    with pytest.raises(QueryInputTooLargeError):
        duck.execute_query("tenant", "v1", upper_semijoin, principal=who("alice"))
    duck._max_query_rows = 1000
    assert both(python, duck, upper_semijoin, "alice").rows == ({"region": "North", "total": Decimal("30.3750")},)


def _calendar_sources(tmp_path, monkeypatch):
    import json
    from zipfile import ZipFile

    from core.importers.powerbi import import_powerbi
    from core.importers.powerbi.pbix_partial import import_pbix
    from tests.importers.test_pbix_model import _SCAN, _recorded
    from tests.importers.test_powerbi_source_ast import _build_pbip_project, _pbip_page

    facts = [
        ["2024-02-28T12:00:00", 2],
        ["2024-02-29T23:59:59.999999", 3],
        ["2024-03-01T12:00:00", 5],
        ["2024-03-02T00:00:00", 7],
        [None, 11],
        ["2024-03-03T00:00:00", 13],
    ]
    calendar = [[f"2024-{day}T00:00:00", day[:2]] for day in ("02-28", "02-29", "03-01", "03-02")]
    tables = [
        {
            "name": "Sales",
            "partitions": [{}],
            "columns": [
                {"name": "Stamp", "dataType": "dateTime"},
                {"name": "Amount", "dataType": "int64"},
            ],
        },
        {
            "name": "Calendar",
            "partitions": [{}],
            "columns": [
                {"name": "Day", "dataType": "dateTime"},
                {"name": "Period", "dataType": "string"},
            ],
        },
    ]
    edge = {
        "name": "ByDay",
        "isActive": True,
        "fromTable": "Sales",
        "fromColumn": "Stamp",
        "toTable": "Calendar",
        "toColumn": "Day",
        "fromCardinality": "many",
        "toCardinality": "one",
        "crossFilteringBehavior": "oneDirection",
        "joinOnDateBehavior": "datePartOnly",
    }
    tom = {"tables": tables, "relationships": [edge], "expressions": []}
    _recorded(monkeypatch, tmp_path, [tom, [6, 4], _SCAN], facts, calendar)

    def column(table, name):
        return {"Column": {"Expression": {"SourceRef": {"Entity": table}}, "Property": name}}

    def add(n, unit=0, expression=None):
        return {"DateAdd": {"Expression": expression or {"Now": {}}, "Amount": n, "TimeUnit": unit}}

    day = {"Column": {"Expression": {"SourceRef": {"Source": "c"}}, "Property": "Day"}}

    def between(start, end, unit=0):
        return {
            "Between": {
                "Expression": day,
                "LowerBound": {"DateSpan": {"Expression": start, "TimeUnit": unit}},
                "UpperBound": {"DateSpan": {"Expression": end, "TimeUnit": unit}},
            }
        }

    conditions = {
        "total": None,
        "present": {
            "Not": {
                "Expression": {
                    "Comparison": {
                        "ComparisonKind": 0,
                        "Left": day,
                        "Right": {"Literal": {"Value": "null"}},
                    }
                }
            }
        },
        "inclusive": between(add(-2, expression=add(1)), {"Now": {}}),
        "exclusive": between(add(-2), add(-1)),
        "previous": between(add(-1, 2), add(-1, 2), 2),
    }
    amount = {"Aggregation": {"Expression": column("Sales", "Amount"), "Function": 0}}
    project = _build_pbip_project(tmp_path)
    definition = project / "Sales.SemanticModel" / "definition"
    (definition / "model.tmdl").write_text(
        "model Summary\n\trelationship ByDay\n\t\tfromColumn: Sales.Stamp\n"
        "\t\ttoColumn: Calendar.Day\n\t\tcardinality: manyToOne\n"
        "\t\tjoinOnDateBehavior: datePartOnly\n",
        encoding="utf-8",
    )
    for table in tables:
        fields = "".join(
            f"\tcolumn {c['name']}\n\t\tdataType: {c['dataType']}\n\t\tsourceColumn: {c['name']}\n"
            for c in table["columns"]
        )
        (definition / "tables" / f"{table['name']}.tmdl").write_text(
            f"table {table['name']}\n{fields}", encoding="utf-8"
        )
    page, _ = _pbip_page(project)
    containers = []
    for index, (name, condition) in enumerate(conditions.items()):
        filters = (
            []
            if condition is None
            else [
                {
                    "name": name,
                    "field": column("Calendar", "Day"),
                    "type": "Advanced" if name == "present" else "RelativeDate",
                    "filter": {
                        "From": [{"Name": "c", "Entity": "Calendar", "Type": 0}],
                        "Where": [{"Condition": condition}],
                    },
                }
            ]
        )
        single = {
            "visualType": "card",
            "projections": {"Values": [{"queryRef": "v"}]},
            "prototypeQuery": {"Select": [{"Name": "v", **amount}]},
        }
        containers.append(
            {
                "config": json.dumps({"name": name, "singleVisual": single}),
                "filters": json.dumps(filters),
            }
        )
        visual = page / "visuals" / f"00000000-0000-0000-0000-{index + 10:012d}"
        visual.mkdir(exist_ok=True)
        state = {"Values": {"projections": [{"field": amount}]}}
        payload = {
            "visual": {"visualType": "card", "query": {"queryState": state}},
            "filterConfig": {"filters": filters},
        }
        (visual / "visual.json").write_text(json.dumps(payload), encoding="utf-8")
    archive = tmp_path / "calendar.pbix"
    layout = {"sections": [{"name": "page", "visualContainers": containers}]}
    with ZipFile(archive, "w") as output:
        output.writestr("Report/Layout", json.dumps(layout).encode("utf-16-le"))
        output.writestr("DataModel", b"recorded")
    pbix, hydration = import_pbix(archive, workspace_root=tmp_path)
    try:
        data = {
            name: Dataset.from_records(name, list(ds.rows))
            for name, ds in hydration.datasets.items()
        }
    finally:
        hydration.close()
    assert [list(row.values()) for row in data["Sales"].rows] == facts
    assert [list(row.values()) for row in data["Calendar"].rows] == calendar
    return pbix, import_powerbi(project), data, list(conditions)


@pytest.mark.parametrize("mode", ["python", "rust"])
def test_imported_calendar_snapshot_oracle(tmp_path, monkeypatch, mode):
    from datetime import date

    from apps.dataviz_service.runtime import relative_dates
    from core.compilers.powerbi.compiler import compile_powerbi_render_plan
    from core.compilers.render_plan import DataVIZRenderPlanCompiler, RenderPlan
    from core.contracts.interaction_ir import InteractionIR
    from core.contracts.presentation_ir import PresentationIR
    from core.contracts.semantic_ir import SemanticModel
    from core.rust_binary import workspace_binary

    monkeypatch.setenv("DATAVIZ_POWERBI_IR_COMPILER_MODE", mode)
    monkeypatch.setenv("DATAVIZ_POWERBI_COMPILER_MODE", mode)
    monkeypatch.setenv("DATAVIZ_RENDER_PLAN_MODE", mode)
    monkeypatch.setenv("DATAVIZ_RENDER_PLAN_BINARY", str(workspace_binary("dataviz-render-plan")))
    monkeypatch.setenv("DATAVIZ_CORE_CONTRACTS_ENGINE_MODE", mode)
    monkeypatch.setenv("DATAVIZ_QUERY_COMPILER_MODE", mode)
    monkeypatch.setenv(
        "DATAVIZ_QUERY_COMPILER_BINARY", str(workspace_binary("dataviz-query-compiler"))
    )
    monkeypatch.setenv(
        "DATAVIZ_RELATIONSHIP_BINARY", str(workspace_binary("dataviz-relationship-runtime"))
    )
    monkeypatch.setenv(
        "DATAVIZ_QUERY_RUNTIME_BINARY", str(workspace_binary("dataviz-query-runtime"))
    )
    pbix, pbir, data, names = _calendar_sources(tmp_path, monkeypatch)
    plans = []
    for source in (pbix, pbir):
        result = compile_powerbi_render_plan(source)
        semantic = SemanticModel.from_json(result.semantic_model.to_json())
        assert [edge.join_key_mode for edge in semantic.relationships] == ["date_part"]
        assert not semantic.filters
        interaction = InteractionIR.from_dict(result.interaction_ir.to_dict())
        presentation = PresentationIR.from_dict(result.presentation_ir.to_dict())
        rebuilt = DataVIZRenderPlanCompiler().compile(semantic, presentation, interaction)
        original = RenderPlan.from_dict(result.render_plan.body)
        durable = RenderPlan.from_dict(rebuilt.body)
        assert {v.name: v.query for v in durable.visuals} == {
            v.name: v.query for v in original.visuals
        }
        queries = {}
        for visual in durable.visuals:
            suffix = visual.name.split("::")[-1]
            key = suffix if source is pbix else names[int(suffix.split("-")[-1]) - 10]
            assert visual.query is not None and visual.query.from_datasource == "Sales"
            queries[key] = visual.query
        assert set(queries) == set(names)
        plans.append((semantic, queries))
    assert plans[0][1] == plans[1][1]
    semantic, queries = plans[0]
    assert {
        key: [(f.expression.entity, f.expression.name, f.op, f.values) for f in q.filters]
        for key, q in queries.items()
    } == {
        "total": [],
        "present": [("Calendar", "Day", "is_not_null", [])],
        "inclusive": [("Calendar", "Day", "relative_date", ["last", 2, "day", True])],
        "exclusive": [("Calendar", "Day", "relative_date", ["last", 2, "day", False])],
        "previous": [("Calendar", "Day", "relative_date", ["last", 1, "calendar_month", False])],
    }
    secured_model = replace(
        semantic,
        rls_intents=[
            RLSIntent("February", "Calendar", eq(ref("Calendar", "Period"), literal("02")))
        ],
    )
    duplicate = Dataset.from_records(
        "Calendar", [*data["Calendar"].rows, {"Day": "2024-02-29T12:00:00", "Period": "hidden"}]
    )

    def run(store, name):
        query = queries[name]
        rows = store.execute_query("tenant", "v1", query, principal=who("alice")).rows
        assert len(rows) == 1
        return rows[0][query.select[0].alias]

    for engine in ("python", "duckdb", "rust"):
        native = "rust" if engine == "rust" else "python"
        monkeypatch.setenv("DATAVIZ_RELATIONSHIP_MODE", native)
        monkeypatch.setenv("DATAVIZ_QUERY_RUNTIME_MODE", native)
        root = tmp_path / engine
        executor = DuckDBQueryExecutor(work_dir=root / "worker") if engine == "duckdb" else None

        def snapshot(label, model, records):
            store, _, _ = store_for(root / label, model, datasets=records)
            store._duckdb_executor = executor
            if executor:
                store._max_query_rows = 1
            return store

        monkeypatch.setattr(relative_dates, "utc_today", lambda: date(2024, 3, 1))
        store = snapshot("open", semantic, data)
        assert [run(store, name) for name in names] == [41, 17, 8, 5, 5]
        assert run(snapshot("secured", secured_model, data), "inclusive") == 3
        with pytest.raises(RuntimeMaterializationError, match="Duplicate lookup"):
            run(snapshot("duplicate", secured_model, {**data, "Calendar": duplicate}), "inclusive")
        monkeypatch.setattr(relative_dates, "utc_today", lambda: date(2024, 3, 2))
        assert run(store, "inclusive") == 12
        assert queries["inclusive"].filters[0].op == "relative_date"
