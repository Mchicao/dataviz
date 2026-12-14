
from collections.abc import Mapping
from typing import Any, Protocol


class AuthoringStateStore(Protocol):
    def get_authoring_state(self, tenant_id: str, project_id: str) -> dict[str, Any]: ...


def read_authoring_head(
    store: AuthoringStateStore, tenant_id: str, project_id: str,
) -> Mapping[str, Any]:
    reader = getattr(store, "get_authoring_head", None)
    head = (reader(tenant_id, project_id) if callable(reader)
            else store.get_authoring_state(tenant_id, project_id).get("head"))
    if not isinstance(head, Mapping):
        raise ValueError("authoring head is missing")
    return head
