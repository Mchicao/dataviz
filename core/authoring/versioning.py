
from __future__ import annotations

import copy
from dataclasses import KW_ONLY, InitVar, dataclass
from datetime import UTC, datetime
from typing import Literal

from core.authoring.batch import AuthoringBatch
from core.authoring.interaction_operations import InteractionOperation
from core.authoring.operations import Operation, _clone_model
from core.authoring.presentation_operations import PresentationOperation
from core.contracts.coherence import validate_cross_ir_coherence
from core.contracts.interaction_ir import InteractionIR
from core.contracts.presentation_ir import PresentationIR
from core.contracts.semantic_ir import SemanticModel

VersionStatus = Literal["draft", "published", "superseded"]


class AuthoringConflictError(ValueError):

    def __init__(self, expected: int, actual: int) -> None:
        self.expected = expected
        self.actual = actual
        super().__init__(f"stale base version: expected {expected}, actual {actual}")


def _check_base_version(doc: Document, base_version: int | None) -> None:
    if base_version is None:
        return
    if not isinstance(base_version, int) or isinstance(base_version, bool):
        raise TypeError("base_version must be an int")
    if base_version < 1:
        raise ValueError("base_version must be >= 1")
    if base_version != doc.head.number:
        raise AuthoringConflictError(base_version, doc.head.number)


def _now_iso() -> str:
    return datetime.now(UTC).isoformat(timespec="seconds")


@dataclass(frozen=True)
class Version:

    number: int
    model: SemanticModel
    status: VersionStatus
    parent: int | None
    message: str
    created_at: str
    presentation: PresentationIR | None = None
    interaction: InteractionIR | None = None
    _: KW_ONLY
    batch: InitVar[AuthoringBatch | None] = None

    def __post_init__(self, batch: AuthoringBatch | None) -> None:
        if not isinstance(self.number, int) or isinstance(self.number, bool):
            raise TypeError("version number must be an int")
        if self.number < 1:
            raise ValueError("version number must be >= 1")
        if not isinstance(self.model, SemanticModel):
            raise TypeError("version.model must be a SemanticModel")
        if self.presentation is not None:
            if not isinstance(self.presentation, PresentationIR):
                raise TypeError("version.presentation must be a PresentationIR")
            self.presentation.validate()
        if self.interaction is not None:
            if not isinstance(self.interaction, InteractionIR):
                raise TypeError("version.interaction must be an InteractionIR")
            self.interaction.validate()
        proven = type(batch) is AuthoringBatch and batch.proves(
            self.model, self.presentation, self.interaction
        )
        object.__setattr__(self, "model", _clone_model(self.model))
        if self.presentation is None and self.interaction is None:
            return
        if proven:
            return
        validate_cross_ir_coherence(self.model, self.presentation, self.interaction)


@dataclass(frozen=True)
class Document:

    doc_id: str
    versions: tuple[Version, ...]

    def __post_init__(self) -> None:
        if not isinstance(self.doc_id, str) or not self.doc_id:
            raise ValueError("doc_id is required")
        if not self.versions:
            raise ValueError("Document must have at least one version")
        numbers = [v.number for v in self.versions]
        if numbers != sorted(numbers) or len(set(numbers)) != len(numbers):
            raise ValueError("versions must be unique and ordered by number")
        if len([v for v in self.versions if v.status == "published"]) > 1:
            raise ValueError("at most one published version is allowed")

    @property
    def head(self) -> Version:
        return self.versions[-1]

    @property
    def published(self) -> Version | None:
        for v in reversed(self.versions):
            if v.status == "published":
                return v
        return None

    def version(self, number: int) -> Version:
        for v in self.versions:
            if v.number == number:
                return v
        raise KeyError(f"version {number} not found in document {self.doc_id!r}")


def init_document(
    model: SemanticModel,
    *,
    doc_id: str,
    message: str = "initial",
    presentation: PresentationIR | None = None,
    interaction: InteractionIR | None = None,
) -> Document:
    v1 = Version(
        number=1,
        model=copy.deepcopy(model),
        status="draft",
        parent=None,
        message=message,
        created_at=_now_iso(),
        presentation=copy.deepcopy(presentation),
        interaction=copy.deepcopy(interaction),
    )
    return Document(doc_id=doc_id, versions=(v1,))


def apply_ops(
    doc: Document,
    ops: list[Operation],
    *,
    presentation_ops: list[PresentationOperation] | None = None,
    interaction_ops: list[InteractionOperation] | None = None,
    message: str = "",
    base_version: int | None = None,
    can_manage_rls: bool = True,
) -> Document:
    _check_base_version(doc, base_version)
    if not can_manage_rls and any(op.target == "rls_intent" for op in ops):
        raise ValueError(
            "General authoring cannot mutate semantic RLS policy without a dedicated security capability."
        )
    batch = AuthoringBatch(
        doc.head.model,
        doc.head.presentation,
        doc.head.interaction,
        ops,
        presentation_ops or (),
        interaction_ops or (),
    )
    new_version = Version(
        number=doc.head.number + 1,
        model=batch.semantic,
        status="draft",
        parent=doc.head.number,
        message=message,
        created_at=_now_iso(),
        presentation=batch.presentation,
        interaction=batch.interaction,
        batch=batch,
    )
    return Document(doc_id=doc.doc_id, versions=doc.versions + (new_version,))


def rollback(
    doc: Document,
    to_number: int,
    *,
    message: str = "",
    base_version: int | None = None,
    can_manage_rls: bool = True,
) -> Document:
    _check_base_version(doc, base_version)
    target = doc.version(to_number)
    if not can_manage_rls and doc.head.model.rls_intents != target.model.rls_intents:
        raise ValueError(
            "General authoring cannot alter semantic RLS policy via rollback without a dedicated security capability."
        )
    restored = Version(
        number=doc.head.number + 1,
        model=copy.deepcopy(target.model),
        status="draft",
        parent=to_number,
        message=message or f"rollback to v{to_number}",
        created_at=_now_iso(),
        presentation=copy.deepcopy(target.presentation),
        interaction=copy.deepcopy(target.interaction),
    )
    return Document(doc_id=doc.doc_id, versions=doc.versions + (restored,))

__all__ = [
    "Document",
    "AuthoringConflictError",
    "Version",
    "VersionStatus",
    "apply_ops",
    "init_document",
    "rollback",
]
