from __future__ import annotations

import json
import os
import shutil
from dataclasses import replace
from pathlib import Path

import pytest

from core.authoring import rust_engine
from core.authoring.diff import diff, preview
from core.authoring.operations import Operation, materialize
from core.authoring.rust_engine import SemanticAuthoringEngineError, SemanticAuthoringRejected
from core.authoring.versioning import apply_ops, init_document
from core.contracts.semantic_ir import (
    MODEL_SCHEMA_VERSION,
    DataType,
    Entity,
    Expression,
    Field,
    Metric,
    Parameter,
    SemanticModel,
    build_contract_fixture,
)
from core.rust_binary import workspace_binary

ROOT = Path(__file__).resolve().parents[2]
EXE = ".exe" if os.name == "nt" else ""


@pytest.fixture(scope="module")
def native_binary() -> Path:
    configured = os.environ.get("DATAVIZ_TEST_SEMANTIC_AUTHORING_BINARY")
    path = Path(configured) if configured else workspace_binary("dataviz-semantic-authoring")
    if not path.is_file():
        pytest.skip("Build rust/semantic-authoring and set DATAVIZ_TEST_SEMANTIC_AUTHORING_BINARY.")
    return path.resolve()


@pytest.fixture(scope="module")
def fixture_binary(native_binary) -> Path:
    path = native_binary.parent / "examples" / f"authoring_fixture{EXE}"
    if not path.is_file():
        pytest.skip("Build rust/semantic-authoring with --all-targets to exercise native failure modes.")
    return path


@pytest.fixture()
def configure(monkeypatch):
    def use(mode: str, binary: Path | str | None) -> None:
        monkeypatch.setenv(rust_engine.MODE_ENV, mode)
        if binary is None:
            monkeypatch.delenv(rust_engine.BINARY_ENV, raising=False)
        else:
            monkeypatch.setenv(rust_engine.BINARY_ENV, str(binary))

    return use


@pytest.fixture()
def engine(configure, native_binary):
    def use(mode: str, binary: Path | str | None = native_binary) -> None:
        configure(mode, binary)

    return use


def fixture_as(fixture_binary: Path, tmp_path: Path, behavior: str) -> Path:
    target = tmp_path / f"{behavior}{EXE}"
    shutil.copy2(fixture_binary, target)
    return target


def ref(entity: str, name: str) -> Expression:
    return Expression(kind="field_ref", entity=entity, name=name)


def base_model() -> SemanticModel:
    return SemanticModel.from_dict(build_contract_fixture())


def small_model(fields=(), metrics=(), parameters=()) -> SemanticModel:
    return SemanticModel(
        schema_version=MODEL_SCHEMA_VERSION, name="synthetic",
        entities=[Entity("sales", [Field("raw"), *fields]), Entity("returns", [Field("raw"), Field("v")])],
        metrics=list(metrics), parameters=list(parameters),
    )


def outcome(call):
    try:
        return "ok", call()
    except SemanticAuthoringEngineError:
        raise
    except ValueError as exc:
        return "error", str(exc)


def both(engine, call):
    engine("python")
    oracle = outcome(call)
    engine("rust")
    native = outcome(call)
    return oracle, native


def assert_same(oracle, native) -> None:
    assert oracle[0] == native[0], (oracle, native)
    if oracle[0] == "error" and oracle[1].startswith("Cyclic expression dependency"):
        assert native[1].startswith("Cyclic expression dependency")
    elif oracle[0] == "error":
        assert native[1] == oracle[1]
    else:
        assert native[1] == oracle[1]


def change_keys(semantic_diff):
    return [(c.target, c.name, c.kind, c.before, c.after) for c in semantic_diff.changes]


@pytest.mark.parametrize("value,claim", [
    (2, []),
    (True, []),
    (1, [{"target": "metric", "name": "M", "kind": "changed"}]),
    (1.0, [{"target": "metric", "name": "M", "kind": "changed"}]),
])
def test_native_diff_cannot_omit_or_invent_changed_items(engine, monkeypatch, value, claim):
    engine("rust")
    before = small_model(metrics=[Metric("M", Expression("literal", value=1))])
    after = replace(before, metrics=[Metric("M", Expression("literal", value=value))])
    response = json.dumps({"protocol": rust_engine.PROTOCOL, "status": "ok", "changes": claim}).encode()
    monkeypatch.setattr(rust_engine, "_invoke", lambda *_: response)
    with pytest.raises(SemanticAuthoringEngineError, match="unverified_response"):
        diff(before, after)


def domain_cases() -> list[tuple[str, SemanticModel, list[Operation]]]:
    model = base_model()
    entity = model.entities[0]
    metric = model.metrics[0]
    return [
        (f"remove-entity-{entity.name}", model, [Operation("remove", "entity", entity.name)]),
        (f"update-metric-{metric.name}", model, [Operation("update", "metric", metric.name, replace(metric, description="authored"))]),
        (f"add-metric-{metric.name}", model, [Operation("add", "metric", f"{metric.name} copy", replace(metric, name=f"{metric.name} copy"))]),
        (f"duplicate-metric-{metric.name}", model, [Operation("add", "metric", metric.name, metric)]),
        ("missing", model, [Operation("update", "metric", "Nope", Metric("Nope", ref("Sales", "OrderID")))]),
        ("remove-readd", model, [Operation("remove", "entity", entity.name), Operation("add", "entity", entity.name, entity)]),
    ]


def cycle_cases() -> list[tuple[str, SemanticModel, list[Operation]]]:
    cyclic_pair = [Field("A", expression=ref("sales", "B")), Field("B", expression=ref("sales", "A"))]
    legacy = small_model(cyclic_pair)
    cross = Entity("returns", [Field("raw"), Field("v", expression=ref("sales", "v"))])
    return [
        ("self", small_model(), [Operation("update", "entity", "sales", Entity("sales", [Field("raw"), Field("A", expression=ref("sales", "A"))]))]),
        ("cross-entity-same-name", small_model([Field("v", expression=ref("returns", "v"))]),
         [Operation("update", "entity", "returns", cross)]),
        ("legacy-untouched", legacy, [Operation("add", "metric", "T", Metric("T", ref("sales", "raw")))]),
        ("set-membership", small_model(parameters=[Parameter("S", DataType.STRING, is_set=True, default_value=("x",))]),
         [Operation("update", "entity", "sales", Entity("sales", [Field("raw"), Field(
             "flag", expression=Expression(kind="set_membership", name="S", entity="flag", value=("x",)))]))]),
    ]


@pytest.mark.parametrize("label,model,ops", [*domain_cases(), *cycle_cases()],
                         ids=lambda value: value if isinstance(value, str) else "")
def test_native_materialize_preview_and_diff_match_python_oracle(engine, label, model, ops):
    before = model.to_dict()
    assert_same(*both(engine, lambda: materialize(model, ops)))
    oracle, native = both(engine, lambda: preview(model, ops))
    assert oracle[0] == native[0]
    if oracle[0] == "ok":
        assert change_keys(native[1]) == change_keys(oracle[1])
        engine("python")
        after = materialize(model, ops)
        assert_same(*both(engine, lambda: change_keys(diff(model, after))))
        assert_same(*both(engine, lambda: change_keys(diff(after, model))))
    assert model.to_dict() == before


PUBLIC_CORPUS = (
    "tableau-hierarchy-navigator-dimensional-flat-v2018-2-d5a4f78160",
)


def corpus_models() -> list[Path]:
    root = ROOT / "output/dataviz_demo/corpus"
    return [path for name in PUBLIC_CORPUS if (path := root / name / "query_context.json").is_file()]


@pytest.mark.parametrize("path", corpus_models(), ids=lambda path: path.parent.name[:40])
def test_public_demo_corpus_round_trips_identically(engine, path):
    model = SemanticModel.from_dict(json.loads(path.read_text(encoding="utf-8"))["semantic_model"])
    ops = [Operation("update", "metric", metric.name, replace(metric, description="authored"))
           for metric in model.metrics]
    ops += [Operation("update", "entity", entity.name, entity) for entity in model.entities]
    oracle, native = both(engine, lambda: preview(model, ops))
    assert oracle[0] == native[0] == "ok"
    assert change_keys(native[1]) == change_keys(oracle[1])
    assert_same(*both(engine, lambda: materialize(model, ops).to_dict()))


def test_bool_and_number_literal_change_is_visible_natively_but_not_in_python(engine):
    one = small_model(metrics=[Metric("M", Expression(kind="literal", value=1))])
    flag = small_model(metrics=[Metric("M", Expression(kind="literal", value=True))])
    engine("python")
    assert diff(one, flag).is_empty
    engine("rust")
    assert [(c.target, c.name, c.kind) for c in diff(one, flag).changes] == [("metric", "M", "changed")]
    float_one = small_model(metrics=[Metric("M", Expression(kind="literal", value=1.0))])
    assert diff(one, float_one).is_empty


def test_native_path_preserves_large_integers_and_bools(engine):
    big = 2**70 + 1
    ops = [Operation("add", "metric", "Big", Metric("Big", Expression(kind="literal", value=big))),
           Operation("add", "metric", "Flag", Metric("Flag", Expression(kind="literal", value=True)))]
    engine("rust")
    result = materialize(small_model(), ops)
    values = [metric.expression.value for metric in result.metrics]
    assert values == [big, True]
    assert [type(value) for value in values] == [int, bool]


def test_rejected_batch_leaves_source_and_document_head_unchanged(engine):
    model = small_model()
    snapshot = model.to_dict()
    document = init_document(model, doc_id="doc")
    ops = [Operation("add", "metric", "Ok", Metric("Ok", ref("sales", "raw"))),
           Operation("add", "metric", "Ok", Metric("Ok", ref("sales", "raw")))]
    engine("rust")
    with pytest.raises(SemanticAuthoringRejected, match="already exists") as rejected:
        apply_ops(document, ops)
    assert rejected.value.code == "duplicate_identity"
    assert isinstance(rejected.value, ValueError)
    assert document.head.number == 1 and len(document.versions) == 1
    assert model.to_dict() == snapshot


def test_opaque_bodies_are_preserved_and_injection_is_blocked_natively(engine):
    legacy = Metric("Legacy", Expression(kind="opaque", name="dax", value="SUM('sales'[raw])"))
    model = small_model(metrics=[legacy])
    engine("rust")
    kept = materialize(model, [Operation("update", "metric", "Legacy", replace(legacy, description="kept"))])
    assert kept.metrics[0].expression == legacy.expression
    for ops in (
        [Operation("add", "metric", "New", replace(legacy, name="New"))],
        [Operation("update", "metric", "Legacy", Metric("Legacy", Expression(kind="opaque", name="dax", value="1")))],
        [Operation("update", "entity", "sales", Entity("sales", [Field("raw", expression=Expression(
            kind="opaque", name="dax", value="1"))]))],
    ):
        with pytest.raises(SemanticAuthoringRejected) as rejected:
            materialize(model, ops)
        assert rejected.value.code == "opaque_guard"


def nested_negation(levels: int) -> Expression:
    nested = ref("sales", "raw")
    for _ in range(levels):
        nested = Expression(kind="unary", op="neg", children=(nested,))
    return nested


def test_native_accepts_expressions_near_the_depth_budget(engine):
    ops = [Operation("add", "metric", "Deep", Metric("Deep", nested_negation(120)))]
    assert_same(*both(engine, lambda: materialize(small_model(), ops)))


def test_native_budgets_fail_closed_as_engine_errors(engine):
    nested = nested_negation(200)
    engine("rust")
    with pytest.raises(SemanticAuthoringEngineError) as deep:
        materialize(small_model(), [Operation("add", "metric", "Deep", Metric("Deep", nested))])
    assert deep.value.code == "depth" and not isinstance(deep.value, ValueError)
    with pytest.raises(SemanticAuthoringEngineError) as many:
        materialize(small_model(), [Operation("remove", "metric", f"m{i}") for i in range(4097)])
    assert many.value.code == "operations"


@pytest.mark.parametrize("behavior,code", [
    ("stale", "unverified_response"),
    ("inject", "unverified_response"),
    ("garbage", "invalid_response"),
    ("exit", "exit_status"),
])
def test_untrusted_native_responses_fail_closed(engine, fixture_binary, tmp_path, behavior, code):
    engine("rust", fixture_as(fixture_binary, tmp_path, behavior))
    ops = [Operation("add", "metric", "T", Metric("T", ref("sales", "raw")))]
    for call in (lambda: materialize(small_model(), ops), lambda: preview(small_model(), ops)):
        with pytest.raises(SemanticAuthoringEngineError) as failure:
            call()
        assert failure.value.code == code


def test_native_resource_limits_kill_the_child(engine, fixture_binary, tmp_path, monkeypatch):
    engine("rust", fixture_as(fixture_binary, tmp_path, "sleep"))
    monkeypatch.setattr(rust_engine, "TIMEOUT_SECONDS", 0.3)
    with pytest.raises(SemanticAuthoringEngineError) as slow:
        materialize(small_model(), [])
    assert slow.value.code == "timeout"
    engine("rust", fixture_as(fixture_binary, tmp_path, "oversize"))
    monkeypatch.setattr(rust_engine, "MAX_OUTPUT_BYTES", 1024)
    with pytest.raises(SemanticAuthoringEngineError) as large:
        materialize(small_model(), [])
    assert large.value.code == "output_limit"
    monkeypatch.setattr(rust_engine, "MAX_INPUT_BYTES", 16)
    with pytest.raises(SemanticAuthoringEngineError) as request:
        materialize(small_model(), [])
    assert request.value.code == "input_limit"


@pytest.mark.parametrize("mode,binary,code", [
    ("turbo", None, "invalid_mode"),
    ("rust", None, "binary_not_configured"),
    ("rust", "relative/engine.exe", "binary_path_not_absolute"),
    ("rust", "MISSING", "binary_missing"),
])
def test_misconfigured_native_mode_never_falls_back_to_python(configure, tmp_path, mode, binary, code):
    configure(mode, tmp_path / f"missing{EXE}" if binary == "MISSING" else binary)
    with pytest.raises(SemanticAuthoringEngineError) as failure:
        materialize(small_model(), [])
    assert failure.value.code == code
    assert not isinstance(failure.value, ValueError)
