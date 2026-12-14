
from __future__ import annotations

import hashlib
import re
from enum import StrEnum

from pydantic import BaseModel, ConfigDict, field_validator

from core import rust_core_pbi_analyzers as rust_analyzers

SCHEMA_VERSION = "1.0"

HASH_ALGORITHM = "sha256"


class OriginKind(StrEnum):

    TABLEAU = "tableau"
    POWER_BI = "power_bi"
    UNKNOWN = "unknown"

_HASH_RE = re.compile(r"^[0-9a-f]{64}$")
_DRIVE_RE = re.compile(r"^[a-zA-Z]:")
_CRED_RE = re.compile(r"[a-zA-Z0-9_.%+-]+:[^/@]+@")


def compute_hash(data: bytes | bytearray) -> str:
    if not isinstance(data, (bytes, bytearray)):
        raise TypeError("data debe ser bytes o bytearray")

    def native() -> str:
        if len(data) * 2 > rust_analyzers.MAX_REQUEST_BYTES:
            raise rust_analyzers.RustCorePbiAnalyzersError("Core PBI analyzer request byte budget exceeded.")
        result = rust_analyzers.result_as(
            rust_analyzers.execute("provenance_hash_and_sanitize", {"data_hex": data.hex()}), str
        )
        if not _HASH_RE.fullmatch(result):
            raise rust_analyzers.RustCorePbiAnalyzersError("Invalid provenance hash response.")
        return result

    return rust_analyzers.dispatch(
        "provenance_hash_and_sanitize", lambda: hashlib.sha256(data).hexdigest(), native
    )


def sanitize_relative_path(path: str) -> str:
    return rust_analyzers.dispatch(
        "provenance_hash_and_sanitize", lambda: _sanitize_relative_path_python(path),
        lambda: rust_analyzers.result_as(rust_analyzers.execute(
            "provenance_hash_and_sanitize",
            {"path": None if path is None else str(path), "path_repr": repr(path)},
        ), str),
    )


def _sanitize_relative_path_python(path: str) -> str:
    if path is None:
        raise ValueError("La ruta no puede ser None")
    raw = str(path)
    if not raw.strip():
        raise ValueError("La ruta no puede estar vacía")
    normalized = raw.replace("\\", "/")
    if _DRIVE_RE.match(normalized):
        raise ValueError(f"Letra de unidad no permitida en la ruta: {path!r}")
    if normalized.startswith("//"):
        raise ValueError(f"Ruta UNC no permitida: {path!r}")
    if normalized.startswith("/"):
        raise ValueError(f"Ruta absoluta no permitida: {path!r}")

    parts: list[str] = []
    for segment in normalized.split("/"):
        if segment in ("", "."):
            continue
        if segment == "..":
            if not parts:
                raise ValueError(f"La ruta escapa de la raíz del proyecto: {path!r}")
            parts.pop()
            continue
        parts.append(segment)
    if not parts:
        raise ValueError("La ruta relativa no puede quedar vacía")

    sanitized = "/".join(parts)
    if _CRED_RE.search(sanitized):
        raise ValueError("La ruta contiene credenciales embebidas")
    return sanitized


class ProvenanceRecord(BaseModel):

    model_config = ConfigDict(frozen=True, extra="forbid")

    schema_version: str = SCHEMA_VERSION
    artifact_path: str
    artifact_hash: str
    hash_algorithm: str = HASH_ALGORITHM
    origin: str = OriginKind.UNKNOWN.value

    @field_validator("schema_version")
    @classmethod
    def _check_schema_version(cls, value: str) -> str:
        if not value or not value.strip():
            raise ValueError("schema_version no puede estar vacío")
        return value

    @field_validator("artifact_path")
    @classmethod
    def _check_path(cls, value: str) -> str:
        return sanitize_relative_path(value)

    @field_validator("artifact_hash")
    @classmethod
    def _check_hash(cls, value: str) -> str:
        candidate = value.lower()
        if not _HASH_RE.match(candidate):
            raise ValueError("artifact_hash debe ser hex SHA-256 de 64 caracteres")
        return candidate

    @field_validator("hash_algorithm")
    @classmethod
    def _check_algorithm(cls, value: str) -> str:
        if value.lower() != HASH_ALGORITHM:
            raise ValueError(f"Sólo se soporta el algoritmo {HASH_ALGORITHM!r}")
        return value.lower()

    @field_validator("origin")
    @classmethod
    def _check_origin(cls, value: str) -> str:
        allowed = {kind.value for kind in OriginKind}
        if value not in allowed:
            raise ValueError(f"origin must be one of {sorted(allowed)}, got {value!r}")
        return value

    @classmethod
    def from_bytes(
        cls,
        *,
        artifact_path: str,
        data: bytes | bytearray,
        schema_version: str = SCHEMA_VERSION,
        origin: str = OriginKind.UNKNOWN.value,
    ) -> ProvenanceRecord:
        return cls(
            schema_version=schema_version,
            artifact_path=artifact_path,
            artifact_hash=compute_hash(data),
            hash_algorithm=HASH_ALGORITHM,
            origin=origin,
        )
