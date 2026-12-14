
from __future__ import annotations

from dataclasses import dataclass
from datetime import datetime
from typing import Literal

from core.contracts.connector import CredentialRef


@dataclass(frozen=True)
class EnterpriseBinding:
    tenant_id: str
    source_id: str
    credential_ref: CredentialRef
    allowed_principals: tuple[str, ...]
    scope: str
    ttl_seconds: int = 300

    def __post_init__(self) -> None:
        if not self.tenant_id or not self.source_id or not self.scope:
            raise ValueError("tenant, source and explicit scope are required")
        if not isinstance(self.credential_ref, CredentialRef):
            raise ValueError("credential must be an opaque reference")
        if (not isinstance(self.allowed_principals, tuple) or not self.allowed_principals
            or any(not isinstance(principal, str) or not principal for principal in self.allowed_principals)
            or isinstance(self.ttl_seconds, bool) or not isinstance(self.ttl_seconds, int) or self.ttl_seconds < 1):
            raise ValueError("explicit source authorization and freshness are required")


@dataclass(frozen=True)
class EnterpriseReadContext:
    tenant_id: str
    principal_id: str
    max_records: int = 500
    max_pages: int = 10
    timeout_seconds: float = 30
    max_retries: int = 2

    def __post_init__(self) -> None:
        if not self.tenant_id or not self.principal_id:
            raise ValueError("trusted identity is required")
        for value, ceiling in ((self.max_records, 10000), (self.max_pages, 100)):
            if isinstance(value, bool) or not isinstance(value, int) or not 1 <= value <= ceiling:
                raise ValueError("read budgets outside supported bounds")
        if (isinstance(self.timeout_seconds, bool) or not 0 < self.timeout_seconds <= 120
            or isinstance(self.max_retries, bool) or not isinstance(self.max_retries, int)
            or not 0 <= self.max_retries <= 3):
            raise ValueError("time/retry budgets outside supported bounds")


@dataclass(frozen=True)
class EnterpriseEvidence:
    tenant_id: str
    source_id: str
    connector_id: str
    record_id: str
    kind: Literal["document", "event", "metric", "metadata"]
    title: str
    text: str
    source_url: str
    observed_at: datetime
    source_updated_at: str | None
    expires_at: datetime
    allowed_principals: tuple[str, ...]
    scope: str
    content_hash: str


@dataclass(frozen=True)
class EnterpriseReadResult:
    records: tuple[EnterpriseEvidence, ...]
    complete: bool
    stopped_reason: Literal["complete", "record_limit", "page_limit", "time_limit", "cancelled"]
    pages_read: int
    warnings: tuple[str, ...] = ()
