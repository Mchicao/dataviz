
from __future__ import annotations

from dataclasses import dataclass
from typing import Literal

from core.authoring.operations import Operation
from core.contracts.semantic_ir import SemanticModel

ChangeKind = Literal["added", "removed", "changed"]

_TARGET_SECTIONS: dict[str, str] = {
    "entity": "entities",
    "metric": "metrics",
    "parameter": "parameters",
    "filter": "filters",
    "relationship": "relationships",
    "rls_intent": "rls_intents",
}


def _index(model: SemanticModel, target: str) -> dict[str, object]:
    section = getattr(model, _TARGET_SECTIONS[target])
    return {item.name: item for item in section}


@dataclass(frozen=True)
class Change:

    target: str
    name: str
    kind: ChangeKind
    before: object | None = None
    after: object | None = None


@dataclass(frozen=True)
class SemanticDiff:

    changes: tuple[Change, ...]

    @property
    def is_empty(self) -> bool:
        return not self.changes

    @property
    def added(self) -> tuple[Change, ...]:
        return tuple(c for c in self.changes if c.kind == "added")

    @property
    def removed(self) -> tuple[Change, ...]:
        return tuple(c for c in self.changes if c.kind == "removed")

    @property
    def changed(self) -> tuple[Change, ...]:
        return tuple(c for c in self.changes if c.kind == "changed")


def diff(before: SemanticModel, after: SemanticModel) -> SemanticDiff:
    from core.authoring import rust_engine

    return rust_engine.dispatch(
        "diff",
        lambda: _diff_python(before, after),
        lambda: rust_engine.diff(before, after),
        rust_engine.diff_fingerprint,
        0,
    )


def _diff_python(before: SemanticModel, after: SemanticModel) -> SemanticDiff:
    changes: list[Change] = []
    for target in _TARGET_SECTIONS:
        a = _index(before, target)
        b = _index(after, target)
        for name in b:
            if name not in a:
                changes.append(Change(target, name, "added", after=b[name]))
        for name in a:
            if name not in b:
                changes.append(Change(target, name, "removed", before=a[name]))
        for name in a:
            if name in b and a[name] != b[name]:
                changes.append(Change(target, name, "changed", before=a[name], after=b[name]))
    return SemanticDiff(tuple(changes))


def preview(model: SemanticModel, ops: list[Operation]) -> SemanticDiff:
    from core.authoring import rust_engine
    from core.authoring.operations import _materialize_python

    return rust_engine.dispatch(
        "preview",
        lambda: _diff_python(model, _materialize_python(model, ops)),
        lambda: rust_engine.preview(model, ops),
        rust_engine.diff_fingerprint,
        rust_engine.item_count(ops),
    )

__all__ = [
    "Change",
    "ChangeKind",
    "SemanticDiff",
    "diff",
    "preview",
]
