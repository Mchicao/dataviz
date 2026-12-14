
from __future__ import annotations

import copy
import json
from dataclasses import asdict, dataclass
from graphlib import CycleError, TopologicalSorter
from typing import Literal, get_args

from core.contracts.semantic_ir import (
    Entity,
    Expression,
    Field,
    Filter,
    Grain,
    Metric,
    Parameter,
    Relationship,
    RLSIntent,
    SemanticModel,
    semantic_item_from_dict,
    walk_expression,
)

OpKind = Literal["add", "update", "remove"]
TargetKind = Literal["entity", "metric", "parameter", "filter", "relationship", "rls_intent"]

VALID_OP_KINDS: frozenset[str] = frozenset(get_args(OpKind))

VALID_TARGET_KINDS: frozenset[str] = frozenset(get_args(TargetKind))

_PAYLOAD_TYPE: dict[str, type] = {
    "entity": Entity,
    "metric": Metric,
    "parameter": Parameter,
    "filter": Filter,
    "relationship": Relationship,
    "rls_intent": RLSIntent,
}


def _clone_expression(expr: Expression) -> Expression:
    stack: list[tuple[Expression, bool]] = [(expr, False)]
    built: dict[int, Expression] = {}
    while stack:
        node, expanded = stack.pop()
        key = id(node)
        if key in built:
            continue
        if not expanded and node.children:
            stack.append((node, True))
            for child in reversed(node.children):
                stack.append((child, False))
            continue
        value = (
            node.value
            if node.value is None or isinstance(node.value, (bool, int, float, str))
            else copy.deepcopy(node.value)
        )
        children = tuple(built[id(child)] for child in node.children)
        built[key] = Expression(
            kind=node.kind,
            value=value,
            data_type=node.data_type,
            name=node.name,
            entity=node.entity,
            op=node.op,
            distinct=node.distinct,
            children=children,
        )
    return built[id(expr)]


def _clone_payload(item: object) -> object:
    if isinstance(item, Entity):
        grain = (
            Grain(fields=list(item.grain.fields), description=item.grain.description)
            if item.grain is not None
            else None
        )
        return Entity(
            name=item.name,
            fields=[
                Field(
                    name=field.name,
                    data_type=field.data_type,
                    is_key=field.is_key,
                    nullable=field.nullable,
                    hidden=field.hidden,
                    description=field.description,
                    source_column=field.source_column,
                    expression=(
                        _clone_expression(field.expression)
                        if field.expression is not None
                        else None
                    ),
                )
                for field in item.fields
            ],
            grain=grain,
            description=item.description,
            hidden=item.hidden,
        )
    if isinstance(item, Relationship):
        return Relationship(
            name=item.name,
            from_entity=item.from_entity,
            from_fields=list(item.from_fields),
            to_entity=item.to_entity,
            to_fields=list(item.to_fields),
            cardinality=item.cardinality,
            cross_filter=item.cross_filter,
            active=item.active,
            description=item.description,
            join_key_mode=item.join_key_mode,
        )
    if isinstance(item, Metric):
        return Metric(
            name=item.name,
            expression=_clone_expression(item.expression),
            entity=item.entity,
            data_type=item.data_type,
            format_string=item.format_string,
            description=item.description,
            hidden=item.hidden,
        )
    if isinstance(item, Parameter):
        return Parameter(
            name=item.name,
            data_type=item.data_type,
            is_set=item.is_set,
            default_value=copy.deepcopy(item.default_value),
            allowed_values=copy.deepcopy(item.allowed_values),
            expression=(
                _clone_expression(item.expression) if item.expression is not None else None
            ),
            description=item.description,
        )
    if isinstance(item, Filter):
        return Filter(
            name=item.name,
            target=_clone_expression(item.target),
            operator=item.operator,
            values=copy.deepcopy(item.values),
            applies_to=list(item.applies_to),
            description=item.description,
            viewer_hidden=item.viewer_hidden,
            viewer_locked=item.viewer_locked,
        )
    if isinstance(item, RLSIntent):
        return RLSIntent(
            name=item.name,
            entity=item.entity,
            expression=_clone_expression(item.expression),
            roles=list(item.roles),
            description=item.description,
        )
    return copy.deepcopy(item)


def _clone_model(model: SemanticModel) -> SemanticModel:
    return SemanticModel(
        schema_version=model.schema_version,
        name=model.name,
        description=model.description,
        entities=[_clone_payload(item) for item in model.entities],
        relationships=[_clone_payload(item) for item in model.relationships],
        metrics=[_clone_payload(item) for item in model.metrics],
        parameters=[_clone_payload(item) for item in model.parameters],
        filters=[_clone_payload(item) for item in model.filters],
        rls_intents=[_clone_payload(item) for item in model.rls_intents],
    )


def _names(model: SemanticModel, target: str) -> set[str]:
    if target == "entity":
        return {e.name for e in model.entities}
    if target == "metric":
        return {m.name for m in model.metrics}
    if target == "parameter":
        return {p.name for p in model.parameters}
    if target == "filter":
        return {f.name for f in model.filters}
    if target == "relationship":
        return {r.name for r in model.relationships}
    return {r.name for r in model.rls_intents}


def _opaque_dax_body(payload: object | None) -> str | None:
    if isinstance(payload, (Metric, Field)) and payload.expression is not None and payload.expression.kind == "opaque":
        value = payload.expression.value
        return value if isinstance(value, str) else None
    return None


def _guard_opaque_authoring(op: Operation, section: dict[str, object]) -> None:
    if isinstance(op.payload, Entity) and op.kind != "remove":
        current_entity = section.get(op.name)
        current_fields = (
            {field.name: field for field in current_entity.fields}
            if isinstance(current_entity, Entity) else {}
        )
        for field in op.payload.fields:
            proposed = _opaque_dax_body(field)
            if proposed is not None and proposed != _opaque_dax_body(current_fields.get(field.name)):
                raise ValueError("authoring cannot introduce or modify opaque DAX field bodies")
    if op.target != "metric" or op.kind == "remove":
        return
    proposed = _opaque_dax_body(op.payload)
    if proposed is None:
        return
    if op.kind == "add":
        raise ValueError("authoring cannot introduce opaque DAX metrics")
    current = _opaque_dax_body(section.get(op.name))
    if current != proposed:
        raise ValueError("authoring cannot introduce or modify opaque DAX bodies")


def _section(model: SemanticModel, target: str) -> list[tuple[str, object]]:
    if target == "entity":
        return [(e.name, e) for e in model.entities]
    if target == "metric":
        return [(m.name, m) for m in model.metrics]
    if target == "parameter":
        return [(p.name, p) for p in model.parameters]
    if target == "filter":
        return [(f.name, f) for f in model.filters]
    if target == "relationship":
        return [(r.name, r) for r in model.relationships]
    return [(r.name, r) for r in model.rls_intents]


@dataclass(frozen=True)
class Operation:

    kind: OpKind
    target: TargetKind
    name: str
    payload: object | None = None

    def __post_init__(self) -> None:
        if self.kind not in VALID_OP_KINDS:
            raise ValueError(
                f"op kind not allowed: {self.kind!r}; allowlist={sorted(VALID_OP_KINDS)}"
            )
        if self.target not in VALID_TARGET_KINDS:
            raise ValueError(
                f"op target not allowed: {self.target!r}; allowlist={sorted(VALID_TARGET_KINDS)}"
            )
        if not isinstance(self.name, str) or not self.name:
            raise ValueError("op.name must be a non-empty string")
        if self.kind == "remove":
            if self.payload is not None:
                raise ValueError("remove ops must not carry a payload")
        else:
            if self.payload is None:
                raise ValueError(f"{self.kind} ops require a payload")
            expected = _PAYLOAD_TYPE[self.target]
            if not isinstance(self.payload, expected):
                raise TypeError(
                    f"{self.target} {self.kind} payload must be {expected.__name__}, "
                    f"got {type(self.payload).__name__}"
                )
            if self.payload.name != self.name:
                raise ValueError(
                    f"payload.name {self.payload.name!r} must equal op.name {self.name!r}"
                )
            object.__setattr__(self, "payload", _clone_payload(self.payload))

    def validate(self, model: SemanticModel) -> None:
        existing = _names(model, self.target)
        if self.kind == "add" and self.name in existing:
            raise ValueError(f"cannot add {self.target} {self.name!r}: already exists")
        if self.kind in {"update", "remove"} and self.name not in existing:
            raise ValueError(f"cannot {self.kind} {self.target} {self.name!r}: not found")

    def to_dict(self) -> dict[str, object]:
        payload = self.payload
        return {
            "kind": self.kind,
            "target": self.target,
            "name": self.name,
            "payload": None if payload is None else _payload_to_dict(payload),
        }

    @classmethod
    def from_dict(cls, data: dict[str, object]) -> Operation:
        if not isinstance(data, dict):
            raise TypeError("authoring operation must be an object")
        unknown = set(data) - {"kind", "target", "name", "payload"}
        if unknown:
            raise ValueError(f"unknown semantic operation field(s): {sorted(unknown)}")
        kind = data.get("kind")
        target = data.get("target")
        name = data.get("name")
        if not isinstance(kind, str) or not isinstance(target, str) or not isinstance(name, str):
            raise TypeError("semantic operation kind, target and name must be strings")
        raw_payload = data.get("payload")
        if kind == "remove":
            if raw_payload is not None:
                raise ValueError("remove ops must not carry a payload")
            payload = None
        else:
            if not isinstance(raw_payload, dict):
                raise TypeError(f"{kind or 'authoring'} ops require an object payload")
            payload = semantic_item_from_dict(target, raw_payload)
        return cls(kind, target, name, payload)


def _payload_to_dict(payload: object) -> dict[str, object]:
    if type(payload) not in {Entity, Relationship, Metric, Parameter, Filter, RLSIntent}:
        raise TypeError(f"unsupported semantic authoring payload: {type(payload).__name__}")
    return json.loads(json.dumps(asdict(payload), ensure_ascii=False))


def add_entity(entity: Entity) -> Operation:
    return Operation("add", "entity", entity.name, entity)


def add_metric(metric: Metric) -> Operation:
    return Operation("add", "metric", metric.name, metric)


def add_parameter(parameter: Parameter) -> Operation:
    return Operation("add", "parameter", parameter.name, parameter)


def add_filter(filter_: Filter) -> Operation:
    return Operation("add", "filter", filter_.name, filter_)


def add_relationship(relationship: Relationship) -> Operation:
    return Operation("add", "relationship", relationship.name, relationship)


def add_rls_intent(rls: RLSIntent) -> Operation:
    return Operation("add", "rls_intent", rls.name, rls)


def update_entity(entity: Entity) -> Operation:
    return Operation("update", "entity", entity.name, entity)


def update_metric(metric: Metric) -> Operation:
    return Operation("update", "metric", metric.name, metric)


def update_parameter(parameter: Parameter) -> Operation:
    return Operation("update", "parameter", parameter.name, parameter)


def update_filter(filter_: Filter) -> Operation:
    return Operation("update", "filter", filter_.name, filter_)


def update_relationship(relationship: Relationship) -> Operation:
    return Operation("update", "relationship", relationship.name, relationship)


def update_rls_intent(rls: RLSIntent) -> Operation:
    return Operation("update", "rls_intent", rls.name, rls)


def remove_entity(name: str) -> Operation:
    return Operation("remove", "entity", name, None)


def remove_metric(name: str) -> Operation:
    return Operation("remove", "metric", name, None)


def remove_parameter(name: str) -> Operation:
    return Operation("remove", "parameter", name, None)


def remove_filter(name: str) -> Operation:
    return Operation("remove", "filter", name, None)


def remove_relationship(name: str) -> Operation:
    return Operation("remove", "relationship", name, None)


def remove_rls_intent(name: str) -> Operation:
    return Operation("remove", "rls_intent", name, None)


def _check_new_expression_cycles(before: SemanticModel, after: SemanticModel) -> None:
    def definitions(model: SemanticModel) -> dict[tuple[str, str, str], tuple[Expression, str]]:
        result = {("field", entity.name, field.name): (field.expression, entity.name)
                  for entity in model.entities for field in entity.fields if field.expression is not None}
        result.update({("metric", "", metric.name): (metric.expression, metric.entity or "")
                       for metric in model.metrics})
        return result

    old, current = definitions(before), definitions(after)
    pending = [key for key, value in current.items() if old.get(key) != value]
    if not pending:
        return
    by_name: dict[str, set[tuple[str, str, str]]] = {}
    for key in current:
        if key[0] == "field":
            by_name.setdefault(key[2], set()).add(key)
    graph: dict[tuple[str, str, str], set[tuple[str, str, str]]] = {}
    while pending:
        key = pending.pop()
        if key in graph:
            continue
        expression, owner = current[key]
        dependencies = set()
        for node in walk_expression(expression):
            if node.kind == "measure_ref":
                dependencies.add(("metric", "", node.name))
            elif node.kind in {"field_ref", "lookup_map", "set_membership"}:
                name = node.entity if node.kind == "set_membership" else node.name
                entity = node.entity if node.kind == "field_ref" and node.entity else owner
                if entity:
                    dependencies.add(("field", entity, name))
                else:
                    dependencies.update(by_name.get(name, ()))
        graph[key] = dependencies.intersection(current)
        pending.extend(graph[key])
    try:
        TopologicalSorter(graph).prepare()
    except CycleError as exc:
        raise ValueError(f"Cyclic expression dependency: {exc.args[1]!r}") from exc


def materialize(model: SemanticModel, ops: list[Operation]) -> SemanticModel:
    from core.authoring import rust_engine

    return rust_engine.dispatch(
        "materialize",
        lambda: _materialize_python(model, ops),
        lambda: _clone_model(rust_engine.materialize(model, ops)),
        rust_engine.model_fingerprint,
        rust_engine.item_count(ops),
    )


def _materialize_python(model: SemanticModel, ops: list[Operation]) -> SemanticModel:
    working: dict[str, dict[str, object]] = {
        target: {name: _clone_payload(item) for name, item in _section(model, target)}
        for target in VALID_TARGET_KINDS
    }
    for op in ops:
        section = working[op.target]
        if op.kind == "add":
            if op.name in section:
                raise ValueError(f"cannot add {op.target} {op.name!r}: already exists")
            _guard_opaque_authoring(op, section)
            section[op.name] = _clone_payload(op.payload)
        elif op.kind == "update":
            if op.name not in section:
                raise ValueError(f"cannot update {op.target} {op.name!r}: not found")
            _guard_opaque_authoring(op, section)
            section[op.name] = _clone_payload(op.payload)
        else:
            if op.name not in section:
                raise ValueError(f"cannot remove {op.target} {op.name!r}: not found")
            del section[op.name]

    result = SemanticModel(
        schema_version=model.schema_version,
        name=model.name,
        description=model.description,
        entities=list(working["entity"].values()),
        relationships=list(working["relationship"].values()),
        metrics=list(working["metric"].values()),
        parameters=list(working["parameter"].values()),
        filters=list(working["filter"].values()),
        rls_intents=list(working["rls_intent"].values()),
    )
    _check_new_expression_cycles(model, result)
    return result

__all__ = [
    "OpKind",
    "Operation",
    "TargetKind",
    "VALID_OP_KINDS",
    "VALID_TARGET_KINDS",
    "add_entity",
    "add_filter",
    "add_metric",
    "add_parameter",
    "add_relationship",
    "add_rls_intent",
    "materialize",
    "remove_entity",
    "remove_filter",
    "remove_metric",
    "remove_parameter",
    "remove_relationship",
    "remove_rls_intent",
    "update_entity",
    "update_filter",
    "update_metric",
    "update_parameter",
    "update_relationship",
    "update_rls_intent",
]
