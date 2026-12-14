
from __future__ import annotations

from apps.dataviz_service import rust_runtime_bridges as runtime_bridge
from apps.dataviz_service.runtime.errors import SemanticRLSUnavailableError
from core.contracts.semantic_ir import SemanticModel, walk_expression


def require_physical_rls_identity(model: SemanticModel, entity: str) -> None:
    declared = next((e for e in model.entities if e.name == entity), None)
    fields = {field.name: field for field in declared.fields} if declared is not None else {}
    def references():
        for policy in model.rls_intents:
            if policy.entity == entity:
                yield from (node for node in walk_expression(policy.expression) if node.kind == "field_ref")

    def python() -> bool:
        for node in references():
            if node.entity not in {"", entity}:
                continue
            field = fields.get(node.name)
            if field is not None and (
                    field.expression is not None or (field.source_column or field.name) != field.name):
                return False
        return True

    if not runtime_bridge.dispatch(
        "physical_rls_identity", lambda: {
            "entity": entity,
            "fields": [(name, field.source_column, field.expression is not None) for name, field in fields.items()],
            "references": [(node.entity, node.name) for node in references()],
        }, python, lambda value: runtime_bridge.result_as(value, bool),
    ):
        raise SemanticRLSUnavailableError("RLS physical mapping is not safely supported.")
