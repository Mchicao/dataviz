
from __future__ import annotations

import sys
from unittest.mock import MagicMock

import pytest

from apps.dataviz_service.runtime.connectors.target_sources import (
    TARGET_EXCEL,
    TARGET_JSON,
    TARGET_POSTGRESQL,
    TARGET_SOURCE_CONTRACTS,
)
from core import db_connector, query_executor
from core.connectors import (
    EXCEL_CAPABILITY_CONTRACT,
    JSON_CAPABILITY_CONTRACT,
    POSTGRESQL_CAPABILITY_CONTRACT,
    LocalExcelConnector,
    LocalJsonConnector,
    PostgresConfig,
    PostgresConnector,
)
from core.contracts.connector import (
    AuthKind,
    CapabilitySupport,
    CredentialRef,
)
from core.security.credential_safety import REDACTED, sanitize_text


def test_truthful_capability_declarations_match_canonical_runtime() -> None:
    assert POSTGRESQL_CAPABILITY_CONTRACT is PostgresConnector.CAPABILITIES
    assert EXCEL_CAPABILITY_CONTRACT is LocalExcelConnector.CAPABILITIES
    assert JSON_CAPABILITY_CONTRACT is LocalJsonConnector.CAPABILITIES

    assert POSTGRESQL_CAPABILITY_CONTRACT.implementation is CapabilitySupport.SUPPORTED
    assert EXCEL_CAPABILITY_CONTRACT.implementation is CapabilitySupport.SUPPORTED
    assert JSON_CAPABILITY_CONTRACT.implementation is CapabilitySupport.SUPPORTED

    assert TARGET_POSTGRESQL is POSTGRESQL_CAPABILITY_CONTRACT
    assert TARGET_EXCEL is EXCEL_CAPABILITY_CONTRACT
    assert TARGET_JSON is JSON_CAPABILITY_CONTRACT
    assert TARGET_SOURCE_CONTRACTS["postgresql"] is POSTGRESQL_CAPABILITY_CONTRACT
    assert TARGET_SOURCE_CONTRACTS["excel"] is EXCEL_CAPABILITY_CONTRACT
    assert TARGET_SOURCE_CONTRACTS["json"] is JSON_CAPABILITY_CONTRACT


def test_unsupported_connectors_stay_strictly_unsupported() -> None:
    supported_ids = {"csv", "parquet", "postgresql", "excel", "json"}
    for connector_id, contract in TARGET_SOURCE_CONTRACTS.items():
        if connector_id in supported_ids:
            assert contract.implementation is CapabilitySupport.SUPPORTED
        else:
            assert contract.implementation is CapabilitySupport.UNSUPPORTED
            assert contract.query.support is CapabilitySupport.UNSUPPORTED
            assert contract.pushdown.supported is False
            assert contract.execution_modes == ()
            assert contract.streaming_row_chunkable is False
            assert contract.cancelable is False
            assert contract.native_rls is False


def test_quarantined_query_executor_rejects_unsafe_and_dml_sql() -> None:
    unsafe_queries = [
        "DROP TABLE users",
        "TRUNCATE TABLE logs",
        "DELETE FROM orders WHERE id = 1",
        "INSERT INTO accounts (id, balance) VALUES (1, 1000)",
        "UPDATE settings SET debug = 1",
        "ALTER TABLE users ADD COLUMN secret text",
        "CREATE TABLE backdoor (cmd text)",
        "GRANT ALL PRIVILEGES ON DATABASE prod TO attacker",
        "SELECT 1; DROP TABLE users;",
        "SELECT 1; SELECT 2;",
        "",
        "   ",
        ";",
    ]
    for sql in unsafe_queries:
        result = query_executor.execute_query(sql, {})
        assert result["status"] == "error", f"Should have failed: {sql}"
        assert result["error"] in {"read_only_violation", "query_not_allowed"}
        assert len(result["diagnostics"]) > 0


def test_driver_error_sanitization_across_all_legacy_surfaces() -> None:
    leak_examples = [
        "psycopg2.OperationalError: password authentication failed for user 'sa' password=SecretPass123!",
        "pyodbc.Error: [08001] DRIVER={ODBC Driver 17};SERVER=10.0.0.1;UID=admin;PWD=SuperSecretPassword;",
        "HTTP 401 Unauthorized: Authorization: Bearer eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.tokendata",
        "Connection failed: user=postgres password=hunter2 dbname=prod host=db.internal.net",
    ]

    for leak in leak_examples:
        sanitized, report = sanitize_text(leak)
        assert "SecretPass123!" not in sanitized
        assert "SuperSecretPassword" not in sanitized
        assert "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.tokendata" not in sanitized
        assert "hunter2" not in sanitized
        assert REDACTED in sanitized
        assert report.redactions > 0

    err = db_connector.ConnectorError(
        "Login failed: PWD=MySecretPassword123;",
        backend="sqlserver",
        operation="connect",
    )
    assert "MySecretPassword123" not in str(err)
    assert REDACTED in str(err)

    cfg = {
        "server": "localhost",
        "database": "db",
        "username": "sa",
        "password": "SecretPassword999",
        "driver": "sqlserver",
    }
    mock_conn_cls = MagicMock()
    mock_conn_cls.return_value.__enter__.side_effect = RuntimeError(
        "Failed with PWD=SecretPassword999 connection string"
    )
    with pytest.MonkeyPatch.context() as mp:
        mp.setattr(db_connector, "DatabaseConnector", mock_conn_cls)
        ok, msg = db_connector.test_connection(cfg)
        assert ok is False
        assert "SecretPassword999" not in msg
        assert REDACTED in msg

    def fake_failing_query(q: str, c: dict) -> dict:
        raise RuntimeError("Driver error with password=LeakedSecretKey42")

    with pytest.MonkeyPatch.context() as mp:
        mp.setattr(query_executor, "execute_query", fake_failing_query)
        _, _, errors = db_connector.connect_with_fallback(cfg, ["redshift"])
        assert len(errors) == 1
        assert "LeakedSecretKey42" not in errors[0]["message"]
        assert REDACTED in errors[0]["message"]

    mock_psycopg2 = MagicMock()
    mock_psycopg2.connect.side_effect = RuntimeError(
        "psycopg2: password=LeakedDbPassword123 could not connect"
    )
    with pytest.MonkeyPatch.context() as mp:
        mp.setitem(sys.modules, "psycopg2", mock_psycopg2)
        res = query_executor.execute_query("SELECT 1", {"password": "LeakedDbPassword123"})
        assert res["status"] == "error"
        assert "LeakedDbPassword123" not in res["message"]
        assert "LeakedDbPassword123" not in res["diagnostics"][0]["message"]
        assert REDACTED in res["message"]


def test_credential_ref_remains_strictly_opaque() -> None:
    invalid_refs = [
        "secret password",
        "password=hunter2",
        "postgres://admin:s3cret@localhost:5432/db",
        "Server=db;Password=secret;",
        "api:key",
        "user@domain",
        "",
    ]
    for bad in invalid_refs:
        with pytest.raises(ValueError):
            CredentialRef(bad)

    valid_ref = CredentialRef("creds/postgres/tenant-a")
    assert valid_ref.value == "creds/postgres/tenant-a"
    assert valid_ref.to_dict() == {"value": "creds/postgres/tenant-a"}

    cfg = PostgresConfig(
        host="localhost",
        port=5432,
        database="analytics",
        username="app_user",
        credential_ref=valid_ref,
    )
    connector = PostgresConnector(cfg)
    assert not hasattr(cfg, "password")
    assert not hasattr(connector, "_password")
    assert connector.CAPABILITIES.auth.allows(AuthKind.PASSWORD_REF)


def test_canonical_paths_have_no_silent_fallback_between_redshift_and_postgres() -> None:
    assert PostgresConnector.kind == "postgresql"
    assert PostgresConnector.CAPABILITIES.connector_id == "postgresql"

    with pytest.raises(TypeError):
        PostgresConnector({"driver": "redshift"})

    assert not hasattr(PostgresConnector, "suggest_fallback_drivers")
