
from __future__ import annotations

from datetime import UTC, datetime

from core.contracts.connector import CredentialRef
from core.contracts.enterprise_source import EnterpriseBinding, EnterpriseReadContext

NOW = datetime(2026, 10, 8, 12, tzinfo=UTC)
BINDING = EnterpriseBinding("tenant-a", "jira-a", CredentialRef("refs/source"), ("alice",), "OPS")
CONTEXT = EnterpriseReadContext("tenant-a", "alice")


class FixtureTransport:
    def __init__(self, *responses):
        self.responses = list(responses)
        self.requests = []

    def __call__(self, request, timeout):
        self.requests.append(request)
        return self.responses.pop(0)


def connector(kind, transport, binding=BINDING, **kwargs):
    return kind(binding, "https://source.example", ("source.example",),
                lambda ref: {"token": "synthetic-token", "api_key": "synthetic-key"},
                transport=transport, now=lambda: NOW, **kwargs)


def issue(key="OPS-1", project="OPS"):
    return {"key": key, "fields": {"summary": "CPU regression", "project": {"key": project},
            "status": {"name": "Open"}, "updated": "2026-10-08T11:00:00Z",
            "description": {"content": [{"text": "latency rose 20%"}]}, "issuelinks": []}}
