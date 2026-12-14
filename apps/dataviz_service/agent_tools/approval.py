
from __future__ import annotations

from typing import Protocol

from apps.dataviz_service import rust_domain_core
from apps.dataviz_service.contracts import SanitizedServiceError, Version


class ApprovalError(SanitizedServiceError):

    def __init__(self, message: str) -> None:
        super().__init__(message, status_code=409, error_code="APPROVAL_REJECTED")


class AgentProposalApprovalRepository(Protocol):
    def approve_agent_proposal_to_draft(
        self,
        tenant_id: str,
        proposal_id: str,
        *,
        approver_id: str,
        confirm_destructive: bool = False,
        confirm_high_cost: bool = False,
    ) -> Version: ...


def _py_validate_approval(
    proposal_id: str,
    *,
    tenant_id: str,
    approver_id: str,
    confirm_destructive: bool,
    confirm_high_cost: bool,
) -> dict[str, str]:
    if not isinstance(tenant_id, str) or not tenant_id.strip():
        raise ApprovalError("tenant_id is required")
    if not isinstance(proposal_id, str) or not proposal_id.strip():
        raise ApprovalError("proposal_id is required")
    if not isinstance(approver_id, str) or not approver_id.strip():
        raise ApprovalError("approver_id is required")
    if not isinstance(confirm_destructive, bool):
        raise TypeError("confirm_destructive must be a bool")
    if not isinstance(confirm_high_cost, bool):
        raise TypeError("confirm_high_cost must be a bool")
    return {
        "tenant_id": tenant_id.strip(),
        "proposal_id": proposal_id.strip(),
        "approver_id": approver_id.strip(),
    }


def _py_check_approval_transition(current_status: str, target_status: str) -> None:
    if current_status not in ("pending", "approved", "rejected"):
        raise ApprovalError(f"invalid proposal status: {current_status!r}")
    if target_status not in ("approved", "rejected"):
        raise ApprovalError(f"invalid target proposal status: {target_status!r}")
    if current_status != "pending":
        raise ApprovalError(f"cannot transition proposal from {current_status} to {target_status}")


def _check_approval_transition(current_status: str, target_status: str) -> None:
    rust_domain_core.dispatch(
        "agent_check_approval_transition",
        lambda: {"current_status": current_status, "target_status": target_status},
        lambda: _py_check_approval_transition(current_status, target_status),
        rust_domain_core.none_result,
    )


def approve_proposal(
    repository: AgentProposalApprovalRepository,
    proposal_id: str,
    *,
    tenant_id: str,
    approver_id: str,
    confirm_destructive: bool = False,
    confirm_high_cost: bool = False,
) -> Version:
    validated = rust_domain_core.dispatch(
        "agent_validate_approval",
        lambda: {
            "tenant_id": tenant_id if isinstance(tenant_id, str) else None,
            "proposal_id": proposal_id if isinstance(proposal_id, str) else None,
            "approver_id": approver_id if isinstance(approver_id, str) else None,
            "confirm_destructive_is_bool": isinstance(confirm_destructive, bool),
            "confirm_high_cost_is_bool": isinstance(confirm_high_cost, bool),
        },
        lambda: _py_validate_approval(
            proposal_id,
            tenant_id=tenant_id,
            approver_id=approver_id,
            confirm_destructive=confirm_destructive,
            confirm_high_cost=confirm_high_cost,
        ),
        rust_domain_core.mapping_result,
    )
    try:
        return repository.approve_agent_proposal_to_draft(
            validated["tenant_id"],
            validated["proposal_id"],
            approver_id=validated["approver_id"],
            confirm_destructive=confirm_destructive,
            confirm_high_cost=confirm_high_cost,
        )
    except SanitizedServiceError:
        raise
    except Exception as exc:
        raise ApprovalError("Agent proposal approval failed.") from exc

__all__ = ["AgentProposalApprovalRepository", "ApprovalError", "approve_proposal"]
