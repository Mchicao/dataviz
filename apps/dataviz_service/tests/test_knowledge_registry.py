
from __future__ import annotations

from core.contracts.semantic_ir import SemanticModel


def minimal_model(name: str = "Sample Model") -> SemanticModel:
    return SemanticModel(schema_version="2.0.0", name=name)
