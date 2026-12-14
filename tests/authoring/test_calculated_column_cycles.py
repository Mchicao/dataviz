
import pytest

from apps.dataviz_service.runtime.errors import UnknownFieldError
from apps.dataviz_service.runtime.executor import QueryExecutor
from core.authoring.operations import add_metric, materialize, update_entity
from core.contracts.dataset import Dataset
from core.contracts.query_ast import QuerySpec, SelectItem
from core.contracts.semantic_ir import (
    MODEL_SCHEMA_VERSION,
    Entity,
    Expression,
    Field,
    Metric,
    SemanticModel,
)


def ref(name):
    return Expression(kind="field_ref", entity="sales", name=name)


def model(fields, metrics=()):
    return SemanticModel(schema_version=MODEL_SCHEMA_VERSION, name="cycles",
                         entities=[Entity("sales", [Field("Raw"), *fields])], metrics=list(metrics))


@pytest.mark.parametrize("fields,metrics", [
    ([Field("A", expression=ref("A"))], []),
    ([Field("A", expression=ref("B")), Field("B", expression=ref("A"))], []),
    ([Field("A", expression=Expression(kind="measure_ref", name="M"))], [Metric("M", ref("A"))]),
    ([Field("A", expression=Expression(kind="lookup_map", name="A", value={"x": "y"}))], []),
    ([], [Metric("M", Expression(kind="measure_ref", name="N")), Metric("N", Expression(kind="measure_ref", name="M"))]),
])
def test_authoring_rejects_new_expression_cycles_atomically(fields, metrics):
    base = model([])
    before = base.to_dict()
    operations = [update_entity(Entity("sales", [Field("Raw"), *fields])), *(add_metric(m) for m in metrics)]
    with pytest.raises(ValueError, match="[Cc]yclic"):
        materialize(base, operations)
    assert base.to_dict() == before


@pytest.mark.parametrize("kind", ["field", "mixed", "metric"])
def test_legacy_cycles_fail_closed_and_executor_recovers(kind):
    fields = [Field("A", expression=ref("A"))]
    metrics = []
    expression = ref("A")
    if kind in {"mixed", "metric"}:
        expression = Expression(kind="measure_ref", name="M")
        metrics = [Metric("M", ref("A"))] if kind == "mixed" else [Metric("M", expression)]
        fields = [Field("A", expression=expression)] if kind == "mixed" else []
    executor = QueryExecutor(model(fields, metrics))
    data = Dataset.from_records("sales", [{"Raw": 3}])
    with pytest.raises(UnknownFieldError, match="[Cc]yclic"):
        executor.execute(QuerySpec("sales", select=[SelectItem(expression)]), data)
    assert executor.execute(QuerySpec("sales", select=[SelectItem(ref("Raw"))]), data).rows == ({"Raw": 3},)


def test_unchanged_legacy_cycle_can_be_preserved_and_repaired():
    base = model([Field("A", expression=ref("A"))])
    preserved = materialize(base, [update_entity(Entity("sales", [*base.entities[0].fields, Field("Extra", expression=ref("Raw"))]))])
    assert preserved.entities[0].fields[1] == base.entities[0].fields[1]
    repaired = materialize(base, [update_entity(Entity("sales", [Field("Raw"), Field("A", expression=ref("Raw"))]))])
    assert QueryExecutor(repaired).execute(QuerySpec("sales", select=[SelectItem(ref("A"))]),
                                           Dataset.from_records("sales", [{"Raw": 3}])).rows == ({"A": 3},)


def test_acyclic_shared_dependencies_are_valid():
    base = model([Field("A", expression=ref("Raw")), Field("B", expression=ref("A"))])
    edited = Entity("sales", [*base.entities[0].fields, Field("C", expression=Expression(
        kind="binary", op="add", children=[ref("A"), ref("B")]))])
    result = materialize(base, [update_entity(edited)])
    assert QueryExecutor(result).execute(QuerySpec("sales", select=[SelectItem(ref("C"))]),
                                        Dataset.from_records("sales", [{"Raw": 3}])).rows == ({"C": 6},)


def test_dependency_graph_keeps_same_named_fields_in_different_entities_distinct():
    base = SemanticModel(schema_version=MODEL_SCHEMA_VERSION, name="qualified",
                         entities=[Entity("sales", [Field("Raw")]), Entity("other", [Field("Raw")])])
    result = materialize(base, [
        update_entity(Entity("sales", [Field("Raw"), Field("A", expression=Expression(kind="field_ref", entity="other", name="A"))])),
        update_entity(Entity("other", [Field("Raw"), Field("A", expression=Expression(kind="field_ref", entity="other", name="Raw"))])),
    ])
    assert len(result.entities[0].fields) == len(result.entities[1].fields) == 2


def test_legacy_physical_value_cannot_hide_a_cyclic_calculated_field():
    executor = QueryExecutor(model([Field("A", expression=ref("A"))]))
    dataset = Dataset.from_records("sales", [{"A": 7, "Raw": 3}])
    with pytest.raises(UnknownFieldError, match="[Cc]yclic"):
        executor.execute(QuerySpec("sales", select=[SelectItem(ref("A"))]), dataset)
    assert executor.execute(QuerySpec("sales", select=[SelectItem(ref("Raw"))]), dataset).rows == ({"Raw": 3},)
