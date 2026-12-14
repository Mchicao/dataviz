from __future__ import annotations

import base64
import binascii
import json
import os
import threading
from collections.abc import Mapping, Sequence
from typing import Any, Literal, Protocol
from urllib.parse import urlsplit

from cryptography.exceptions import InvalidTag
from cryptography.hazmat.primitives.ciphers.aead import AESGCM
from pydantic import (
    BaseModel,
    ConfigDict,
    Field,
    ModelWrapValidatorHandler,
    ValidationInfo,
    field_validator,
    model_validator,
)

from apps.dataviz_service.connectors.enterprise import (
    DatadogConnector,
    DynatraceConnector,
    GoogleWorkspaceConnector,
    JiraConnector,
    Microsoft365Connector,
    NotionConnector,
    TrelloConnector,
)
from apps.dataviz_service.connectors.enterprise.sdk import (
    EnterpriseConnector,
    HttpTransport,
    urllib_transport,
)
from apps.dataviz_service.contracts import SanitizedServiceError
from apps.dataviz_service.security import rust_connector_credentials as _rust_cc
from apps.dataviz_service.security.rust_connector_credentials import (
    dispatch_build_aad,
    dispatch_extract_hostname,
    dispatch_prepare_resolve,
    dispatch_prepare_save,
    dispatch_validate_base64_key,
    dispatch_validate_cipher_keys,
    dispatch_validate_decrypt_envelope,
    dispatch_validate_scope_id,
    dispatch_validate_secret,
    dispatch_validate_secret_json,
)
from core.contracts.connector import CredentialRef
from core.contracts.enterprise_source import EnterpriseBinding

MASTER_KEY_ENV_VAR = "DATAVIZ_CONNECTOR_CREDENTIALS_KEY"
MASTER_KEYS_ENV_VAR = "DATAVIZ_CONNECTOR_CREDENTIALS_KEYS"
KEY_ID_ENV_VAR = "DATAVIZ_CONNECTOR_CREDENTIALS_KEY_ID"
DEFAULT_KEY_ID = "primary"

_NONCE_BYTES = 12
_AAD_VERSION = "connector-credentials/v1"
_BYPASS_DISPATCH = threading.local()

CONNECTOR_CREDENTIALS_UNAVAILABLE = "CONNECTOR_CREDENTIALS_UNAVAILABLE"
CONNECTOR_CREDENTIALS_KEY_MISSING = "CONNECTOR_CREDENTIALS_KEY_MISSING"
CONNECTOR_CREDENTIAL_INVALID = "CONNECTOR_CREDENTIAL_INVALID"
CONNECTOR_BINDING_STALE = "CONNECTOR_BINDING_STALE"
REFRESH_CONNECTOR_UNRESOLVED = "REFRESH_CONNECTOR_UNRESOLVED"

_ENTERPRISE_ADAPTERS: dict[str, type[EnterpriseConnector]] = {
    cls.connector_id: cls
    for cls in (
        JiraConnector,
        DynatraceConnector,
        NotionConnector,
        TrelloConnector,
        Microsoft365Connector,
        GoogleWorkspaceConnector,
        DatadogConnector,
    )
}


class CredentialDecryptionError(Exception):
    pass


class ConnectorCredentialSecret(BaseModel):

    model_config = ConfigDict(extra="forbid", frozen=True)

    base_url: str = Field(min_length=1, max_length=2048)
    allowed_principals: tuple[str, ...] = Field(min_length=1, max_length=100)
    scope: str = Field(min_length=1, max_length=200)
    ttl_seconds: int = Field(ge=1, le=31536000, strict=True)
    auth_kind: Literal["token_ref"]
    token: str = Field(min_length=1, max_length=4096)

    def __init__(self, /, **data: Any) -> None:
        if getattr(_BYPASS_DISPATCH, "active", False):
            self.__pydantic_validator__.validate_python(
                data,
                self_instance=self,
                context={"_bypass_rust_dispatch": True},
            )
            return

        def _python_init() -> ConnectorCredentialSecret:
            self.__pydantic_validator__.validate_python(
                data,
                self_instance=self,
                context={"_bypass_rust_dispatch": True},
            )
            return self

        validated = dispatch_validate_secret(
            data,
            _python_init,
            type(self)._construct_from_rust,
        )
        if validated is not self:
            object.__setattr__(self, "__dict__", dict(validated.__dict__))
            object.__setattr__(
                self, "__pydantic_fields_set__", set(validated.__pydantic_fields_set__)
            )
            object.__setattr__(self, "__pydantic_extra__", None)
            object.__setattr__(self, "__pydantic_private__", None)

    @model_validator(mode="wrap")
    @classmethod
    def _dispatch_secret(
        cls,
        value: Any,
        handler: ModelWrapValidatorHandler[ConnectorCredentialSecret],
        info: ValidationInfo,
    ) -> ConnectorCredentialSecret:
        if isinstance(info.context, dict) and info.context.get("_bypass_rust_dispatch"):
            return handler(value)
        if isinstance(value, cls):
            return value

        def _python_handler() -> ConnectorCredentialSecret:
            previous = getattr(_BYPASS_DISPATCH, "active", False)
            _BYPASS_DISPATCH.active = True
            try:
                return handler(value)
            finally:
                _BYPASS_DISPATCH.active = previous

        return dispatch_validate_secret(
            value,
            _python_handler,
            cls._construct_from_rust,
        )

    @classmethod
    def _construct_from_rust(cls, data: dict[str, Any]) -> ConnectorCredentialSecret:
        return cls.model_construct(
            base_url=data["base_url"],
            allowed_principals=data["allowed_principals"],
            scope=data["scope"],
            ttl_seconds=data["ttl_seconds"],
            auth_kind=data["auth_kind"],
            token=data["token"],
        )

    @classmethod
    def model_validate_json(
        cls,
        json_data: str | bytes | bytearray,
        *,
        strict: bool | None = None,
        extra: Literal["allow", "ignore", "forbid"] | None = None,
        context: Any = None,
        by_alias: bool | None = None,
        by_name: bool | None = None,
    ) -> ConnectorCredentialSecret:
        bypass_context: dict[str, Any] = (
            {**context, "_bypass_rust_dispatch": True}
            if isinstance(context, dict)
            else {"_bypass_rust_dispatch": True}
        )

        def _python_json() -> ConnectorCredentialSecret:
            previous = getattr(_BYPASS_DISPATCH, "active", False)
            _BYPASS_DISPATCH.active = True
            try:
                return super(ConnectorCredentialSecret, cls).model_validate_json(
                    json_data,
                    strict=strict,
                    extra=extra,
                    context=bypass_context,
                    by_alias=by_alias,
                    by_name=by_name,
                )
            finally:
                _BYPASS_DISPATCH.active = previous

        return dispatch_validate_secret_json(
            json_data,
            _python_json,
            cls._construct_from_rust,
        )

    @field_validator("base_url")
    @classmethod
    def _https_origin(cls, value: str) -> str:
        parsed = urlsplit(value)
        if (
            parsed.scheme != "https"
            or not parsed.hostname
            or parsed.username
            or parsed.password
            or parsed.query
            or parsed.fragment
            or parsed.port not in (None, 443)
        ):
            raise ValueError("base URL must be an explicitly allowed HTTPS origin")
        return value

    @field_validator("allowed_principals")
    @classmethod
    def _named_principals(cls, value: tuple[str, ...]) -> tuple[str, ...]:
        if any(not principal or principal != principal.strip() for principal in value):
            raise ValueError("allowed_principals must be non-blank identifiers")
        return value

    @field_validator("token")
    @classmethod
    def _header_safe_token(cls, value: str) -> str:
        if value != value.strip() or any(char in value for char in "\r\n"):
            raise ValueError("token must be header-safe and non-blank")
        return value

    @property
    def hostname(self) -> str:
        return dispatch_extract_hostname(
            self.base_url,
            lambda: urlsplit(self.base_url).hostname or "",
        )


class CredentialCipher:

    def __init__(self, keys: Mapping[str, bytes], *, active_key_id: str) -> None:
        dispatch_validate_cipher_keys(
            keys,
            active_key_id,
            lambda: self._validate_keys_python(keys, active_key_id),
        )
        self._aead = {key_id: AESGCM(key) for key_id, key in keys.items()}
        self._active_key_id = active_key_id

    @staticmethod
    def _validate_keys_python(keys: Mapping[str, bytes], active_key_id: str) -> None:
        if not keys or active_key_id not in keys:
            raise ValueError("active key id must be present in the key set")
        for key_id, key in keys.items():
            if not key_id or len(key) != 32:
                raise ValueError("master keys must be exactly 32 bytes with a non-empty id")

    @property
    def active_key_id(self) -> str:
        return self._active_key_id

    @classmethod
    def from_environment(cls) -> CredentialCipher | None:
        key_id = os.environ.get(KEY_ID_ENV_VAR, "").strip() or DEFAULT_KEY_ID
        keyring = os.environ.get(MASTER_KEYS_ENV_VAR, "").strip()
        if keyring:
            try:
                keys = json.loads(keyring)
            except ValueError:
                raise ValueError(f"{MASTER_KEYS_ENV_VAR} must be a JSON object of base64 keys") from None
            if not isinstance(keys, dict) or any(not isinstance(key, str) for key in keys.values()):
                raise ValueError(f"{MASTER_KEYS_ENV_VAR} must be a JSON object of base64 keys")
            return cls({name: cls._decode(key) for name, key in keys.items()}, active_key_id=key_id)
        raw = os.environ.get(MASTER_KEY_ENV_VAR, "").strip()
        if not raw:
            return None
        return cls({key_id: cls._decode(raw)}, active_key_id=key_id)

    @staticmethod
    def _decode_python(raw: str) -> bytes:
        try:
            key = base64.b64decode(raw, validate=True)
        except (binascii.Error, ValueError) as exc:
            raise ValueError(f"{MASTER_KEY_ENV_VAR} must be base64-encoded 32 bytes") from exc
        if len(key) != 32:
            raise ValueError(f"{MASTER_KEY_ENV_VAR} must decode to exactly 32 bytes")
        return key

    @classmethod
    def _decode(cls, raw: str) -> bytes:
        dispatch_validate_base64_key(raw, lambda: (cls._decode_python(raw), None)[1])
        return base64.b64decode(raw, validate=True)

    def _aad(self, tenant_id: str, source_id: str) -> bytes:
        return dispatch_build_aad(
            tenant_id,
            source_id,
            lambda: f"{_AAD_VERSION}:{tenant_id}:{source_id}".encode(),
        )

    def encrypt_with_aad(self, aad: bytes, plaintext: bytes) -> tuple[str, bytes]:
        nonce = os.urandom(_NONCE_BYTES)
        blob = self._aead[self._active_key_id].encrypt(nonce, plaintext, aad)
        return self._active_key_id, nonce + blob

    def encrypt(self, tenant_id: str, source_id: str, plaintext: bytes) -> tuple[str, bytes]:
        return self.encrypt_with_aad(self._aad(tenant_id, source_id), plaintext)

    def decrypt_with_aad(self, key_id: str, blob: bytes, aad: bytes) -> bytes:
        aead = self._aead[key_id]
        try:
            return aead.decrypt(bytes(blob[:_NONCE_BYTES]), bytes(blob[_NONCE_BYTES:]), aad)
        except InvalidTag:
            raise CredentialDecryptionError from None

    def decrypt(self, tenant_id: str, source_id: str, key_id: str, blob: bytes) -> bytes:
        def _envelope_python() -> bytes:
            if key_id not in self._aead or not isinstance(blob, bytes) or len(blob) <= _NONCE_BYTES:
                raise CredentialDecryptionError
            return f"{_AAD_VERSION}:{tenant_id}:{source_id}".encode()

        aad = dispatch_validate_decrypt_envelope(
            tenant_id,
            source_id,
            key_id,
            self._aead.keys(),
            blob,
            _envelope_python,
        )
        return self.decrypt_with_aad(key_id, blob, aad)


class ConnectorCredentialRecords(Protocol):

    def put_connector_credential(self, tenant_id: str, project_id: str, source_id: str, *,
                                 key_id: str, ciphertext: bytes,
                                 created_by: str) -> dict[str, Any]: ...

    def get_connector_credential(self, tenant_id: str, project_id: str, source_id: str, *,
                                 include_ciphertext: bool = False) -> dict[str, Any] | None: ...

    def list_connector_credentials(
        self, tenant_id: str, project_id: str,
    ) -> tuple[dict[str, Any], ...]: ...

    def delete_connector_credential(
        self, tenant_id: str, project_id: str, source_id: str,
    ) -> bool: ...


def _validated_scope_id_python(value: str, label: str) -> str:
    if not isinstance(value, str) or not 1 <= len(value) <= 200 or value != value.strip():
        raise ValueError(f"{label} must be a non-blank identifier of at most 200 characters")
    return value


def _validated_scope_id(value: str, label: str) -> str:
    return dispatch_validate_scope_id(
        value,
        label,
        lambda: _validated_scope_id_python(value, label),
    )


def _validated_source_id(source_id: str) -> str:
    return _validated_scope_id(source_id, "source_id")


def _next_binding_generation_python(current_generation: int) -> int:
    if type(current_generation) is not int or current_generation < 0:
        raise ValueError("binding generation must be a non-negative integer")
    return current_generation + 1


def _next_binding_generation_native(current_generation: int) -> int:
    response = _rust_cc._execute(
        {
            "protocol": _rust_cc.PROTOCOL,
            "op": "next_binding_generation",
            "current_generation": current_generation,
        }
    )
    result = _rust_cc._ok_result(response, frozenset({"generation"}))
    generation = result["generation"]
    if type(generation) is not int:
        raise _rust_cc.RustServiceConnectorCredentialsError(
            "Service connector credentials binding generation payload is invalid."
        )
    return generation


def _next_binding_generation(current_generation: int) -> int:
    return _rust_cc._dispatch(
        lambda: _next_binding_generation_python(current_generation),
        lambda: _next_binding_generation_native(current_generation),
    )


def _validate_binding_commit_python(
    expected_generation: int,
    current_generation: int,
    *,
    credential_present: bool,
    allowed_principals: Sequence[str] | None,
    document_readers: Sequence[Sequence[str]],
) -> int:
    if type(expected_generation) is not int or expected_generation < 1:
        raise ValueError("expected binding generation must be a positive integer")
    if type(current_generation) is not int or current_generation < 0:
        raise ValueError("current binding generation must be a non-negative integer")
    if not credential_present or expected_generation != current_generation:
        raise SanitizedServiceError(
            "Connector credential binding generation is stale or revoked.",
            status_code=409,
            error_code=CONNECTOR_BINDING_STALE,
        )
    if allowed_principals is not None:
        allowed = set(allowed_principals)
        for readers in document_readers:
            if any(reader not in allowed for reader in readers):
                raise SanitizedServiceError(
                    "Document readers exceed the current connector reader ACL.",
                    status_code=409,
                    error_code=CONNECTOR_BINDING_STALE,
                )
    return current_generation


def _validate_binding_commit_native(
    expected_generation: int,
    current_generation: int,
    *,
    credential_present: bool,
    allowed_principals: Sequence[str] | None,
    document_readers: Sequence[Sequence[str]],
) -> int:
    response = _rust_cc._execute(
        {
            "protocol": _rust_cc.PROTOCOL,
            "op": "validate_binding_commit",
            "expected_generation": expected_generation,
            "current_generation": current_generation,
            "credential_present": bool(credential_present),
            "allowed_principals": (
                None if allowed_principals is None else list(allowed_principals)
            ),
            "document_readers": [list(readers) for readers in document_readers],
        }
    )
    result = _rust_cc._ok_result(response, frozenset({"valid", "generation"}))
    generation = result["generation"]
    if result["valid"] is not True or type(generation) is not int:
        raise _rust_cc.RustServiceConnectorCredentialsError(
            "Service connector credentials binding commit payload is invalid."
        )
    return generation


def validate_binding_commit(
    expected_generation: int,
    current_generation: int,
    *,
    credential_present: bool,
    allowed_principals: Sequence[str] | None,
    document_readers: Sequence[Sequence[str]] = (),
) -> int:
    return _rust_cc._dispatch(
        lambda: _validate_binding_commit_python(
            expected_generation,
            current_generation,
            credential_present=credential_present,
            allowed_principals=allowed_principals,
            document_readers=document_readers,
        ),
        lambda: _validate_binding_commit_native(
            expected_generation,
            current_generation,
            credential_present=credential_present,
            allowed_principals=allowed_principals,
            document_readers=document_readers,
        ),
    )


class ConnectorCredentialService:

    def __init__(self, store: ConnectorCredentialRecords,
                 cipher: CredentialCipher | None, *,
                 transport: HttpTransport = urllib_transport) -> None:
        self._store = store
        self._cipher = cipher
        self._transport = transport
        self._lock = threading.RLock()
        self._generations: dict[tuple[str, str, str], int] = {}
        self._allowed_principals: dict[tuple[str, str, str], tuple[str, ...]] = {}

    def _bump_generation(
        self,
        tenant_id: str,
        project_id: str,
        source_id: str,
        *,
        allowed_principals: tuple[str, ...] | None,
    ) -> int:
        key = (tenant_id, project_id, source_id)
        with self._lock:
            current = self._generations.get(key, 0)
            generation = _next_binding_generation(current)
            self._generations[key] = generation
            if allowed_principals is None:
                self._allowed_principals.pop(key, None)
            else:
                self._allowed_principals[key] = allowed_principals
            return generation

    def binding_generation(self, tenant_id: str, project_id: str, source_id: str) -> int:
        key = (tenant_id, project_id, source_id)
        with self._lock:
            existing = self._generations.get(key)
            if existing is not None:
                return existing
            if self._store.get_connector_credential(tenant_id, project_id, source_id) is None:
                return 0
            generation = _next_binding_generation(0)
            self._generations[key] = generation
            return generation

    def invalidate_binding(self, tenant_id: str, project_id: str, source_id: str) -> int:
        return self._bump_generation(
            tenant_id, project_id, source_id, allowed_principals=None
        )

    def allowed_principals(
        self, tenant_id: str, project_id: str, source_id: str
    ) -> tuple[str, ...] | None:
        key = (tenant_id, project_id, source_id)
        with self._lock:
            record = self._store.get_connector_credential(
                tenant_id, project_id, source_id, include_ciphertext=False
            )
            if record is None:
                self._allowed_principals.pop(key, None)
                return None
            cached = self._allowed_principals.get(key)
            if cached is not None:
                return cached
        if self._cipher is None:
            return None
        try:
            connector = self.resolve(tenant_id, project_id, source_id)
        except SanitizedServiceError:
            return None
        return connector.binding.allowed_principals

    def disallowed_sources_for_reader(
        self, tenant_id: str, project_id: str, principal_id: str
    ) -> tuple[str, ...]:
        with self._lock:
            candidate_sources = {
                source_id
                for t_id, p_id, source_id in self._generations
                if t_id == tenant_id and p_id == project_id
            }
        for item in self._store.list_connector_credentials(tenant_id, project_id):
            source_id = item.get("source_id")
            if isinstance(source_id, str):
                candidate_sources.add(source_id)
        disallowed: list[str] = []
        for source_id in sorted(candidate_sources):
            allowed = self.allowed_principals(tenant_id, project_id, source_id)
            if allowed is None or principal_id not in allowed:
                disallowed.append(source_id)
        return tuple(disallowed)

    def validate_commit(
        self,
        tenant_id: str,
        project_id: str,
        source_id: str,
        *,
        expected_generation: int,
        document_readers: Sequence[Sequence[str]] = (),
    ) -> int:
        with self._lock:
            current_generation = self.binding_generation(tenant_id, project_id, source_id)
            record = self._store.get_connector_credential(tenant_id, project_id, source_id)
            credential_present = record is not None
            allowed = (
                self.allowed_principals(tenant_id, project_id, source_id)
                if credential_present
                else None
            )
        return validate_binding_commit(
            expected_generation,
            current_generation,
            credential_present=credential_present,
            allowed_principals=allowed,
            document_readers=document_readers,
        )

    def save(self, principal_tenant_id: str, principal_id: str, project_id: str,
             source_id: str, secret: ConnectorCredentialSecret) -> dict[str, Any]:
        cipher = self._cipher

        def _prepare_save_python() -> bytes:
            if cipher is None:
                raise SanitizedServiceError(
                    "Connector credential encryption is not configured.",
                    status_code=503, error_code=CONNECTOR_CREDENTIALS_KEY_MISSING,
                )
            _validated_scope_id_python(project_id, "project_id")
            _validated_scope_id_python(source_id, "source_id")
            return f"{_AAD_VERSION}:{principal_tenant_id}:{source_id}".encode()

        aad = dispatch_prepare_save(
            cipher is not None,
            principal_tenant_id,
            project_id,
            source_id,
            _prepare_save_python,
        )
        assert cipher is not None
        key_id, ciphertext = cipher.encrypt_with_aad(
            aad, secret.model_dump_json().encode(),
        )
        stored = self._store.put_connector_credential(
            principal_tenant_id, project_id, source_id, key_id=key_id,
            ciphertext=ciphertext, created_by=principal_id,
        )
        generation = self._bump_generation(
            principal_tenant_id,
            project_id,
            source_id,
            allowed_principals=secret.allowed_principals,
        )
        return {**stored, "binding_generation": generation}

    def get(self, tenant_id: str, project_id: str, source_id: str) -> dict[str, Any] | None:
        record = self._store.get_connector_credential(tenant_id, project_id, source_id)
        if record is None:
            return None
        return {
            **record,
            "binding_generation": self.binding_generation(tenant_id, project_id, source_id),
        }

    def list(self, tenant_id: str, project_id: str) -> tuple[dict[str, Any], ...]:
        records = self._store.list_connector_credentials(tenant_id, project_id)
        return tuple(
            {
                **item,
                "binding_generation": self.binding_generation(
                    tenant_id, project_id, str(item["source_id"])
                ),
            }
            for item in records
        )

    def delete(self, tenant_id: str, project_id: str, source_id: str) -> bool:
        deleted = self._store.delete_connector_credential(tenant_id, project_id, source_id)
        if deleted:
            self._bump_generation(tenant_id, project_id, source_id, allowed_principals=None)
        return deleted

    def resolve(self, tenant_id: str, project_id: str, source_id: str) -> EnterpriseConnector:
        cipher = self._cipher
        record = (
            None
            if cipher is None
            else self._store.get_connector_credential(
                tenant_id, project_id, source_id, include_ciphertext=True
            )
        )
        known_key_ids: tuple[str, ...] = tuple(cipher._aead.keys()) if cipher is not None else ()
        key_id = str(record["key_id"]) if record is not None else ""
        blob = record["ciphertext"] if record is not None else None

        def _prepare_resolve_python() -> bytes:
            if cipher is None or record is None:
                raise SanitizedServiceError(
                    "Enterprise source credentials are not resolvable yet.",
                    status_code=409, error_code=REFRESH_CONNECTOR_UNRESOLVED,
                )
            if key_id not in cipher._aead or not isinstance(blob, bytes) or len(blob) <= _NONCE_BYTES:
                raise CredentialDecryptionError
            return f"{_AAD_VERSION}:{tenant_id}:{source_id}".encode()

        try:
            aad = dispatch_prepare_resolve(
                cipher is not None,
                record is not None,
                tenant_id,
                source_id,
                key_id,
                known_key_ids,
                blob,
                _prepare_resolve_python,
            )
            assert cipher is not None and isinstance(blob, bytes)
            plaintext = cipher.decrypt_with_aad(key_id, blob, aad)
            secret = ConnectorCredentialSecret.model_validate_json(plaintext)
            token = secret.token
            adapter_class = _ENTERPRISE_ADAPTERS.get(source_id, EnterpriseConnector)
            connector = adapter_class(
                EnterpriseBinding(
                    tenant_id, source_id, CredentialRef("stored"),
                    secret.allowed_principals, secret.scope, secret.ttl_seconds,
                ),
                secret.base_url,
                (secret.hostname,),
                lambda _: {"token": token},
                transport=self._transport,
            )
        except (CredentialDecryptionError, ValueError):
            raise SanitizedServiceError(
                "The stored connector credential cannot be used with the configured key.",
                status_code=409, error_code=CONNECTOR_CREDENTIAL_INVALID,
            ) from None
        with self._lock:
            generation = self.binding_generation(tenant_id, project_id, source_id)
            self._allowed_principals[(tenant_id, project_id, source_id)] = (
                secret.allowed_principals
            )
        connector.binding_generation = generation
        return connector


class StoredCredentialConnectorResolver:

    def __init__(self, service: ConnectorCredentialService) -> None:
        self._service = service

    def __call__(self, tenant_id: str, project_id: str, source_id: str) -> EnterpriseConnector:
        return self._service.resolve(tenant_id, project_id, source_id)
