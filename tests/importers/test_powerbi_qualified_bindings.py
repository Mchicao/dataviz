import copy
import hashlib
import json
import os
from pathlib import Path

import pytest

from apps.dataviz_service.runtime.executor import QueryExecutor
from core.compilers.powerbi import compile_powerbi_render_plan
from core.compilers.render_plan import DataVIZRenderPlanCompiler, RenderPlan, resolve_entity_field
from core.contracts.dataset import Dataset
from core.contracts.interaction_ir import InteractionIR
from core.contracts.presentation_ir import PresentationIR
from core.contracts.semantic_ir import SemanticModel
from core.importers.powerbi.importer import import_powerbi_with_outcome
from core.importers.powerbi.rust_engine import BINARY_ENV, ENGINE_ENV, canonical_json


def _field(kind: str, entity: str, name: str) -> dict:
    return {kind: {"Expression": {"SourceRef": {"Entity": entity}}, "Property": name}}


def _quote(name: str) -> str:
    return "'" + name.replace("'", "''") + "'"


def _table(entity: str, region: str = "Region", amount: str = "Amount") -> str:
    return (
        f"table {_quote(entity)}\n"
        f"\tcolumn {_quote(region)}\n\t\tdataType: string\n\t\tsummarizeBy: none\n"
        f"\tcolumn {_quote(amount)}\n\t\tdataType: int64\n\t\tsummarizeBy: none\n"
    )


def _project(
    root: Path,
    owner: str = "East",
    region: str = "Region",
    amount: str = "Amount",
    *,
    extra: str = "",
    model: str = "",
    projected: dict | None = None,
    measure_owner: str | None = None,
    column_only: bool = False,
) -> tuple[Path, dict]:
    tables = root / "Retail.SemanticModel/definition/tables"
    tables.mkdir(parents=True)
    (root / "Retail.pbip").write_text('{"version":"1.0"}', encoding="utf-8")
    for index, entity in enumerate((owner, "West")):
        content = _table(entity, region, amount)
        content += "\t\tformatString: " + ("#,##0" if index == 0 else "$#,##0.00") + "\n"
        if entity == (measure_owner or owner):
            content += (
                f"\tmeasure Total = SUM({_quote(entity)}[{amount}])\n\t\tformatString: #,##0\n"
            )
        (tables / f"table{index}.tmdl").write_text(content, encoding="utf-8")
    if extra:
        (tables / "extra.tmdl").write_text(extra, encoding="utf-8")
    if model:
        (tables.parent / "model.tmdl").write_text(model, encoding="utf-8")
    category = projected if projected is not None else _field("Column", owner, region)
    value = (
        _field("Column", owner, amount)
        if column_only
        else _field("Measure", measure_owner or owner, "Total")
    )
    payload = {
        "name": "qualified",
        "visual": {
            "visualType": "tableEx" if column_only else "clusteredColumnChart",
            "query": {
                "queryState": {
                    "Category": {
                        "projections": [
                            {
                                "field": category,
                                "queryRef": "misleading.caption",
                                "nativeQueryRef": "do not normalize",
                                "displayName": "Caption only",
                            }
                        ]
                    },
                    "Y": {"projections": [{"field": value, "queryRef": "unrelated.reference"}]},
                },
                "sortDefinition": {"sort": [{"field": category, "direction": "Descending"}]},
            },
        },
    }
    visual = root / "Retail.Report/definition/pages/overview/visuals/qualified"
    visual.mkdir(parents=True)
    (visual / "visual.json").write_text(json.dumps(payload), encoding="utf-8")
    return root, payload


def _hashes(root: Path) -> dict[str, str]:
    return {
        path.relative_to(root).as_posix(): hashlib.sha256(path.read_bytes()).hexdigest()
        for path in root.rglob("*")
        if path.is_file()
    }


def _visual(document):
    pending = [document.root]
    while pending:
        node = pending.pop()
        if node.kind.value == "visual":
            return node
        pending.extend(node.children)
    raise AssertionError("missing visual")


def _plans(document):
    result = compile_powerbi_render_plan(document)
    model = SemanticModel.from_dict(json.loads(json.dumps(result.semantic_model.to_dict())))
    presentation = PresentationIR.from_dict(
        json.loads(json.dumps(result.presentation_ir.to_dict()))
    )
    interaction = InteractionIR.from_dict(json.loads(json.dumps(result.interaction_ir.to_dict())))
    durable = DataVIZRenderPlanCompiler(origin="power_bi").compile(model, presentation, interaction)
    return result, model, presentation, durable


@pytest.fixture(params=["python", "rust"])
def engine(request, monkeypatch: pytest.MonkeyPatch) -> str:
    mode = request.param
    if mode == "rust" and not os.environ.get(BINARY_ENV):
        pytest.skip("real Rust importer binary is not configured")
    monkeypatch.setenv(ENGINE_ENV, mode)
    monkeypatch.setenv("DATAVIZ_POWERBI_DAX_ENGINE", "python")
    return mode


@pytest.mark.parametrize(
    ("owner", "region"), [("East", "Region"), ("East.Side", "Geo.Region"), ("O'East", "'Region'")]
)
@pytest.mark.parametrize("column_only", [False, True])
def test_physical_owner_survives_direct_durable_query_and_sort(
    tmp_path: Path,
    engine: str,
    owner: str,
    region: str,
    column_only: bool,
) -> None:
    source, payload = _project(tmp_path / "retail", owner, region, column_only=column_only)
    before = _hashes(source)
    document, outcome = import_powerbi_with_outcome(source, workspace_root=tmp_path)
    assert (outcome.engine, outcome.status) == (engine, "selected")
    raw = _visual(document).raw_payload
    assert raw is not None and raw["visual"] == payload["visual"]
    result, model, presentation, durable = _plans(document)
    bindings = presentation.pages[0].visuals[0].bindings
    token = f"{owner}.{region}"
    assert (bindings[0].field_name, bindings[0].sort_order) == (token, "desc")
    assert resolve_entity_field(model, token) == (owner, region)
    assert bindings[1].format_string == "#,##0"
    datasets = {
        owner: Dataset.from_records(
            owner,
            [
                {region: "North", "Amount": 1},
                {region: "North", "Amount": 2},
                {region: "South", "Amount": 5},
            ],
        ),
        "West": Dataset.from_records(
            "West",
            [
                {region: "North", "Amount": 10},
                {region: "North", "Amount": 20},
                {region: "South", "Amount": 7},
            ],
        ),
    }
    for body in (result.render_plan.body, durable.body):
        query = RenderPlan.from_dict(body).visuals[0].query
        assert query is not None
        assert query.from_datasource == owner
        assert (query.select[0].expression.entity, query.select[0].expression.name) == (
            owner,
            region,
        )
        assert query.sort_by[0].expression == query.select[0].expression
        rows = QueryExecutor(model).execute(query, datasets[query.from_datasource]).rows
        if column_only:
            assert [(row[token], row[f"{owner}.Amount"]) for row in rows] == [
                ("South", 5),
                ("North", 1),
                ("North", 2),
            ]
        else:
            assert query.group_by == [query.select[0].expression]
            assert [(row[token], row["Total"]) for row in rows] == [("South", 5), ("North", 3)]
    assert _hashes(source) == before


_HIERARCHY_TABLE = (
    "table Other\n\tcolumn Region\n\t\tdataType: string\n\t\tsummarizeBy: none\n"
    "\thierarchy Geo\n"
    "\t\tlevel Area\n\t\t\tcolumn: Region\n"
    "\t\tlevel Ghost\n\t\t\tcolumn: Missing\n"
    "\t\tlevel Twice\n\t\t\tcolumn: Region\n"
    "\t\tlevel Twice\n\t\t\tcolumn: Region\n"
)


def _level(entity: str, hierarchy: str, level: str) -> dict:
    source = {"Expression": {"SourceRef": {"Entity": entity}}, "Hierarchy": hierarchy}
    return {"HierarchyLevel": {"Expression": {"Hierarchy": source}, "Level": level}}


COLLISIONS = {
    "qualified_bare": {"extra": "table Other\n\tcolumn 'East.Region'\n\t\tdataType: string\n"},
    "dotted_split": {
        "owner": "East.Side",
        "extra": "table East\n\tcolumn 'Side.Region'\n\t\tdataType: string\n",
    },
    "measure": {"extra": "table Other\n\tmeasure Region = SUM(East[Amount])\n"},
    "qualified_measure": {"extra": "table Other\n\tmeasure 'East.Region' = SUM(East[Amount])\n"},
    "parameter": {"model": 'model Retail\n\texpression Region = "x"\n'},
    "qualified_parameter": {"model": "model Retail\n\texpression 'East.Region' = \"x\"\n"},
    "implicit_sum": {
        "extra": "table Other\n\tcolumn Region\n\t\tdataType: int64\n\t\tsummarizeBy: sum\n"
    },
    "ambiguous_measure": {"extra": "table Other\n\tmeasure Total = SUM(East[Amount])\n"},
    "missing_owner": {
        "projected": {"Column": {"Expression": {"SourceRef": {}}, "Property": "Region"}}
    },
    "foreign_owner": {"projected": _field("Column", "Other", "Region")},
    "case_owner": {"projected": _field("Column", "east", "Region")},
    "case_column": {"projected": _field("Column", "East", "region")},
    "quoted_owner": {"projected": _field("Column", "'East'", "Region")},
    "alias_owner": {
        "projected": {
            "Column": {"Expression": {"SourceRef": {"Source": "e"}}, "Property": "Region"}
        }
    },
    "extended_owner": {
        "projected": {
            "Column": {
                "Expression": {"SourceRef": {"Entity": "East", "Schema": "x"}},
                "Property": "Region",
            }
        }
    },
    "unsupported_aggregation_function": {
        "projected": {
            "Aggregation": {"Expression": _field("Column", "East", "Amount"), "Function": 6}
        }
    },
    "non_numeric_sum": {
        "projected": {
            "Aggregation": {"Expression": _field("Column", "East", "Region"), "Function": 0}
        }
    },
    "aggregation_over_measure": {
        "projected": {"Aggregation": {"Expression": _field("Measure", "East", "Total"), "Function": 0}}
    },
    "aggregation_extra_key": {
        "projected": {
            "Aggregation": {
                "Expression": _field("Column", "East", "Amount"),
                "Function": 0,
                "Alias": "x",
            }
        }
    },
    "hierarchy_variation_source": {
        "projected": {
            "HierarchyLevel": {
                "Expression": {
                    "Hierarchy": {
                        "Expression": {
                            "PropertyVariationSource": {
                                "Expression": {"SourceRef": {"Entity": "Other"}},
                                "Name": "Variation",
                                "Property": "Region",
                            }
                        },
                        "Hierarchy": "Geo",
                    }
                },
                "Level": "Area",
            }
        },
        "extra": _HIERARCHY_TABLE,
    },
    "hierarchy_missing_level": {
        "projected": _level("Other", "Geo", "Missing"),
        "extra": _HIERARCHY_TABLE,
    },
    "hierarchy_unmapped_column": {
        "projected": _level("Other", "Geo", "Ghost"),
        "extra": _HIERARCHY_TABLE,
    },
    "hierarchy_duplicate_level": {
        "projected": _level("Other", "Geo", "Twice"),
        "extra": _HIERARCHY_TABLE,
    },
    "hierarchy_foreign_owner": {
        "projected": _level("East", "Geo", "Area"),
        "extra": _HIERARCHY_TABLE,
    },
    "aggregation_foreign_owner": {
        "projected": {
            "Aggregation": {"Expression": _field("Column", "Other", "Amount"), "Function": 0}
        }
    },
}


@pytest.mark.parametrize("name", sorted(COLLISIONS))
def test_unrepresentable_or_foreign_identity_fails_closed(
    tmp_path: Path, engine: str, name: str
) -> None:
    source, _ = _project(tmp_path / name, **copy.deepcopy(COLLISIONS[name]))
    with pytest.raises(ValueError, match="Unsupported PBIR projection"):
        import_powerbi_with_outcome(source, workspace_root=tmp_path)


def test_mixed_sources_never_guess_a_join(tmp_path: Path, engine: str) -> None:
    source, _ = _project(tmp_path / "mixed", measure_owner="West")
    document, _ = import_powerbi_with_outcome(source, workspace_root=tmp_path)
    result, _, _, durable = _plans(document)
    for body in (result.render_plan.body, durable.body):
        assert body["visuals"][0]["query"] is None
    assert any("cross-source joins are not inferred" in note for note in result.notes)


def test_second_physical_owner_is_not_the_first_matching_column(
    tmp_path: Path, engine: str
) -> None:
    source, _ = _project(
        tmp_path / "second", projected=_field("Column", "West", "Region"), measure_owner="West"
    )
    document, _ = import_powerbi_with_outcome(source, workspace_root=tmp_path)
    result, model, _, durable = _plans(document)
    dataset = Dataset.from_records(
        "West",
        [
            {"Region": "North", "Amount": 10},
            {"Region": "North", "Amount": 20},
            {"Region": "South", "Amount": 7},
        ],
    )
    for body in (result.render_plan.body, durable.body):
        query = RenderPlan.from_dict(body).visuals[0].query
        assert query is not None and query.from_datasource == "West"
        rows = QueryExecutor(model).execute(query, dataset).rows
        assert [(row["West.Region"], row["Total"]) for row in rows] == [("South", 7), ("North", 30)]


def test_compatible_group_ref_with_dotted_property_keeps_executable_guards(
    tmp_path: Path, engine: str
) -> None:
    target = _field("GroupRef", "East", "Group.Label")
    target["GroupRef"]["GroupedColumns"] = [_field("Column", "East", "Region")]
    source, payload = _project(tmp_path / "grouped", projected=target)
    tables = source / "Retail.SemanticModel/definition/tables"
    (tables / "table1.tmdl").write_text(
        _table("West", "OtherRegion", "OtherAmount"), encoding="utf-8"
    )
    with (tables / "table0.tmdl").open("a", encoding="utf-8") as stream:
        stream.write(
            '\tcolumn \'Group.Label\' = SWITCH(TRUE(), ISBLANK(East[Region]), "Missing", "Present")\n\t\tdataType: string\n\t\tsummarizeBy: none\n'
        )
    document, outcome = import_powerbi_with_outcome(source, workspace_root=tmp_path)
    assert outcome.engine == engine
    raw = _visual(document).raw_payload
    assert raw is not None and raw["visual"] == payload["visual"]
    result, model, presentation, durable = _plans(document)
    assert presentation.pages[0].visuals[0].bindings[0].field_name == "Group.Label"
    dataset = Dataset.from_records(
        "East",
        [
            {"Region": None, "Amount": 2},
            {"Region": "North", "Amount": 3},
            {"Region": None, "Amount": 5},
        ],
    )
    for body in (result.render_plan.body, durable.body):
        query = RenderPlan.from_dict(body).visuals[0].query
        assert query is not None
        rows = QueryExecutor(model).execute(query, dataset).rows
        assert [(row["Group.Label"], row["Total"]) for row in rows] == [
            ("Present", 3),
            ("Missing", 7),
        ]


def test_bare_name_equal_to_another_qualified_name_requires_its_own_owner(
    tmp_path: Path, engine: str
) -> None:
    source, payload = _project(
        tmp_path / "representable",
        projected=_field("Column", "Other", "East.Region"),
        extra="table Other\n\tcolumn 'East.Region'\n\t\tdataType: string\n",
    )
    del payload["visual"]["query"]["queryState"]["Y"]
    next(source.rglob("visual.json")).write_text(json.dumps(payload), encoding="utf-8")
    document, _ = import_powerbi_with_outcome(source, workspace_root=tmp_path)
    result, model, presentation, durable = _plans(document)
    assert presentation.pages[0].visuals[0].bindings[0].field_name == "Other.East.Region"
    for body in (result.render_plan.body, durable.body):
        query = RenderPlan.from_dict(body).visuals[0].query
        assert query is not None and query.from_datasource == "Other"
        dataset = Dataset.from_records("Other", [{"East.Region": "literal dotted column"}])
        assert QueryExecutor(model).execute(query, dataset).rows == (
            {"Other.East.Region": "literal dotted column"},
        )


def test_numeric_sort_and_format_keep_the_second_owner(tmp_path: Path, engine: str) -> None:
    source, payload = _project(
        tmp_path / "numeric", column_only=True, projected=_field("Column", "West", "Region")
    )
    query_payload = payload["visual"]["query"]
    selected = _field("Column", "West", "Amount")
    query_payload["queryState"]["Y"]["projections"][0]["field"] = selected
    query_payload["sortDefinition"]["sort"] = [{"field": selected, "direction": "Descending"}]
    next(source.rglob("visual.json")).write_text(json.dumps(payload), encoding="utf-8")
    document, _ = import_powerbi_with_outcome(source, workspace_root=tmp_path)
    result, model, presentation, durable = _plans(document)
    binding = presentation.pages[0].visuals[0].bindings[0]
    assert (binding.field_name, binding.sort_order, binding.format_string) == (
        "West.Amount",
        "desc",
        "$#,##0.00",
    )
    dataset = Dataset.from_records(
        "West",
        [
            {"Region": "North", "Amount": 10},
            {"Region": "North", "Amount": 20},
            {"Region": "South", "Amount": 7},
        ],
    )
    for body in (result.render_plan.body, durable.body):
        query = RenderPlan.from_dict(body).visuals[0].query
        assert query is not None and query.from_datasource == "West"
        assert (query.sort_by[0].expression.entity, query.sort_by[0].expression.name) == (
            "West",
            "Amount",
        )
        rows = QueryExecutor(model).execute(query, dataset).rows
        assert [(row["West.Region"], row["West.Amount"]) for row in rows] == [
            ("North", 20),
            ("North", 10),
            ("South", 7),
        ]


def test_aggregation_projection_executes_source_function_and_sort(
    tmp_path: Path, engine: str
) -> None:
    source, payload = _project(tmp_path / "aggregated", column_only=True)
    query_payload = payload["visual"]["query"]
    total = {"Aggregation": {"Expression": _field("Column", "East", "Amount"), "Function": 0}}
    count = {"Aggregation": {"Expression": _field("Column", "East", "Region"), "Function": 5}}
    projections = query_payload["queryState"]["Y"]["projections"]
    projections[:] = [
        {"field": total, "queryRef": "Sum(East.Amount)", "nativeQueryRef": "Sum of Amount"}
    ]
    query_payload["sortDefinition"]["sort"] = [{"field": total, "direction": "Descending"}]
    dataset = Dataset.from_records(
        "East",
        [
            {"Region": "North", "Amount": 1},
            {"Region": "North", "Amount": 2},
            {"Region": "South", "Amount": 5},
        ],
    )

    def compile_rows():
        next(source.rglob("visual.json")).write_text(json.dumps(payload), encoding="utf-8")
        document, _ = import_powerbi_with_outcome(source, workspace_root=tmp_path)
        raw = _visual(document).raw_payload
        assert raw is not None and raw["visual"] == payload["visual"]
        result, model, presentation, durable = _plans(document)
        rows = []
        for body in (result.render_plan.body, durable.body):
            query = RenderPlan.from_dict(body).visuals[0].query
            assert query is None or query.from_datasource == "East"
            rows.append(None if query is None else QueryExecutor(model).execute(query, dataset).rows)
        bindings = presentation.pages[0].visuals[0].bindings
        return [(b.field_name, b.aggregation, b.sort_order) for b in bindings], rows, result

    bindings, rows, _ = compile_rows()
    assert bindings == [("East.Amount", "sum", "desc"), ("East.Region", None, None)]
    for executed in rows:
        assert [(row["East.Region"], row["East.Amount"]) for row in executed] == [
            ("South", 5),
            ("North", 3),
        ]

    projections.append(
        {"field": count, "queryRef": "CountNonNull(East.Region)", "nativeQueryRef": "Rows"}
    )
    _, rows, _ = compile_rows()
    for executed in rows:
        assert [row["East.Region"] for row in executed] == ["South", "North"]
    del query_payload["sortDefinition"]
    bindings, rows, _ = compile_rows()
    assert bindings == [
        ("East.Region", None, None),
        ("East.Amount", "sum", None),
        ("East.Region", "count", None),
    ]
    for executed in rows:
        assert sorted(
            (row["East.Region"], row["East.Amount"], row["East.Region__count"]) for row in executed
        ) == [("North", 3, 2), ("South", 5, 1)]

    query_payload["sortDefinition"] = {
        "sort": [{"field": _field("Column", "East", "Region"), "direction": "Descending"}]
    }
    _, rows, result = compile_rows()
    assert rows == [None, None]
    assert any("unsupported PBIR sort" in note for note in result.notes)


def test_hierarchy_level_binds_the_declared_physical_column(tmp_path: Path, engine: str) -> None:
    level = _level("East", "Geography", "Area")
    source, payload = _project(tmp_path / "hierarchy", projected=level)
    with (source / "Retail.SemanticModel/definition/tables/table0.tmdl").open(
        "a", encoding="utf-8"
    ) as stream:
        stream.write("\thierarchy Geography\n\t\tlevel Area\n\t\t\tcolumn: Region\n")
    document, outcome = import_powerbi_with_outcome(source, workspace_root=tmp_path)
    assert outcome.engine == engine
    raw = _visual(document).raw_payload
    assert raw is not None and raw["visual"] == payload["visual"]
    result, model, presentation, durable = _plans(document)
    binding = presentation.pages[0].visuals[0].bindings[0]
    assert (binding.field_name, binding.aggregation, binding.sort_order) == (
        "East.Region",
        None,
        "desc",
    )
    dataset = Dataset.from_records(
        "East",
        [
            {"Region": "North", "Amount": 1},
            {"Region": "North", "Amount": 2},
            {"Region": "South", "Amount": 5},
        ],
    )
    for body in (result.render_plan.body, durable.body):
        query = RenderPlan.from_dict(body).visuals[0].query
        assert query is not None and query.from_datasource == "East"
        assert query.group_by == [query.select[0].expression]
        rows = QueryExecutor(model).execute(query, dataset).rows
        assert [(row["East.Region"], row["Total"]) for row in rows] == [("South", 5), ("North", 3)]


def test_canonical_ast_parity_and_legacy_fixture_hashes(
    tmp_path: Path,
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    if not os.environ.get(BINARY_ENV):
        pytest.skip("real Rust importer binary is not configured")
    source, _ = _project(tmp_path / "retail")
    aggregated, _ = _project(
        tmp_path / "aggregated",
        projected={"Aggregation": {"Expression": _field("Column", "East", "Amount"), "Function": 0}},
    )
    for root in (
        source,
        aggregated,
        Path("tests/fixtures/pbi_import/synthetic_sales"),
        Path("Demos/migration_showcase/powerbi"),
    ):
        before = _hashes(root)
        monkeypatch.setenv(ENGINE_ENV, "python")
        expected = canonical_json(import_powerbi_with_outcome(root)[0]).encode("utf-8")
        monkeypatch.setenv(ENGINE_ENV, "rust")
        actual, outcome = import_powerbi_with_outcome(root)
        assert outcome.engine == "rust"
        assert canonical_json(actual).encode("utf-8") == expected
        assert _hashes(root) == before
