from __future__ import annotations

import pytest

from apps.dataviz_service.contracts import AccessDeniedError
from apps.dataviz_service.tests import test_retention_replay as replay
from apps.dataviz_service.tests.test_retention_replay import (
    proposal_row,
    proposal_sha256,
    seed_proposal,
)

store = replay.store


def test_reject_rechecks_author_inside_the_decision_transaction(store) -> None:
    item = seed_proposal(store, "pending")
    with store.transaction("tenant") as cursor:
        cursor.execute("DELETE FROM permission_assignments WHERE principal_id='human'")
    with pytest.raises(AccessDeniedError):
        store.reject_agent_proposal("tenant", "project", "proposal", principal_id="human",
                                    expected_sha256=proposal_sha256(item))
    assert proposal_row(store)["status"] == "pending"
    assert any("pg_advisory_xact_lock" in statement for statement in store.statements)

    with store.transaction("tenant") as cursor:
        cursor.execute("INSERT INTO permission_assignments VALUES ('tenant','human','project','project','author')")
    assert store.reject_agent_proposal("tenant", "project", "proposal", principal_id="human",
        expected_sha256=proposal_sha256(item)) == {"proposal_id": "proposal", "status": "rejected"}
    assert proposal_row(store)["status"] == "rejected"
