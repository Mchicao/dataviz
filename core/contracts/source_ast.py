
from __future__ import annotations

import hashlib
import json
from collections.abc import Iterator, Mapping
from dataclasses import dataclass, field
from enum import StrEnum
from typing import Any

from core import rust_core_contracts_engine as engine
from core.contracts.provenance import (
    OriginKind,
    ProvenanceRecord,
)

SCHEMA_VERSION: str = "2.0.0"


class NodeKind(StrEnum):

    DOCUMENT = "document"
    DATASOURCE = "datasource"
    FIELD = "field"
    CALCULATION = "calculation"
    PARAMETER = "parameter"
    FILTER = "filter"
    PAGE = "page"
    VISUAL = "visual"
    LAYOUT_ZONE = "layout_zone"
    RELATIONSHIP = "relationship"
    FORECAST = "forecast"
    UNKNOWN = "unknown"


def stable_node_id(origin: OriginKind | str, *path: str) -> str:
    origin_value = origin.value if isinstance(origin, OriginKind) else str(origin)

    def python() -> str:
        if not path:
            raise ValueError("stable_node_id requires at least one path segment")
        for idx, seg in enumerate(path):
            if not isinstance(seg, str) or not seg:
                raise ValueError(f"path segment #{idx} must be a non-empty string, got {seg!r}")
        raw = "\x1f".join([origin_value, *path])
        digest = hashlib.sha256(raw.encode("utf-8")).hexdigest()
        return f"sn_{digest[:16]}"

    def native() -> str:
        try:
            result = engine.execute("source_ast_stable_node_id", {
                "origin": origin_value,
                "path": [seg if isinstance(seg, str) and seg else None for seg in path],
            })
        except engine.RequestEncodingError:
            return python()
        if type(result) is dict:
            invalid = result.get("invalid")
            if invalid == "empty":
                raise ValueError("stable_node_id requires at least one path segment")
            if type(invalid) is int and 0 <= invalid < len(path):
                raise ValueError(
                    f"path segment #{invalid} must be a non-empty string, got {path[invalid]!r}"
                )
        return engine.result_as(result, str)

    return engine.dispatch("source_ast_stable_node_id", python, native)


@dataclass(frozen=True)
class SourceNode:

    node_id: str
    kind: NodeKind
    origin_kind: OriginKind = OriginKind.UNKNOWN
    origin_tag: str = ""
    name: str = ""
    attributes: dict[str, Any] = field(default_factory=dict)
    raw_payload: dict[str, Any] | None = None
    children: tuple[SourceNode, ...] = ()

    def __post_init__(self) -> None:
        if not isinstance(self.node_id, str) or not self.node_id:
            raise ValueError("node_id must be a non-empty string")
        if not isinstance(self.kind, NodeKind):
            try:
                object.__setattr__(self, "kind", NodeKind(self.kind))
            except ValueError as exc:
                raise ValueError(f"kind must be a NodeKind, got {self.kind!r}") from exc
        if not isinstance(self.origin_kind, OriginKind):
            try:
                object.__setattr__(self, "origin_kind", OriginKind(self.origin_kind))
            except ValueError as exc:
                raise ValueError(
                    f"origin_kind must be an OriginKind, got {self.origin_kind!r}"
                ) from exc

    def to_dict(self) -> dict[str, Any]:
        return {
            "node_id": self.node_id,
            "kind": self.kind.value,
            "origin_kind": self.origin_kind.value,
            "origin_tag": self.origin_tag,
            "name": self.name,
            "attributes": dict(self.attributes),
            "raw_payload": (dict(self.raw_payload) if self.raw_payload is not None else None),
            "children": [child.to_dict() for child in self.children],
        }

    @classmethod
    def from_dict(cls, data: Mapping[str, Any]) -> SourceNode:
        allowed = {
            "node_id",
            "kind",
            "origin_kind",
            "origin_tag",
            "name",
            "attributes",
            "raw_payload",
            "children",
        }
        extra = set(data.keys()) - allowed
        if extra:
            raise TypeError(f"Unexpected SourceNode keys: {sorted(extra)}")
        children_raw = data.get("children", ())
        children = tuple(cls.from_dict(c) if isinstance(c, Mapping) else c for c in children_raw)
        return cls(
            node_id=str(data["node_id"]),
            kind=data["kind"],
            origin_kind=data.get("origin_kind", OriginKind.UNKNOWN.value),
            origin_tag=str(data.get("origin_tag", "")),
            name=str(data.get("name", "")),
            attributes=dict(data.get("attributes", {})),
            raw_payload=(
                dict(data["raw_payload"]) if data.get("raw_payload") is not None else None
            ),
            children=children,
        )


def walk_source_node(node: SourceNode) -> Iterator[SourceNode]:
    yield node
    for child in node.children:
        yield from walk_source_node(child)


@dataclass(frozen=True)
class SourceAST:

    schema_version: str = SCHEMA_VERSION
    origin_kind: OriginKind = OriginKind.UNKNOWN
    root: SourceNode = field(
        default_factory=lambda: SourceNode(
            node_id=stable_node_id(OriginKind.UNKNOWN, "root"),
            kind=NodeKind.DOCUMENT,
        )
    )
    provenance: ProvenanceRecord | None = None
    metadata: dict[str, Any] = field(default_factory=dict)

    def __post_init__(self) -> None:
        if not isinstance(self.origin_kind, OriginKind):
            try:
                object.__setattr__(self, "origin_kind", OriginKind(self.origin_kind))
            except ValueError as exc:
                raise ValueError(
                    f"origin_kind must be an OriginKind, got {self.origin_kind!r}"
                ) from exc

    def validate(self) -> None:
        if self.schema_version != SCHEMA_VERSION:
            raise ValueError(
                f"Incompatible schema_version: expected {SCHEMA_VERSION!r}, "
                f"got {self.schema_version!r}"
            )
        seen: set[str] = set()
        stack: list[SourceNode] = [self.root]
        while stack:
            node = stack.pop()
            if node.node_id in seen:
                raise ValueError(f"Duplicate node_id detected: {node.node_id!r}")
            seen.add(node.node_id)
            stack.extend(node.children)

    def to_dict(self) -> dict[str, Any]:
        origin = self.origin_kind
        return {
            "schema_version": self.schema_version,
            "origin_kind": (origin.value if isinstance(origin, OriginKind) else str(origin)),
            "root": self.root.to_dict(),
            "provenance": (self.provenance.model_dump() if self.provenance is not None else None),
            "metadata": dict(self.metadata),
        }

    def to_json(self, *, indent: int | None = 2) -> str:
        return json.dumps(
            self.to_dict(),
            indent=indent,
            sort_keys=True,
            ensure_ascii=False,
        )

    @classmethod
    def from_dict(cls, data: Mapping[str, Any]) -> SourceAST:
        received = data.get("schema_version")
        if received != SCHEMA_VERSION:
            raise ValueError(
                f"Incompatible schema_version: expected {SCHEMA_VERSION!r}, got {received!r}"
            )
        origin_raw = data.get("origin_kind", OriginKind.UNKNOWN.value)
        try:
            origin_kind = OriginKind(origin_raw) if isinstance(origin_raw, str) else origin_raw
        except ValueError as exc:
            raise ValueError(f"Invalid origin_kind: {origin_raw!r}") from exc

        root_raw = data.get("root")
        if not isinstance(root_raw, Mapping):
            raise ValueError("SourceAST.root must be a mapping")
        root = SourceNode.from_dict(root_raw)

        prov_raw = data.get("provenance")
        provenance = ProvenanceRecord(**dict(prov_raw)) if prov_raw else None

        doc = cls(
            schema_version=SCHEMA_VERSION,
            origin_kind=origin_kind,
            root=root,
            provenance=provenance,
            metadata=dict(data.get("metadata", {})),
        )
        doc.validate()
        return doc

    @classmethod
    def from_json(cls, text: str) -> SourceAST:
        return cls.from_dict(json.loads(text))

__all__ = [
    "NodeKind",
    "SCHEMA_VERSION",
    "SourceAST",
    "SourceNode",
    "stable_node_id",
    "walk_source_node",
]
