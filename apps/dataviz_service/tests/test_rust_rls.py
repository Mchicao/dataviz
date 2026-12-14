from __future__ import annotations

import json
import logging
import subprocess
from pathlib import Path
from typing import Any

import pytest

from apps.dataviz_service.security import rls as rls_module
from apps.dataviz_service.security import rust_rls
from apps.dataviz_service.security.rls import (
    RLSContractError,
    RLSContractValidator,
    RLSRoleContract,
)
from apps.dataviz_service.security.rust_rls import (
    BINARY_ENV,
    MODE_ENV,
    PROTOCOL,
    RustServiceRLSError,
)
from core.rust_binary import workspace_binary

REPO_ROOT = Path(__file__).resolve().parents[3]
RELEASE_BINARY = (
    workspace_binary("dataviz-service-rls")
)

VALID_ROLE_CASES = [
    ("viewer", "orders", "  [TENANT_ID] = 'tenant-alpha'  ", "tenant_id", "tenant-alpha"),
    ("dax_role", "sales", "USERPRINCIPALNAME() = [Tenant_Key]", "tenant_key", "t-001"),
    ("quoted_col", "ledger", '"org_id" = \'org-9\' AND true_flag = 1', "org_id", "org-9"),
    ("backtick_col", "events", "`tenant_id` = 't1' AND 'a'='a'", "tenant_id", "t1"),
]

REJECTED_ROLE_CASES = [
    ("viewer", "orders", "tenant_id = 't1'", "tenant_id", "", "Expected tenant ID must not be empty."),
    ("viewer", "orders", "tenant_id = 't1'", "tenant_id", "   ", "Expected tenant ID must not be empty."),
    ("viewer", "orders", "   ", "tenant_id", "t1", "RLS role 'viewer' filter expression cannot be empty."),
    ("viewer", "orders", "tenant_id = 't1\x00'", "tenant_id", "t1", "Null bytes in RLS filter expression are forbidden."),
    ("viewer", "orders", "tenant_id = 't1' OR 1=1", "tenant_id", "t1", "RLS role 'viewer' contains illegal bypass predicate."),
    ("viewer", "orders", "tenant_id = 't1' OR 0 = 0", "tenant_id", "t1", "RLS role 'viewer' contains illegal bypass predicate."),
    ("viewer", "orders", "tenant_id = 't1' OR 42 = 99", "tenant_id", "t1", "RLS role 'viewer' contains illegal bypass predicate."),
    ("viewer", "orders", "tenant_id = 't1' OR TRUE", "tenant_id", "t1", "RLS role 'viewer' contains illegal bypass predicate."),
    ("viewer", "orders", "tenant_id = 't1' OR true()", "tenant_id", "t1", "RLS role 'viewer' contains illegal bypass predicate."),
    ("viewer", "orders", "x'a'='a'x AND tenant_id = 't1'", "tenant_id", "t1", "RLS role 'viewer' contains illegal bypass predicate."),
    ("viewer", "orders", "tenant_id = 't1' -- bypass", "tenant_id", "t1", "RLS role 'viewer' contains illegal bypass predicate."),
    ("viewer", "orders", "tenant_id = 't1' \x2f\x2a bypass \x2a\x2f", "tenant_id", "t1", "RLS role 'viewer' contains illegal bypass predicate."),
    ("viewer", "orders", "tenant_id = 't1' \x2f\x2f bypass", "tenant_id", "t1", "RLS role 'viewer' contains illegal bypass predicate."),
    ("viewer", "orders", "region = 'west'", "tenant_id", "t1", "RLS role 'viewer' must reference tenant column 'tenant_id'."),
]

VALID_SQL_CASES = [
    ("  tenant_id = 't1'  ", "tenant_id", "tenant_id = 't1'"),
    ("  [TENANT_ID] = @tenant  ", "tenant_id", "[TENANT_ID] = @tenant"),
    ('  "dbo"."orders"."Tenant_Id" = \'t1\'  ', "tenant_id", '"dbo"."orders"."Tenant_Id" = \'t1\''),
    ("  `org_id` = 'o1' AND true_flag = 1  ", "org_id", "`org_id` = 'o1' AND true_flag = 1"),
    ("tenant_id = 't1\x00'", "tenant_id", "tenant_id = 't1\x00'"),
]

REJECTED_SQL_CASES: list[tuple[Any, str, str]] = [
    ("", "tenant_id", "SQL predicate must not be empty."),
    ("   ", "tenant_id", "SQL predicate must not be empty."),
    (None, "tenant_id", "SQL predicate must not be empty."),
    (123, "tenant_id", "SQL predicate must not be empty."),
    ("tenant_id = 't1' OR 1 = 1", "tenant_id", "Bypass pattern (1=1 \x2f comments) detected in SQL RLS predicate."),
    ("tenant_id = 't1' OR TRUE", "tenant_id", "Bypass pattern (1=1 \x2f comments) detected in SQL RLS predicate."),
    ("tenant_id = 't1' -- comment", "tenant_id", "Bypass pattern (1=1 \x2f comments) detected in SQL RLS predicate."),
    ("tenant_id = 't1' \x2f\x2a comment \x2a\x2f", "tenant_id", "Bypass pattern (1=1 \x2f comments) detected in SQL RLS predicate."),
    ("tenant_id = 't1' \x2f\x2f comment", "tenant_id", "Bypass pattern (1=1 \x2f comments) detected in SQL RLS predicate."),
    ("org_id = 't1'", "tenant_id", "SQL predicate must filter by 'tenant_id'."),
    ("[org_id] = 't1'", "[tenant_id]", "SQL predicate must filter by '[tenant_id]'."),
]


@pytest.fixture
def release_binary(monkeypatch: pytest.MonkeyPatch) -> Path:
    assert RELEASE_BINARY.is_file(), f"Missing release binary at {RELEASE_BINARY}"
    monkeypatch.setenv(BINARY_ENV, str(RELEASE_BINARY))
    return RELEASE_BINARY


@pytest.mark.parametrize("mode", ["python", "shadow", "rust"])
def test_role_contract_parity_and_warnings_across_modes(
    monkeypatch: pytest.MonkeyPatch,
    caplog: pytest.LogCaptureFixture,
    release_binary: Path,
    mode: str,
) -> None:
    monkeypatch.setenv(MODE_ENV, mode)
    for role_name, table_name, expr, tenant_col, expected_tenant in VALID_ROLE_CASES:
        contract = RLSRoleContract(
            role_name=role_name,
            table_name=table_name,
            filter_expression=expr,
            tenant_key_column=tenant_col,
        )
        assert RLSContractValidator.validate_role_contract(contract, expected_tenant) is None

    for role_name, table_name, expr, tenant_col, expected_tenant, expected_msg in REJECTED_ROLE_CASES:
        contract = RLSRoleContract(
            role_name=role_name,
            table_name=table_name,
            filter_expression=expr,
            tenant_key_column=tenant_col,
        )
        with caplog.at_level(logging.WARNING, logger=rls_module.logger.name):
            caplog.clear()
            with pytest.raises(RLSContractError) as exc_info:
                RLSContractValidator.validate_role_contract(contract, expected_tenant)
        assert exc_info.value.message == expected_msg
        assert exc_info.value.status_code == 400
        assert exc_info.value.error_code == "RLS_CONTRACT_VIOLATION"
        expects_warning = any(
            token in expected_msg
            for token in ("Null bytes", "illegal bypass predicate", "must reference tenant column")
        )
        assert bool(caplog.records) is expects_warning


@pytest.mark.parametrize("mode", ["python", "shadow", "rust"])
def test_sql_predicate_parity_across_modes(
    monkeypatch: pytest.MonkeyPatch,
    caplog: pytest.LogCaptureFixture,
    release_binary: Path,
    mode: str,
) -> None:
    monkeypatch.setenv(MODE_ENV, mode)
    for predicate, tenant_col, expected in VALID_SQL_CASES:
        assert RLSContractValidator.validate_sql_tenant_predicate(predicate, tenant_col) == expected

    for predicate, tenant_col, expected_msg in REJECTED_SQL_CASES:
        with caplog.at_level(logging.WARNING, logger=rls_module.logger.name):
            caplog.clear()
            with pytest.raises(RLSContractError) as exc_info:
                RLSContractValidator.validate_sql_tenant_predicate(predicate, tenant_col)
        assert exc_info.value.message == expected_msg
        assert exc_info.value.status_code == 400
        assert exc_info.value.error_code == "RLS_CONTRACT_VIOLATION"
        assert bool(caplog.records) is ("Bypass pattern" in expected_msg)


def test_ambient_mode_runs_cleanly_for_core_contracts() -> None:
    contract = RLSRoleContract(
        role_name="ambient_role",
        table_name="orders",
        filter_expression="[tenant_id] = 't-ambient'",
        tenant_key_column="tenant_id",
    )
    assert RLSContractValidator.validate_role_contract(contract, "t-ambient") is None
    assert (
        RLSContractValidator.validate_sql_tenant_predicate("  [tenant_id] = 't-ambient'  ")
        == "[tenant_id] = 't-ambient'"
    )


def test_bridge_and_binary_enforce_json_and_byte_budgets(
    monkeypatch: pytest.MonkeyPatch, release_binary: Path
) -> None:
    monkeypatch.setattr(rust_rls, "MAX_REQUEST_BYTES", 64)
    monkeypatch.setenv(MODE_ENV, "rust")
    with pytest.raises(RustServiceRLSError, match="request budget"):
        RLSContractValidator.validate_sql_tenant_predicate("tenant_id = '" + ("a" * 128) + "'")

    monkeypatch.setattr(rust_rls, "MAX_REQUEST_BYTES", 16 * 1024 * 1024)
    monkeypatch.setattr(rust_rls, "MAX_RESPONSE_BYTES", 32)
    with pytest.raises(RustServiceRLSError, match="budget"):
        RLSContractValidator.validate_sql_tenant_predicate("tenant_id = '" + ("a" * 64) + "'")

    for bad_input in [
        b'{"protocol":"dataviz.service_rls.v1","op":"validate_sql_tenant_predicate","sql_predicate":"tenant_id = \'a\'","tenant_column":"tenant_id","op":"validate_sql_tenant_predicate"}',
        b'{"protocol":"dataviz.service_rls.v1","op":"validate_sql_tenant_predicate","sql_predicate":"tenant_id = \'a\'","tenant_column":"tenant_id"}trailing',
        b'{"protocol":"dataviz.service_rls.v1","op":"validate_sql_tenant_predicate","sql_predicate":NaN,"tenant_column":"tenant_id"}',
        b'{"protocol":"dataviz.service_rls.v1","op":"validate_sql_tenant_predicate","sql_predicate":1e500,"tenant_column":"tenant_id"}',
        b'{"protocol":"dataviz.service_rls.v1","op":"validate_sql_tenant_predicate","tenant_column":"tenant_id","sql_predicate":'
        + (b"[" * 70)
        + b"1"
        + (b"]" * 70)
        + b"}",
    ]:
        proc = subprocess.run(
            [str(release_binary)],
            input=bad_input,
            capture_output=True,
            check=False,
            timeout=5,
        )
        assert proc.returncode == 0
        payload = json.loads(proc.stdout.decode("utf-8"))
        assert payload["protocol"] == PROTOCOL
        assert payload["status"] == "rejected"
