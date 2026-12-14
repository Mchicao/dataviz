from __future__ import annotations

import threading
from datetime import UTC, datetime, timedelta
from typing import Any, cast

import pytest
from starlette.testclient import TestClient

from apps.dataviz_service.bookmarks import (
    MAX_BOOKMARK_BODY_BYTES,
    BookmarkLimitError,
    BookmarkService,
    InMemoryBookmarkRepository,
)
from apps.dataviz_service.contracts import Scope
from apps.dataviz_service.security.identity import OIDCTokenError, Principal
from apps.dataviz_service.server import create_app


class BookmarkTestStore(InMemoryBookmarkRepository):

    def __init__(self) -> None:
        super().__init__()
        self.consumed: list[str] = []

    def ready(self) -> bool:
        return True

    def consume_api_request(self, tenant_id: str, units: int = 1) -> None:
        self.consumed.append(tenant_id)

    def get_runtime_payload(self, tenant_id: str, version_id: str, *, principal: Principal | None = None) -> dict[str, Any]:
        return {"plan": {"visuals": []}, "results": {"visuals": {}}}


class MultiUserVerifier:

    def verify(self, token: str) -> Principal:
        future = datetime.now(UTC) + timedelta(hours=1)
        past = datetime.now(UTC) - timedelta(minutes=5)
        mapping = {
            "alpha-alice": Principal(
                id="alice",
                tenant_id="tenant-alpha",
                issuer="https://auth.dataviz.test",
                audiences=frozenset({"dataviz-api"}),
                scopes=frozenset({Scope.READ}),
                expires_at=future,
            ),
            "alpha-bob": Principal(
                id="bob",
                tenant_id="tenant-alpha",
                issuer="https://auth.dataviz.test",
                audiences=frozenset({"dataviz-api"}),
                scopes=frozenset({Scope.READ}),
                expires_at=future,
            ),
            "alpha-carol": Principal(
                id="carol",
                tenant_id="tenant-alpha",
                issuer="https://auth.dataviz.test",
                audiences=frozenset({"dataviz-api"}),
                scopes=frozenset({Scope.READ}),
                expires_at=future,
            ),
            "alpha-expired": Principal(
                id="alice",
                tenant_id="tenant-alpha",
                issuer="https://auth.dataviz.test",
                audiences=frozenset({"dataviz-api"}),
                scopes=frozenset({Scope.READ}),
                expires_at=past,
            ),
            "alpha-noscope": Principal(
                id="alice",
                tenant_id="tenant-alpha",
                issuer="https://auth.dataviz.test",
                audiences=frozenset({"dataviz-api"}),
                scopes=frozenset(),
                expires_at=future,
            ),
            "beta-dave": Principal(
                id="dave",
                tenant_id="tenant-beta",
                issuer="https://auth.dataviz.test",
                audiences=frozenset({"dataviz-api"}),
                scopes=frozenset({Scope.READ}),
                expires_at=future,
            ),
        }
        if token in mapping:
            return mapping[token]
        raise OIDCTokenError("invalid")


def _auth(token: str) -> dict[str, str]:
    return {"Authorization": f"Bearer {token}"}


def _sample_state(**overrides: Any) -> dict[str, Any]:
    state: dict[str, Any] = {
        "schema_version": "1.0.0",
        "target_page_id": "Overview",
        "active_filters": {
            "region": {
                "filter_id": "region",
                "target_field": "Region",
                "operator": "equals",
                "values": ["West"],
            }
        },
        "active_selections": {},
        "parameter_states": {"top_n": 10},
        "active_drills": {},
        "slicer_values": {"region": "West"},
        "navigator_selections": {},
        "navigator_mark_selections": {},
        "analysis": {
            "tree_1": {
                "path": [{"alias": "Region", "value": "West"}],
                "tree": [
                    {"key": "n1", "alias": "Region", "value": "West"},
                    {"key": "n2", "alias": "State", "value": "California", "parent": "n1"},
                ],
                "mode": "high",
                "question": "Top sales by state",
                "context": {
                    "measure": {"name": "Sales", "entity": "Orders"},
                    "group_by": [{"name": "State", "entity": "Orders", "grain": None}],
                    "filters": [{"name": "Region", "entity": "Orders", "values": ["West"]}],
                    "top": {"count": 10, "direction": "desc"},
                },
            }
        },
        "map_views": {
            "sales_map": {
                "mode": "polygons",
                "zoom": 2.5,
                "centerLon": -98.5,
                "centerLat": 39.5,
                "clustering": False,
            }
        },
    }
    state.update(overrides)
    return state


@pytest.fixture()
def env() -> tuple[TestClient, BookmarkTestStore, BookmarkService]:
    store = BookmarkTestStore()
    store.register_version("tenant-alpha", "proj-1", "ver-1")
    store.register_version("tenant-alpha", "proj-1", "ver-2")
    store.register_version("tenant-beta", "proj-b", "ver-b1")
    for principal_id in ("alice", "bob", "carol"):
        store.grant_version_read("tenant-alpha", principal_id, "ver-1")
        store.grant_version_read("tenant-alpha", principal_id, "ver-2")
    store.grant_version_read("tenant-beta", "dave", "ver-b1")

    service = BookmarkService(repository=store)
    app = create_app(
        store=cast(Any, store),
        verifier=cast(Any, MultiUserVerifier()),
        allowed_origins=["https://app.dataviz.test"],
        allowed_hosts=["testserver", "localhost"],
        bookmarks=service,
    )
    return TestClient(app), store, service


def test_cross_device_persistence_and_private_cross_user_denial(
    env: tuple[TestClient, BookmarkTestStore, BookmarkService],
) -> None:
    client, _, _ = env
    created = client.post(
        "/api/versions/ver-1/bookmarks",
        headers=_auth("alpha-alice"),
        json={"name": "West Coast Focus", "state": _sample_state()},
    )
    assert created.status_code == 201
    assert created.headers["cache-control"] == "private, no-store"
    body = created.json()
    bookmark_id = body["id"]
    assert bookmark_id.startswith("bm_")
    assert body["is_owner"] is True
    assert body["visibility"] == "private"
    assert body["state"]["analysis"]["tree_1"]["tree"][1]["parent"] == "n1"
    assert body["state"]["map_views"]["sales_map"]["mode"] == "polygons"

    listed_alice = client.get("/api/versions/ver-1/bookmarks", headers=_auth("alpha-alice"))
    assert listed_alice.status_code == 200
    assert [item["id"] for item in listed_alice.json()["items"]] == [bookmark_id]

    listed_bob = client.get("/api/versions/ver-1/bookmarks", headers=_auth("alpha-bob"))
    assert listed_bob.status_code == 200
    assert listed_bob.json()["items"] == []

    assert client.get(f"/api/versions/ver-1/bookmarks/{bookmark_id}", headers=_auth("alpha-bob")).status_code == 403
    assert client.patch(
        f"/api/versions/ver-1/bookmarks/{bookmark_id}",
        headers=_auth("alpha-bob"),
        json={"name": "Hijack"},
    ).status_code == 403
    assert client.post(
        f"/api/versions/ver-1/bookmarks/{bookmark_id}/share",
        headers=_auth("alpha-bob"),
        json={"visibility": "version", "shared_with": []},
    ).status_code == 403
    assert client.delete(f"/api/versions/ver-1/bookmarks/{bookmark_id}", headers=_auth("alpha-bob")).status_code == 403


def test_authorized_sharing_redaction_and_revocation(
    env: tuple[TestClient, BookmarkTestStore, BookmarkService],
) -> None:
    client, store, _ = env
    created = client.post(
        "/api/versions/ver-1/bookmarks",
        headers=_auth("alpha-alice"),
        json={
            "name": "Q4 Review",
            "visibility": "shared",
            "shared_with": ["bob", "alice"],
            "state": _sample_state(),
        },
    )
    assert created.status_code == 201
    bm_id = created.json()["id"]
    assert created.json()["shared_with"] == ["bob"]

    bob_get = client.get(f"/api/versions/ver-1/bookmarks/{bm_id}", headers=_auth("alpha-bob"))
    assert bob_get.status_code == 200
    assert bob_get.json()["is_owner"] is False
    assert bob_get.json()["shared_with"] == []

    assert client.get(f"/api/versions/ver-1/bookmarks/{bm_id}", headers=_auth("alpha-carol")).status_code == 403
    assert client.get("/api/versions/ver-1/bookmarks", headers=_auth("alpha-carol")).json()["items"] == []

    assert client.patch(
        f"/api/versions/ver-1/bookmarks/{bm_id}",
        headers=_auth("alpha-bob"),
        json={"name": "Edited by recipient"},
    ).status_code == 403
    assert client.delete(f"/api/versions/ver-1/bookmarks/{bm_id}", headers=_auth("alpha-bob")).status_code == 403

    shared_version = client.post(
        f"/api/versions/ver-1/bookmarks/{bm_id}/share",
        headers=_auth("alpha-alice"),
        json={"visibility": "version", "shared_with": []},
    )
    assert shared_version.status_code == 200
    assert client.get(f"/api/versions/ver-1/bookmarks/{bm_id}", headers=_auth("alpha-carol")).status_code == 200

    store.revoke_version_read("tenant-alpha", "bob", "ver-1")
    assert client.get(f"/api/versions/ver-1/bookmarks/{bm_id}", headers=_auth("alpha-bob")).status_code == 403
    assert client.get("/api/versions/ver-1/bookmarks", headers=_auth("alpha-bob")).status_code == 403

    revoked = client.post(
        f"/api/versions/ver-1/bookmarks/{bm_id}/share",
        headers=_auth("alpha-alice"),
        json={"visibility": "private", "shared_with": []},
    )
    assert revoked.status_code == 200
    assert client.get(f"/api/versions/ver-1/bookmarks/{bm_id}", headers=_auth("alpha-carol")).status_code == 403


def test_cross_tenant_and_cross_version_isolation(
    env: tuple[TestClient, BookmarkTestStore, BookmarkService],
) -> None:
    client, _, _ = env
    created = client.post(
        "/api/versions/ver-1/bookmarks",
        headers=_auth("alpha-alice"),
        json={"name": "Version 1 view", "visibility": "version", "state": _sample_state()},
    )
    assert created.status_code == 201
    bm_id = created.json()["id"]

    assert client.get(f"/api/versions/ver-2/bookmarks/{bm_id}", headers=_auth("alpha-alice")).status_code == 403
    assert client.get("/api/versions/ver-2/bookmarks", headers=_auth("alpha-alice")).json()["items"] == []
    assert client.delete(f"/api/versions/ver-2/bookmarks/{bm_id}", headers=_auth("alpha-alice")).status_code == 403

    assert client.get(f"/api/versions/ver-1/bookmarks/{bm_id}", headers=_auth("beta-dave")).status_code == 403
    assert client.get(f"/api/versions/ver-b1/bookmarks/{bm_id}", headers=_auth("beta-dave")).status_code == 403
    assert client.get("/api/versions/ver-1/bookmarks", headers=_auth("alpha-expired")).status_code == 403
    assert client.get("/api/versions/ver-1/bookmarks", headers=_auth("alpha-noscope")).status_code == 403


def test_bookmark_validation_rejects_cycles_secrets_and_invalid_sharing(
    env: tuple[TestClient, BookmarkTestStore, BookmarkService],
) -> None:
    client, _, _ = env
    cyclic_state = _sample_state(
        analysis={
            "tree_1": {
                "tree": [
                    {"key": "a", "alias": "Region", "parent": "b"},
                    {"key": "b", "alias": "State", "parent": "a"},
                ]
            }
        }
    )
    assert client.post(
        "/api/versions/ver-1/bookmarks",
        headers=_auth("alpha-alice"),
        json={"name": "Cycle", "state": cyclic_state},
    ).status_code == 400

    unknown_parent = _sample_state(
        analysis={"tree_1": {"tree": [{"key": "a", "alias": "Region", "parent": "missing"}]}}
    )
    assert client.post(
        "/api/versions/ver-1/bookmarks",
        headers=_auth("alpha-alice"),
        json={"name": "Missing parent", "state": unknown_parent},
    ).status_code == 400

    secret_state = _sample_state(parameter_states={"api_key": "leaked"})
    assert client.post(
        "/api/versions/ver-1/bookmarks",
        headers=_auth("alpha-alice"),
        json={"name": "Secret", "state": secret_state},
    ).status_code == 400

    assert client.post(
        "/api/versions/ver-1/bookmarks",
        headers=_auth("alpha-alice"),
        json={"name": "Empty share", "visibility": "shared", "shared_with": [], "state": _sample_state()},
    ).status_code == 400

    assert client.post(
        "/api/versions/ver-1/bookmarks",
        headers=_auth("alpha-alice"),
        json={"name": "Private recipients", "visibility": "private", "shared_with": ["bob"], "state": _sample_state()},
    ).status_code == 400

    assert client.post(
        "/api/versions/ver-1/bookmarks",
        headers=_auth("alpha-alice"),
        json={"name": "Extra", "tenant_id": "spoof", "state": _sample_state()},
    ).status_code == 400


def test_recipient_isolation_owner_revocation_and_tenant_suspension(
    env: tuple[TestClient, BookmarkTestStore, BookmarkService],
) -> None:
    client, store, _ = env

    assert client.post(
        "/api/versions/ver-1/bookmarks",
        headers=_auth("alpha-alice"),
        json={
            "name": "Cross-tenant share",
            "visibility": "shared",
            "shared_with": ["dave"],
            "state": _sample_state(),
        },
    ).status_code == 400

    assert client.post(
        "/api/versions/ver-1/bookmarks",
        headers=_auth("alpha-alice"),
        json={
            "name": "Unauthorized recipient",
            "visibility": "shared",
            "shared_with": ["eve"],
            "state": _sample_state(),
        },
    ).status_code == 400

    created = client.post(
        "/api/versions/ver-1/bookmarks",
        headers=_auth("alpha-alice"),
        json={
            "name": "Team view",
            "visibility": "shared",
            "shared_with": ["bob", "carol"],
            "state": _sample_state(),
        },
    )
    assert created.status_code == 201
    bm_id = created.json()["id"]
    assert client.get(f"/api/versions/ver-1/bookmarks/{bm_id}", headers=_auth("alpha-bob")).status_code == 200
    assert client.get(f"/api/versions/ver-1/bookmarks/{bm_id}", headers=_auth("alpha-carol")).status_code == 200

    narrowed = client.post(
        f"/api/versions/ver-1/bookmarks/{bm_id}/share",
        headers=_auth("alpha-alice"),
        json={"visibility": "shared", "shared_with": ["carol"]},
    )
    assert narrowed.status_code == 200
    assert client.get(f"/api/versions/ver-1/bookmarks/{bm_id}", headers=_auth("alpha-bob")).status_code == 403
    assert client.get(f"/api/versions/ver-1/bookmarks/{bm_id}", headers=_auth("alpha-carol")).status_code == 200

    store.revoke_version_read("tenant-alpha", "bob", "ver-1")
    assert client.post(
        f"/api/versions/ver-1/bookmarks/{bm_id}/share",
        headers=_auth("alpha-alice"),
        json={"visibility": "shared", "shared_with": ["bob"]},
    ).status_code == 400

    store.revoke_version_read("tenant-alpha", "alice", "ver-1")
    assert client.get("/api/versions/ver-1/bookmarks", headers=_auth("alpha-alice")).status_code == 403
    assert client.get(f"/api/versions/ver-1/bookmarks/{bm_id}", headers=_auth("alpha-alice")).status_code == 403
    assert client.patch(
        f"/api/versions/ver-1/bookmarks/{bm_id}",
        headers=_auth("alpha-alice"),
        json={"name": "After revoke"},
    ).status_code == 403
    assert client.delete(f"/api/versions/ver-1/bookmarks/{bm_id}", headers=_auth("alpha-alice")).status_code == 403
    assert client.post(
        "/api/versions/ver-1/bookmarks",
        headers=_auth("alpha-alice"),
        json={"name": "New after revoke", "state": _sample_state()},
    ).status_code == 403

    store.suspend_tenant("tenant-alpha")
    assert client.get(f"/api/versions/ver-1/bookmarks/{bm_id}", headers=_auth("alpha-carol")).status_code == 403
    assert client.get("/api/versions/ver-1/bookmarks", headers=_auth("alpha-carol")).status_code == 403

    dave_created = client.post(
        "/api/versions/ver-b1/bookmarks",
        headers=_auth("beta-dave"),
        json={"name": "Beta unaffected", "state": _sample_state()},
    )
    assert dave_created.status_code == 201


def test_bookmark_concurrency_quota_and_atomic_partial_update() -> None:
    store = InMemoryBookmarkRepository()
    store.register_version("tenant-alpha", "proj-1", "ver-1")
    store.grant_version_read("tenant-alpha", "alice", "ver-1")
    store.grant_version_read("tenant-alpha", "bob", "ver-1")
    service = BookmarkService(repository=store, max_per_owner_version=5)
    alice = Principal(
        id="alice",
        tenant_id="tenant-alpha",
        issuer="https://auth.dataviz.test",
        audiences=frozenset({"dataviz-api"}),
        scopes=frozenset({Scope.READ}),
        expires_at=datetime.now(UTC) + timedelta(hours=1),
    )

    worker_count = 16
    barrier = threading.Barrier(worker_count)
    created_ids: list[str] = []
    limit_errors = 0
    guard = threading.Lock()

    def worker(idx: int) -> None:
        nonlocal limit_errors
        barrier.wait()
        try:
            view = service.create_bookmark(
                alice,
                "ver-1",
                name=f"Concurrent {idx}",
                state=_sample_state(),
            )
            with guard:
                created_ids.append(view.id)
        except BookmarkLimitError:
            with guard:
                limit_errors += 1

    threads = [threading.Thread(target=worker, args=(i,)) for i in range(worker_count)]
    for thread in threads:
        thread.start()
    for thread in threads:
        thread.join()

    assert len(created_ids) == 5
    assert limit_errors == worker_count - 5
    assert len(service.list_bookmarks(alice, "ver-1")) == 5

    target_id = created_ids[0]
    service.share_bookmark(alice, "ver-1", target_id, visibility="shared", shared_with=["bob"])

    for iteration in range(10):
        service.share_bookmark(alice, "ver-1", target_id, visibility="shared", shared_with=["bob"])
        pair_barrier = threading.Barrier(2)
        errors: list[Exception] = []

        def run_rename(tag: int) -> None:
            pair_barrier.wait()
            try:
                service.update_bookmark(alice, "ver-1", target_id, name=f"Renamed {tag}")
            except Exception as exc:
                errors.append(exc)

        def run_revoke() -> None:
            pair_barrier.wait()
            try:
                service.share_bookmark(alice, "ver-1", target_id, visibility="private", shared_with=[])
            except Exception as exc:
                errors.append(exc)

        t1 = threading.Thread(target=run_rename, args=(iteration,))
        t2 = threading.Thread(target=run_revoke)
        t1.start()
        t2.start()
        t1.join()
        t2.join()

        assert errors == []
        final = service.get_bookmark(alice, "ver-1", target_id)
        assert final.name == f"Renamed {iteration}"
        assert final.visibility == "private"
        assert final.shared_with == ()


def test_bookmark_bounded_state_and_patch_validation(
    env: tuple[TestClient, BookmarkTestStore, BookmarkService],
) -> None:
    client, _, _ = env

    invalid_states = [
        _sample_state(slicer_values={"region": "West\x00East"}),
        _sample_state(parameter_states={"huge": 1 << 80}),
        _sample_state(
            active_filters={
                "region": {
                    "filter_id": "region",
                    "target_field": "Region",
                    "operator": "equals",
                    "unexpected_extra": "bad",
                }
            }
        ),
        _sample_state(
            active_selections={
                "sel": {
                    "selection_id": "s1",
                    "source_visual_id": "v1",
                    "target_field": "Region",
                    "selected_values": ["West"],
                    "extra": True,
                }
            }
        ),
        _sample_state(
            active_drills={
                "d1": {
                    "drill_id": "d1",
                    "target_visual_id": "v1",
                    "hierarchy_levels": ["Region", "State"],
                    "current_level_index": 2,
                }
            }
        ),
        _sample_state(
            navigator_mark_selections={
                "m1": {"fieldRef": "Region", "value": "West", "extra": 1}
            }
        ),
        _sample_state(
            map_views={
                "sales_map": {
                    "mode": "polygons",
                    "zoom": 2.5,
                    "centerLon": -98.5,
                    "center_lon": -98.5,
                    "centerLat": 39.5,
                    "clustering": False,
                }
            }
        ),
        _sample_state(
            analysis={
                "tree_1": {
                    "context": {
                        "measure": {"name": "Sales", "entity": "Orders", "extra": "bad"},
                        "group_by": [],
                        "filters": [],
                        "top": None,
                    }
                }
            }
        ),
        _sample_state(
            parameter_states={f"p{i}": "x" * 900 for i in range(30)}
        ),
    ]
    for bad_state in invalid_states:
        assert client.post(
            "/api/versions/ver-1/bookmarks",
            headers=_auth("alpha-alice"),
            json={"name": "Bad State", "state": bad_state},
        ).status_code == 400

    assert client.post(
        "/api/versions/ver-1/bookmarks",
        headers=_auth("alpha-alice"),
        json={
            "name": "Owner in private share",
            "visibility": "private",
            "shared_with": ["alice"],
            "state": _sample_state(),
        },
    ).status_code == 400

    oversized_body = '{"name":"Big","state":{"target_page_id":"' + ("a" * MAX_BOOKMARK_BODY_BYTES) + '"}}'
    assert client.post(
        "/api/versions/ver-1/bookmarks",
        headers={**_auth("alpha-alice"), "Content-Type": "application/json"},
        content=oversized_body,
    ).status_code == 413

    assert client.get("/api/versions/ver-1/bookmarks?limit=0", headers=_auth("alpha-alice")).status_code == 400
    assert client.get("/api/versions/ver-1/bookmarks?limit=101", headers=_auth("alpha-alice")).status_code == 400
    assert client.get("/api/versions/ver-1/bookmarks?limit=-1", headers=_auth("alpha-alice")).status_code == 400

    created = client.post(
        "/api/versions/ver-1/bookmarks",
        headers=_auth("alpha-alice"),
        json={"name": "Valid", "description": "Initial", "state": _sample_state()},
    )
    assert created.status_code == 201
    bm_id = created.json()["id"]

    assert client.patch(
        f"/api/versions/ver-1/bookmarks/{bm_id}",
        headers=_auth("alpha-alice"),
        json={},
    ).status_code == 400
    for field in ("name", "visibility", "shared_with", "state"):
        assert client.patch(
            f"/api/versions/ver-1/bookmarks/{bm_id}",
            headers=_auth("alpha-alice"),
            json={field: None},
        ).status_code == 400

    cleared = client.patch(
        f"/api/versions/ver-1/bookmarks/{bm_id}",
        headers=_auth("alpha-alice"),
        json={"description": None},
    )
    assert cleared.status_code == 200
    assert cleared.json()["description"] is None


def test_bookmark_query_params_auth_c1_controls_and_partial_visibility_transitions(
    env: tuple[TestClient, BookmarkTestStore, BookmarkService],
) -> None:
    client, store, _ = env

    assert client.get("/api/versions/ver-1/bookmarks").status_code == 401
    assert client.get("/api/versions/ver-1/bookmarks", headers=_auth("unknown")).status_code == 401
    assert client.get("/api/versions/ver-1/bookmarks?include_shared=yes", headers=_auth("alpha-alice")).status_code == 400
    assert client.get("/api/versions/ver-1/bookmarks?limit=1&limit=2", headers=_auth("alpha-alice")).status_code == 400
    assert client.get("/api/versions/ver-1/bookmarks?unknown=1", headers=_auth("alpha-alice")).status_code == 400

    for bad_payload in (
        {"name": "Bad\x85Name", "state": _sample_state()},
        {"name": "Valid", "description": "Line\x85Break", "state": _sample_state()},
        {"name": "Valid", "visibility": "shared", "shared_with": ["bob\x85"], "state": _sample_state()},
        {"name": "Valid", "state": _sample_state(slicer_values={"region": "West\x85"})},
    ):
        assert client.post(
            "/api/versions/ver-1/bookmarks",
            headers=_auth("alpha-alice"),
            json=bad_payload,
        ).status_code == 400

    first = client.post(
        "/api/versions/ver-1/bookmarks",
        headers=_auth("alpha-alice"),
        json={"name": "Alice Shared", "visibility": "version", "state": _sample_state()},
    )
    assert first.status_code == 201
    first_id = first.json()["id"]

    second = client.post(
        "/api/versions/ver-1/bookmarks",
        headers=_auth("alpha-bob"),
        json={"name": "Bob Private", "state": _sample_state()},
    )
    assert second.status_code == 201
    second_id = second.json()["id"]

    bob_all = client.get("/api/versions/ver-1/bookmarks", headers=_auth("alpha-bob"))
    assert bob_all.status_code == 200
    assert {item["id"] for item in bob_all.json()["items"]} == {first_id, second_id}

    bob_own = client.get("/api/versions/ver-1/bookmarks?include_shared=false", headers=_auth("alpha-bob"))
    assert bob_own.status_code == 200
    assert [item["id"] for item in bob_own.json()["items"]] == [second_id]

    bob_limited = client.get("/api/versions/ver-1/bookmarks?limit=1", headers=_auth("alpha-bob"))
    assert bob_limited.status_code == 200
    assert len(bob_limited.json()["items"]) == 1

    assert client.patch(
        f"/api/versions/ver-1/bookmarks/{second_id}",
        headers=_auth("alpha-bob"),
        json={"visibility": "shared"},
    ).status_code == 400
    assert client.patch(
        f"/api/versions/ver-1/bookmarks/{second_id}",
        headers=_auth("alpha-bob"),
        json={"shared_with": ["alice"]},
    ).status_code == 400
    assert client.patch(
        f"/api/versions/ver-1/bookmarks/{second_id}",
        headers=_auth("alpha-alice"),
        json={"visibility": "shared"},
    ).status_code == 403

    shared = client.patch(
        f"/api/versions/ver-1/bookmarks/{second_id}",
        headers=_auth("alpha-bob"),
        json={"visibility": "shared", "shared_with": ["carol"]},
    )
    assert shared.status_code == 200
    assert shared.json()["shared_with"] == ["carol"]

    store.revoke_version_read("tenant-alpha", "carol", "ver-1")
    renamed = client.patch(
        f"/api/versions/ver-1/bookmarks/{second_id}",
        headers=_auth("alpha-bob"),
        json={"name": "Still Editable"},
    )
    assert renamed.status_code == 200
    assert renamed.json()["name"] == "Still Editable"
    assert client.get(f"/api/versions/ver-1/bookmarks/{second_id}", headers=_auth("alpha-carol")).status_code == 403

    privatized = client.patch(
        f"/api/versions/ver-1/bookmarks/{second_id}",
        headers=_auth("alpha-bob"),
        json={"visibility": "private"},
    )
    assert privatized.status_code == 200
    assert privatized.json()["visibility"] == "private"
    assert privatized.json()["shared_with"] == []
