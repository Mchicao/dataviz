
from __future__ import annotations

from collections.abc import Callable, Mapping
from dataclasses import dataclass, field, replace
from typing import Any, Literal

from apps.dataviz_service.runtime.errors import (
    RuntimeMaterializationError,
    SemanticRLSUnavailableError,
    UnknownFieldError,
)
from apps.dataviz_service.runtime.executor import QueryExecutor
from apps.dataviz_service.runtime.query_planner import sort_by_outputs
from apps.dataviz_service.runtime.relationship_keys import BLANK_DATE_PART_KEY, date_part_key
from apps.dataviz_service.runtime.rls import require_physical_rls_identity
from apps.dataviz_service.security.identity import Principal
from core.contracts.dataset import Dataset
from core.contracts.query_ast import Predicate, QuerySpec
from core.contracts.semantic_ir import (
    DataType,
    Entity,
    Expression,
    Relationship,
    SemanticModel,
    walk_expression,
)

_RLS_PHYSICAL_TYPES = frozenset({"string", "boolean", "int64", "float64"})
_ALLOWED_EXPRESSIONS = frozenset({
    "field_ref", "literal", "agg", "binary", "unary", "func", "conditional", "parameter_ref",
})
_TEMPORAL_KEY_TYPES = frozenset({DataType.DATE, DataType.DATETIME})
MAX_LOOKUP_DEPTH = 4
MAX_LOOKUP_JOINS = 32


@dataclass(frozen=True)
class RelationshipStep:
    relationship: Relationship
    parent: str
    child: str
    parent_fields: tuple[str, ...]
    child_fields: tuple[str, ...]
    parent_unique: bool
    child_unique: bool
    mode: Literal["lookup", "semijoin"]


def _orient_step(
    relationship: Relationship, parent: str, child: str, mode: Literal["lookup", "semijoin"],
) -> RelationshipStep:
    if relationship.from_entity == parent and relationship.to_entity == child:
        return RelationshipStep(
            relationship=relationship,
            parent=parent,
            child=child,
            parent_fields=tuple(relationship.from_fields),
            child_fields=tuple(relationship.to_fields),
            parent_unique=relationship.cardinality in {"one_to_one", "one_to_many"},
            child_unique=relationship.cardinality in {"one_to_one", "many_to_one"},
            mode=mode,
        )
    if relationship.to_entity == parent and relationship.from_entity == child:
        return RelationshipStep(
            relationship=relationship,
            parent=parent,
            child=child,
            parent_fields=tuple(relationship.to_fields),
            child_fields=tuple(relationship.from_fields),
            parent_unique=relationship.cardinality in {"one_to_one", "many_to_one"},
            child_unique=relationship.cardinality in {"one_to_one", "one_to_many"},
            mode=mode,
        )
    raise UnknownFieldError("Relationship edge does not connect parent and child entities.")


@dataclass(frozen=True)
class LookupPlan:
    query: QuerySpec
    columns: Mapping[tuple[str, str], str]
    physical: Mapping[tuple[str, str], str]
    relationships: tuple[Relationship, ...]
    secured: Mapping[str, SemanticModel] = field(default_factory=dict)
    steps: tuple[RelationshipStep, ...] = ()
    semijoin_filters: Mapping[str, tuple[Predicate, ...]] = field(default_factory=dict)
    required: frozenset[str] = frozenset()
    parameters: Mapping[str, Any] = field(default_factory=dict)

    @property
    def entities(self) -> tuple[str, ...]:
        return (self.query.from_datasource, *(step.child for step in self.resolved_steps()))

    def resolved_steps(self) -> tuple[RelationshipStep, ...]:
        if not self.relationships:
            return ()
        if len(self.steps) == len(self.relationships):
            return tuple(
                step if step.relationship is rel else _orient_step(rel, step.parent, step.child, step.mode)
                for step, rel in zip(self.steps, self.relationships, strict=True)
            )
        return tuple(_orient_step(r, r.from_entity, r.to_entity, "lookup") for r in self.relationships)

    def resolved_required(self) -> frozenset[str]:
        if self.required or not self.relationships:
            return self.required
        steps = self.resolved_steps()
        needed = set(self.secured) - {self.query.from_datasource}
        needed.update(self.semijoin_filters)
        needed.update(step.child for step in steps if step.mode == "semijoin")
        for step in reversed(steps):
            if step.child in needed and step.parent != self.query.from_datasource:
                needed.add(step.parent)
        return frozenset(needed)


def _filter_flows(relationship: Relationship, source: str) -> bool:
    if relationship.cross_filter != "single" or relationship.cardinality in {"one_to_one", "many_to_many"}:
        return True
    one = relationship.to_entity if relationship.cardinality == "many_to_one" else relationship.from_entity
    return source == one


def _filter_sources(model: SemanticModel, base: str) -> set[str]:
    reached, frontier = {base}, [base]
    while frontier:
        target = frontier.pop()
        for relationship in model.relationships:
            if not relationship.active:
                continue
            for source, sink in ((relationship.to_entity, relationship.from_entity),
                                 (relationship.from_entity, relationship.to_entity)):
                if sink == target and source not in reached and _filter_flows(relationship, source):
                    reached.add(source)
                    frontier.append(source)
    return reached - {base}


def _lookup_paths(model: SemanticModel, base: str) -> dict[str, tuple[Relationship, ...]] | None:
    active = [r for r in model.relationships if r.active]
    paths: dict[str, tuple[Relationship, ...]] = {base: ()}
    frontier, edges = [base], 0
    while frontier:
        node = frontier.pop()
        for relationship in active:
            if node not in {relationship.from_entity, relationship.to_entity}:
                continue
            edges += 1
            other = relationship.to_entity if relationship.from_entity == node else relationship.from_entity
            if other in paths and not (paths[node] and paths[node][-1] is relationship):
                return None
            if other not in paths:
                paths[other] = (*paths[node], relationship)
                frontier.append(other)
    return paths if edges == 2 * (len(paths) - 1) else None


def _path_steps(
    paths: Mapping[str, tuple[Relationship, ...]], base: str, owner: str,
) -> tuple[RelationshipStep, ...] | None:
    if owner not in paths:
        return None
    node = base
    functional = True
    steps: list[RelationshipStep] = []
    for relationship in paths[owner]:
        if node not in {relationship.from_entity, relationship.to_entity}:
            return None
        other = relationship.to_entity if relationship.from_entity == node else relationship.from_entity
        if not _filter_flows(relationship, other):
            return None
        probe = _orient_step(relationship, node, other, "lookup")
        functional = functional and probe.child_unique
        steps.append(replace(probe, mode="lookup" if functional else "semijoin"))
        node = other
    return tuple(steps)


def _secured_entities(model: SemanticModel, base: str) -> dict[str, SemanticModel]:
    policy_entities = {policy.entity for policy in model.rls_intents}
    affecting = (_filter_sources(model, base) | {base}) & policy_entities
    paths = _lookup_paths(model, base) if affecting - {base} else {}
    secured: dict[str, SemanticModel] = {}
    used_edges: set[str] = set()
    for owner in sorted(affecting):
        if owner != base:
            steps = _path_steps(paths, base, owner) if paths is not None else None
            if steps is None or len(steps) > MAX_LOOKUP_DEPTH:
                raise SemanticRLSUnavailableError("RLS propagation path is unsupported.")
            used_edges.update(step.relationship.name for step in steps)
            if len(used_edges) > MAX_LOOKUP_JOINS:
                raise SemanticRLSUnavailableError("RLS propagation path exceeds the lookup join budget.")
        entity = next(entity for entity in model.entities if entity.name == owner)
        policies = [policy for policy in model.rls_intents if policy.entity == owner]
        require_physical_rls_identity(model, owner)
        try:
            secured[owner] = SemanticModel(
                schema_version=model.schema_version, name=model.name,
                entities=[Entity(owner, [f for f in entity.fields if f.expression is None])],
                rls_intents=policies)
        except ValueError as exc:
            raise SemanticRLSUnavailableError("RLS policy is not safely supported.") from exc
    return secured


def plan_lookups(model: SemanticModel | None, query: QuerySpec) -> LookupPlan | None:
    if model is None:
        return None
    query = sort_by_outputs(query)
    base = query.from_datasource
    entities = {entity.name: entity for entity in model.entities}
    metrics = {metric.name: metric for metric in model.metrics}
    columns: dict[tuple[str, str], str] = {}
    physical: dict[tuple[str, str], str] = {}
    plan_parameters: dict[str, Any] = {p.name: p.default_value for p in model.parameters}
    plan_parameters.update(query.parameters)

    def resolve_expr(expression: Expression, default: str, seen: frozenset[tuple[str, ...]]) -> Expression:
        if expression.kind == "measure_ref":
            metric = metrics.get(expression.name)
            identity = ("metric", expression.name)
            if metric is None or identity in seen:
                raise UnknownFieldError("Unknown or cyclic relationship metric.")
            return resolve_expr(metric.expression, metric.entity or default, seen | {identity})
        if expression.kind == "field_ref":
            owner = expression.entity or default
            entity = entities.get(owner)
            field = next((f for f in entity.fields if f.name == expression.name), None) if entity else None
            if field is None:
                raise UnknownFieldError(f"Unknown qualified field: {owner!r}.{expression.name!r}.")
            dependency = ("field", owner, field.name)
            if field.expression is not None:
                if dependency in seen:
                    raise UnknownFieldError("Cyclic relationship calculated field.")
                return resolve_expr(field.expression, owner, seen | {dependency})
            physical[owner, field.name] = field.source_column or field.name
            return replace(expression, entity=owner, name=field.name)
        return replace(expression, children=tuple(resolve_expr(child, default, seen) for child in expression.children))

    def bind_lookup(expression: Expression) -> Expression:
        if expression.kind == "field_ref":
            identity = (expression.entity, expression.name)
            if identity not in columns:
                columns[identity] = f"__lookup_{len(columns)}"
            return replace(expression, name=columns[identity], entity="")
        return replace(expression, children=tuple(bind_lookup(child) for child in expression.children))

    def bind_physical(expression: Expression) -> Expression:
        if expression.kind == "field_ref":
            return replace(expression, name=physical[expression.entity, expression.name], entity="")
        return replace(expression, children=tuple(bind_physical(child) for child in expression.children))

    executor = QueryExecutor(model)
    expressions = [item.expression for item in query.select]
    expressions += query.group_by + [p.expression for p in (*query.filters, *query.selections)]
    expressions += [s.expression for s in query.sort_by]

    def owners(expression: Expression, default: str, seen: frozenset[tuple[str, ...]]) -> set[str]:
        if expression.kind == "measure_ref" and expression.name in metrics:
            identity = ("metric", expression.name)
            if identity in seen:
                return set()
            metric = metrics[expression.name]
            return owners(metric.expression, metric.entity or default, seen | {identity})
        if expression.kind == "field_ref":
            owner = expression.entity or default
            identity = ("field", owner, expression.name)
            entity = entities.get(owner)
            field = next((f for f in entity.fields if f.name == expression.name), None) if entity else None
            if field is not None and field.expression is not None and identity not in seen:
                return {owner} | owners(field.expression, owner, seen | {identity})
            return {owner}
        return set().union(*(owners(child, default, seen) for child in expression.children))

    external = any(owners(expression, base, frozenset()) - {base} for expression in expressions)
    if model.rls_intents and base not in entities:
        raise SemanticRLSUnavailableError("RLS datasource has no canonical entity.")
    if not external and not (model.rls_intents and model.relationships):
        return None
    secured = _secured_entities(model, base) if model.rls_intents else {}
    if not query.select:
        raise UnknownFieldError("Relationship queries require explicit projections.")
    resolved_select = [
        (replace(item, alias=item.alias or executor._expression_name(item.expression)),
         resolve_expr(item.expression, base, frozenset()))
        for item in query.select
    ]
    resolved_group = [resolve_expr(e, base, frozenset()) for e in query.group_by]
    resolved_predicates = [
        (p, resolve_expr(p.expression, base, frozenset()))
        for p in (*query.filters, *query.selections)
    ]
    aliases = {item.alias for item, _ in resolved_select}
    resolved_sort = [
        (s, None) if (s.expression.kind == "field_ref" and not s.expression.entity and s.expression.name in aliases)
        else (s, resolve_expr(s.expression, base, frozenset()))
        for s in query.sort_by
    ]
    paths = _lookup_paths(model, base)
    if paths is None:
        raise UnknownFieldError("Ambiguous or cyclic active relationship paths are unsupported.")
    owner_steps: dict[str, tuple[RelationshipStep, ...]] = {}

    def classify(owner: str) -> tuple[RelationshipStep, ...]:
        if owner == base:
            return ()
        if owner in owner_steps:
            return owner_steps[owner]
        if owner not in paths:
            raise UnknownFieldError("Relationship requires one active fact-to-lookup path.")
        steps = _path_steps(paths, base, owner)
        if steps is None:
            raise UnknownFieldError("Relationship path is blocked by a single-direction relationship.")
        if len(steps) > MAX_LOOKUP_DEPTH:
            raise UnknownFieldError("Relationship path exceeds the lookup depth budget.")
        owner_steps[owner] = steps
        return steps

    def ref_owners(expression: Expression) -> set[str]:
        return {node.entity for node in walk_expression(expression) if node.kind == "field_ref"}

    for expr in [*(e for _, e in resolved_select), *resolved_group, *(e for _, e in resolved_sort if e is not None)]:
        for owner in sorted(ref_owners(expr)):
            steps = classify(owner)
            if steps and steps[-1].mode != "lookup":
                raise UnknownFieldError(
                    "Projecting, grouping, or sorting across a one-to-many or many-to-many relationship is unsupported."
                )

    main_predicates: list[tuple[Predicate, Expression]] = []
    semijoin_filters: dict[str, list[Predicate]] = {}
    for predicate, expr in resolved_predicates:
        referenced = ref_owners(expr)
        semijoin_owners = set()
        for owner in sorted(referenced):
            steps = classify(owner)
            if steps and steps[-1].mode == "semijoin":
                semijoin_owners.add(owner)
        if not semijoin_owners:
            main_predicates.append((predicate, expr))
            continue
        if len(referenced) != 1:
            raise UnknownFieldError("Semijoin filters must reference fields from a single related entity.")
        for node in walk_expression(expr):
            if node.kind == "agg":
                raise UnknownFieldError("Relationship filters and grouping require scalar expressions.")
            if node.kind not in _ALLOWED_EXPRESSIONS:
                raise UnknownFieldError(f"Unsupported relationship expression: {node.kind}.")
            if node.kind == "parameter_ref" and node.name not in plan_parameters:
                raise UnknownFieldError(f"Unknown query parameter: {node.name!r}.")
        (owner,) = tuple(semijoin_owners)
        semijoin_filters.setdefault(owner, []).append(replace(predicate, expression=bind_physical(expr)))

    select = [replace(item, expression=bind_lookup(expr)) for item, expr in resolved_select]
    group = [bind_lookup(expr) for expr in resolved_group]
    filters = [replace(predicate, expression=bind_lookup(expr)) for predicate, expr in main_predicates]
    sort = [s if expr is None else replace(s, expression=bind_lookup(expr)) for s, expr in resolved_sort]
    lowered = replace(query, select=select, group_by=group, filters=filters, selections=[], sort_by=sort)

    needed = ({owner for owner, _ in columns} | set(semijoin_filters) | set(secured)) - {base}
    by_child: dict[str, RelationshipStep] = {}
    for owner in sorted(needed, key=lambda name: (len(paths.get(name, ())), name)):
        for step in classify(owner):
            by_child.setdefault(step.child, step)
    if len(by_child) > MAX_LOOKUP_JOINS:
        raise UnknownFieldError("Relationship plan exceeds the lookup join budget.")
    steps_ordered = sorted(by_child.values(), key=lambda step: (len(paths[step.child]), step.child))
    for step in steps_ordered:
        relationship = step.relationship
        if relationship.join_key_mode == "date_part" and (
            relationship.cardinality not in {"many_to_one", "one_to_many"}
            or relationship.cross_filter != "single"
            or step.mode != "lookup"
        ):
            raise UnknownFieldError("Date-part relationships support only single-direction many-to-one lookups.")
        for entity_name, fields in ((step.parent, step.parent_fields), (step.child, step.child_fields)):
            for name in fields:
                field = next((f for f in entities[entity_name].fields if f.name == name), None)
                if field is None or field.expression is not None:
                    raise UnknownFieldError("Relationship keys must be canonical physical fields.")
                if step.relationship.join_key_mode == "date_part" and (
                    len(fields) != 1 or field.data_type not in _TEMPORAL_KEY_TYPES
                ):
                    raise UnknownFieldError("Date-part relationship keys must be date or datetime fields.")
                physical[entity_name, name] = field.source_column or field.name

    lookup_columns = {column for (owner, _), column in columns.items() if owner != base}
    for expression in [*(s.expression for s in select), *group, *(p.expression for p in filters)]:
        for node in walk_expression(expression):
            if node.kind not in _ALLOWED_EXPRESSIONS:
                raise UnknownFieldError(f"Unsupported relationship expression: {node.kind}.")
            if node.kind == "agg" and any(child.kind == "field_ref" and child.name in lookup_columns
                                           for child in walk_expression(node)):
                raise UnknownFieldError("Relationship aggregates must use fact fields, not lookup fields.")
            if node.kind == "agg" and any(child.kind == "agg" for child in walk_expression(node)
                                           if child is not node):
                raise UnknownFieldError("Nested relationship aggregates are unsupported.")
    if any(node.kind == "agg" for expression in [*group, *(p.expression for p in filters)]
           for node in walk_expression(expression)):
        raise UnknownFieldError("Relationship filters and grouping require scalar expressions.")

    required = (set(secured) - {base}) | set(semijoin_filters) | {
        step.child for step in steps_ordered if step.mode == "semijoin"
    }
    for step in reversed(steps_ordered):
        if step.child in required and step.parent != base:
            required.add(step.parent)

    return LookupPlan(
        lowered,
        columns,
        physical,
        tuple(step.relationship for step in steps_ordered),
        secured,
        tuple(steps_ordered),
        {owner: tuple(preds) for owner, preds in semijoin_filters.items()},
        frozenset(required),
        plan_parameters,
    )


def _visible_rows(
    policies: SemanticModel, entity: str, dataset: Dataset,
    principal: Principal | None, rls_roles: frozenset[str],
) -> list[dict[str, Any]]:
    named = dataset if dataset.name == entity else Dataset(entity, dataset.columns, dataset.rows)
    executor = QueryExecutor(policies, principal=principal, rls_roles=rls_roles)
    return executor._rls_rows(QuerySpec(entity), named)


def validate_lookup_rls(
    plan: LookupPlan, schemas: Mapping[str, Mapping[str, str]],
    principal: Principal | None, rls_roles: frozenset[str],
) -> None:
    for owner, policies in plan.secured.items():
        schema = schemas[owner]
        for policy in policies.rls_intents:
            for node in walk_expression(policy.expression):
                if node.kind == "field_ref" and schema.get(node.name) not in _RLS_PHYSICAL_TYPES:
                    raise SemanticRLSUnavailableError("RLS field type is not safely supported.")
        _visible_rows(policies, owner, Dataset(owner, tuple(schema), ()), principal, rls_roles)


def materialize_lookups(
    plan: LookupPlan, datasets: Mapping[str, Dataset], *, check_budget: Callable[[], None] | None = None,
    principal: Principal | None = None, rls_roles: frozenset[str] = frozenset(),
) -> Dataset:
    from apps.dataviz_service.runtime.rust_relationships import dispatch_materialization

    return dispatch_materialization(
        plan, datasets, check_budget=check_budget, principal=principal, rls_roles=rls_roles,
        oracle=lambda: _materialize_lookups_python(
            plan, datasets, check_budget=check_budget, principal=principal, rls_roles=rls_roles),
    )


def _materialize_lookups_python(
    plan: LookupPlan, datasets: Mapping[str, Dataset], *, check_budget: Callable[[], None] | None = None,
    principal: Principal | None = None, rls_roles: frozenset[str] = frozenset(),
) -> Dataset:
    for (owner, _), column in plan.physical.items():
        if not datasets[owner].has_column(column):
            raise RuntimeMaterializationError("Relationship physical source_column is missing.")
    visible: dict[str, list[dict[str, Any]]] = {}
    for owner, policies in plan.secured.items():
        if check_budget is not None:
            check_budget()
        visible[owner] = _visible_rows(policies, owner, datasets[owner], principal, rls_roles)
    if check_budget is not None:
        check_budget()

    steps = plan.resolved_steps()

    def key(
        row: Mapping[str, Any] | None, owner: str, fields: tuple[str, ...] | list[str], step: RelationshipStep,
    ) -> tuple[Any, ...] | None:
        if row is None:
            return None
        values = tuple(row[plan.physical[owner, name]] for name in fields)
        if step.relationship.join_key_mode == "date_part":
            values = tuple(date_part_key(value) for value in values)
        return None if any(v is None for v in values) else tuple((type(v), v) for v in values)

    required = plan.resolved_required()
    for step in steps:
        for owner, fields in ((step.parent, step.parent_fields), (step.child, step.child_fields)):
            if step.relationship.join_key_mode == "date_part":
                for row in datasets[owner].rows:
                    if check_budget is not None:
                        check_budget()
                    key(row, owner, fields, step)
        if step.child_unique:
            seen: set[tuple[Any, ...]] = set()
            for row in datasets[step.child].rows:
                if check_budget is not None:
                    check_budget()
                identity = key(row, step.child, step.child_fields, step)
                if identity is not None:
                    if identity in seen:
                        raise RuntimeMaterializationError("Duplicate lookup key would cause aggregate fanout.")
                    seen.add(identity)
                elif step.relationship.join_key_mode == "date_part":
                    raise RuntimeMaterializationError(BLANK_DATE_PART_KEY)
        if step.parent_unique:
            seen = set()
            message = (
                "Duplicate fact key violates one-to-one relationship."
                if step.relationship.cardinality == "one_to_one"
                else "Duplicate key violates one-side relationship uniqueness."
            )
            for row in datasets[step.parent].rows:
                if check_budget is not None:
                    check_budget()
                identity = key(row, step.parent, step.parent_fields, step)
                if identity is not None:
                    if identity in seen:
                        raise RuntimeMaterializationError(message)
                    seen.add(identity)
                elif step.relationship.join_key_mode == "date_part":
                    raise RuntimeMaterializationError(BLANK_DATE_PART_KEY)

    base = plan.query.from_datasource
    surviving: dict[str, list[dict[str, Any]]] = {
        entity: list(visible[entity]) if entity in visible else list(datasets[entity].rows)
        for entity in plan.entities
    }
    if plan.semijoin_filters:
        filter_executor = QueryExecutor(parameters=plan.parameters)
        for owner, predicates in plan.semijoin_filters.items():
            filtered = []
            for row in surviving[owner]:
                if check_budget is not None:
                    check_budget()
                if all(filter_executor._predicate_ok(predicate, row) for predicate in predicates):
                    filtered.append(row)
            surviving[owner] = filtered

    for step in reversed(steps):
        if step.child not in required:
            continue
        allowed_keys: set[tuple[Any, ...]] = set()
        for row in surviving[step.child]:
            if check_budget is not None:
                check_budget()
            identity = key(row, step.child, step.child_fields, step)
            if identity is not None:
                allowed_keys.add(identity)
        kept = []
        for row in surviving[step.parent]:
            if check_budget is not None:
                check_budget()
            identity = key(row, step.parent, step.parent_fields, step)
            if identity is not None and identity in allowed_keys:
                kept.append(row)
        surviving[step.parent] = kept

    indexes: dict[str, dict[tuple[Any, ...], Mapping[str, Any]]] = {}
    for step in steps:
        if step.mode != "lookup":
            continue
        index: dict[tuple[Any, ...], Mapping[str, Any]] = {}
        for row in surviving[step.child]:
            if check_budget is not None:
                check_budget()
            identity = key(row, step.child, step.child_fields, step)
            if identity is not None:
                index[identity] = row
        indexes[step.child] = index

    lookup_steps = tuple(step for step in steps if step.mode == "lookup")
    result = []
    for fact in surviving[base]:
        if check_budget is not None:
            check_budget()
        sources: dict[str, Mapping[str, Any] | None] = {base: fact}
        for step in lookup_steps:
            identity = key(sources[step.parent], step.parent, step.parent_fields, step)
            sources[step.child] = indexes[step.child].get(identity)
        result.append({
            column: (sources[owner] or {}).get(plan.physical[owner, name])
            for (owner, name), column in plan.columns.items()
        })
    return Dataset(name=base, columns=tuple(plan.columns.values()), rows=tuple(result))
