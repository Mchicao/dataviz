
from __future__ import annotations

import json
from abc import ABC, abstractmethod
from collections.abc import Mapping
from dataclasses import dataclass
from typing import Any

from core import rust_core_contracts_engine as engine
from core.contracts.provenance import OriginKind
from core.contracts.semantic_ir import SemanticModel

SCHEMA_VERSION: str = "1.0.0"

DESTINATION_IDS: frozenset[str] = frozenset({"power_bi_pbip", "dataviz_render"})
_ORIGINS = frozenset(kind.value for kind in OriginKind)


def _module_imports(module) -> list[str]:
    import ast
    import inspect

    source = inspect.getsource(module)
    tree = ast.parse(source)

    def python() -> list[str]:
        imported: list[str] = []
        for node in ast.walk(tree):
            if isinstance(node, ast.Import):
                imported.extend(alias.name for alias in node.names)
            elif isinstance(node, ast.ImportFrom) and node.module:
                imported.append(node.module)
        return imported

    def native() -> list[str]:
        nodes = []
        pending: list[tuple[ast.AST, int]] = [(tree, 0)]
        while pending:
            node, depth = pending.pop()
            if isinstance(node, ast.Import):
                nodes.append({"depth": depth, "type": "import", "names": [alias.name for alias in node.names]})
            elif isinstance(node, ast.ImportFrom):
                nodes.append({"depth": depth, "type": "from", "module": node.module})
            else:
                pending.extend((child, depth + 1) for child in reversed(list(ast.iter_child_nodes(node))))
        result = engine.result_as(engine.execute("compilers_base_plan_checks", {
            "kind": "imports", "nodes": nodes,
        }), list)
        return [engine.result_as(name, str) for name in result]

    return engine.dispatch("compilers_base_plan_checks", python, native)


def _invalid_origin(origin: str) -> ValueError:
    return ValueError(f"origin must be one of {sorted(_ORIGINS)}, got {origin!r}")


@dataclass(frozen=True)
class DestinationPlan:

    schema_version: str
    destination: str
    origin: str
    source_model: str
    source_schema_version: str
    body: Mapping[str, Any]

    def __post_init__(self) -> None:
        def python() -> str | None:
            if self.schema_version != SCHEMA_VERSION:
                return "schema_version"
            if not isinstance(self.destination, str) or not self.destination.strip():
                return "destination"
            if self.origin not in _ORIGINS:
                return "origin"
            if not isinstance(self.source_model, str) or not self.source_model.strip():
                return "source_model"
            if not isinstance(self.source_schema_version, str) or not self.source_schema_version:
                return "source_schema_version"
            return None if isinstance(self.body, Mapping) else "body"

        values = (self.schema_version, self.destination, self.origin, self.source_model, self.source_schema_version)
        error = engine.validate("compilers_base_plan_checks", python, lambda: {
            "kind": "header", "schema_version": self.schema_version,
            "destination": self.destination, "origin": self.origin,
            "source_model": self.source_model, "source_schema_version": self.source_schema_version,
            "body_mapping": isinstance(self.body, Mapping),
        }) if all(type(value) in (str, OriginKind) for value in values) else python()
        if error == "schema_version":
            raise ValueError(
                f"schema_version incompatible: expected {SCHEMA_VERSION!r}, "
                f"received {self.schema_version!r}"
            )
        if error == "destination":
            raise ValueError("DestinationPlan.destination is required")
        if error == "origin":
            raise _invalid_origin(self.origin)
        if error == "source_model":
            raise ValueError("DestinationPlan.source_model is required")
        if error == "source_schema_version":
            raise ValueError("DestinationPlan.source_schema_version is required")
        if error == "body":
            raise TypeError("DestinationPlan.body must be a Mapping")
        object.__setattr__(self, "body", dict(self.body))
        try:
            json.dumps(self.body)
        except (TypeError, ValueError) as exc:
            raise ValueError(f"DestinationPlan.body must be JSON-serializable: {exc}") from exc

    def to_dict(self) -> dict[str, Any]:
        return {
            "schema_version": self.schema_version,
            "destination": self.destination,
            "origin": self.origin,
            "source_model": self.source_model,
            "source_schema_version": self.source_schema_version,
            "body": dict(self.body),
        }

    def to_json(self, *, indent: int | None = 2) -> str:
        return json.dumps(self.to_dict(), indent=indent, sort_keys=True, ensure_ascii=False)

    @classmethod
    def from_dict(cls, data: Mapping[str, Any]) -> DestinationPlan:
        received = data.get("schema_version")
        if received != SCHEMA_VERSION:
            raise ValueError(
                f"schema_version incompatible: expected {SCHEMA_VERSION!r}, received {received!r}"
            )
        body = data.get("body")
        if not isinstance(body, Mapping):
            raise ValueError("DestinationPlan.body is required and must be a Mapping")
        return cls(
            schema_version=SCHEMA_VERSION,
            destination=str(data["destination"]),
            origin=str(data.get("origin", OriginKind.UNKNOWN.value)),
            source_model=str(data["source_model"]),
            source_schema_version=str(data["source_schema_version"]),
            body=dict(body),
        )

    @classmethod
    def from_json(cls, text: str) -> DestinationPlan:
        return cls.from_dict(json.loads(text))


class DestinationCompiler(ABC):

    def __init__(self, *, origin: str = OriginKind.UNKNOWN.value) -> None:
        def python() -> str | None:
            return None if origin in _ORIGINS else "origin"

        error = engine.validate("compilers_base_plan_checks", python, lambda: {
            "kind": "origin", "origin": origin,
        }) if type(origin) in (str, OriginKind) else python()
        if error is not None:
            raise _invalid_origin(origin)
        self._origin = origin

    @property
    def origin(self) -> str:
        return self._origin

    @property
    @abstractmethod
    def destination(self) -> str:
        pass

    @abstractmethod
    def compile(self, model: SemanticModel) -> DestinationPlan:
        pass

    def _envelope(self, model: SemanticModel, body: Mapping[str, Any]) -> DestinationPlan:
        return DestinationPlan(
            schema_version=SCHEMA_VERSION,
            destination=self.destination,
            origin=self._origin,
            source_model=model.name,
            source_schema_version=model.schema_version,
            body=body,
        )


class PBIPPlanCompiler(DestinationCompiler):

    @property
    def destination(self) -> str:
        return "power_bi_pbip"

    def compile(self, model: SemanticModel) -> DestinationPlan:
        tables = [
            {
                "name": entity.name,
                "columns": [
                    {
                        "name": field.name,
                        "data_type": field.data_type.value,
                        "is_key": field.is_key,
                    }
                    for field in entity.fields
                ],
            }
            for entity in model.entities
        ]
        measures = [
            {
                "name": metric.name,
                "data_type": metric.data_type.value,
                "format_string": metric.format_string,
            }
            for metric in model.metrics
        ]
        relationships = [
            {
                "name": rel.name,
                "from_table": rel.from_entity,
                "to_table": rel.to_entity,
                "from_columns": list(rel.from_fields),
                "to_columns": list(rel.to_fields),
                "cardinality": rel.cardinality,
                "cross_filter": rel.cross_filter,
                **({"join_key_mode": rel.join_key_mode} if rel.join_key_mode != "exact" else {}),
            }
            for rel in model.relationships
        ]
        parameters = [
            {"name": param.name, "data_type": param.data_type.value} for param in model.parameters
        ]
        body: dict[str, Any] = {
            "tables": tables,
            "measures": measures,
            "relationships": relationships,
            "parameters": parameters,
        }
        return self._envelope(model, body)

__all__ = [
    "DESTINATION_IDS",
    "SCHEMA_VERSION",
    "DestinationCompiler",
    "DestinationPlan",
    "PBIPPlanCompiler",
]
