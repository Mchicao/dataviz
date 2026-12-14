from __future__ import annotations

from collections.abc import Iterable
from dataclasses import dataclass, field

from core.authoring import rust_engine
from core.authoring.interaction_operations import (
    InteractionOperation,
    _materialize_interactions_python,
)
from core.authoring.operations import Operation, _materialize_python
from core.authoring.presentation_operations import (
    PresentationOperation,
    _materialize_presentation_python,
)
from core.contracts.coherence import _validate_cross_ir_coherence_python
from core.contracts.interaction_ir import InteractionIR
from core.contracts.presentation_ir import PresentationIR
from core.contracts.semantic_ir import SemanticModel

PRESENTATION_REQUIRED = "presentation_ops require a PresentationIR on the document head"
INTERACTION_REQUIRED = "interaction_ops require an InteractionIR on the document head"

BatchResult = tuple[SemanticModel, PresentationIR | None, InteractionIR | None]


def _materialize_batch_python(
    semantic: SemanticModel,
    presentation: PresentationIR | None,
    interaction: InteractionIR | None,
    semantic_ops: list[Operation],
    presentation_ops: list[PresentationOperation],
    interaction_ops: list[InteractionOperation],
) -> BatchResult:
    model = _materialize_python(semantic, semantic_ops)
    if presentation_ops:
        if presentation is None:
            raise ValueError(PRESENTATION_REQUIRED)
        presentation = _materialize_presentation_python(presentation, presentation_ops)
    if interaction_ops:
        if interaction is None:
            raise ValueError(INTERACTION_REQUIRED)
        interaction = _materialize_interactions_python(interaction, interaction_ops)
    if presentation is not None or interaction is not None:
        _validate_cross_ir_coherence_python(model, presentation, interaction)
    return model, presentation, interaction


def _fingerprint(result: BatchResult) -> list[str | None]:
    return [
        None if document is None else rust_engine.model_fingerprint(document) for document in result
    ]


def _proof_fingerprint(result: BatchResult) -> tuple[str | None, ...] | None:
    try:
        return tuple(_fingerprint(result))
    except rust_engine.SemanticAuthoringEngineError:
        return None


@dataclass(frozen=True)
class AuthoringBatch:
    base_semantic: SemanticModel
    base_presentation: PresentationIR | None
    base_interaction: InteractionIR | None
    semantic_ops: Iterable[Operation] = ()
    presentation_ops: Iterable[PresentationOperation] = ()
    interaction_ops: Iterable[InteractionOperation] = ()
    semantic: SemanticModel = field(init=False)
    presentation: PresentationIR | None = field(init=False)
    interaction: InteractionIR | None = field(init=False)
    _validated_fingerprint: tuple[str | None, ...] | None = field(
        init=False, repr=False, compare=False
    )

    def __post_init__(self) -> None:
        groups = (list(self.semantic_ops), list(self.presentation_ops), list(self.interaction_ops))
        for name, group in zip(
            ("semantic_ops", "presentation_ops", "interaction_ops"), groups, strict=True
        ):
            object.__setattr__(self, name, tuple(group))
        bases = (self.base_semantic, self.base_presentation, self.base_interaction)
        result = rust_engine.dispatch(
            "materialize_batch",
            lambda: _materialize_batch_python(*bases, *groups),
            lambda: rust_engine.materialize_batch(*bases, *groups),
            _fingerprint,
            sum(len(group) for group in groups),
        )
        for name, value in zip(("semantic", "presentation", "interaction"), result, strict=True):
            object.__setattr__(self, name, value)
        object.__setattr__(self, "_validated_fingerprint", _proof_fingerprint(result))

    def proves(self, model: object, presentation: object, interaction: object) -> bool:
        return (
            model is self.semantic
            and presentation is self.presentation
            and interaction is self.interaction
            and self._validated_fingerprint is not None
            and _proof_fingerprint((self.semantic, self.presentation, self.interaction))
            == self._validated_fingerprint
        )


__all__ = ["AuthoringBatch", "INTERACTION_REQUIRED", "PRESENTATION_REQUIRED"]
