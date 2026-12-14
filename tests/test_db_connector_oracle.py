
from collections.abc import Callable

import pytest

from core import query_executor
from core.db_connector import (
    DatabaseConfig,
    DatabaseDriver,
    connect_with_fallback,
    suggest_fallback_drivers,
)

BASE_CONFIG = {
    "server": "localhost",
    "database": "ORCL",
    "username": "scott",
    "password": "tiger",
}

_SUCCESS_RESULT: dict = {"status": "success", "columns": [], "data": [], "row_count": 0}


class TestOracleFromDict:
    def test_accepts_aliases_case_insensitive(self) -> None:
        for alias in ("oracle", "Oracle DB", "ORACLEDB", " oracledb "):
            config = DatabaseConfig.from_dict({**BASE_CONFIG, "driver": alias})
            assert config.driver is DatabaseDriver.ORACLE

    def test_default_port_is_1521(self) -> None:
        config = DatabaseConfig.from_dict({**BASE_CONFIG, "driver": "oracledb"})
        assert config.port == 1521


class TestSuggestFallbackDrivers:
    def test_redshift_and_postgresql_are_mutual(self) -> None:
        assert suggest_fallback_drivers(DatabaseDriver.REDSHIFT) == [
            DatabaseDriver.POSTGRESQL
        ]
        assert suggest_fallback_drivers(DatabaseDriver.POSTGRESQL) == [
            DatabaseDriver.REDSHIFT
        ]

    def test_sqlserver_and_oracle_have_no_fallback(self) -> None:
        assert suggest_fallback_drivers(DatabaseDriver.SQLSERVER) == []
        assert suggest_fallback_drivers(DatabaseDriver.ORACLE) == []


def _patch_execute(
    monkeypatch: pytest.MonkeyPatch,
    fake: Callable[[str, dict], dict],
) -> None:
    monkeypatch.setattr(query_executor, "execute_query", fake)


class TestConnectWithFallback:
    def test_success_on_first_driver(self, monkeypatch: pytest.MonkeyPatch) -> None:
        attempts: list[str] = []

        def fake_execute(query: str, config: dict) -> dict:
            attempts.append(config["driver"])
            return _SUCCESS_RESULT

        _patch_execute(monkeypatch, fake_execute)

        final_config, driver, errors = connect_with_fallback(
            BASE_CONFIG,
            ["redshift", DatabaseDriver.POSTGRESQL],
        )

        assert attempts == ["redshift"]
        assert driver == "redshift"
        assert final_config["driver"] == "redshift"
        assert errors == []

    def test_success_on_second_after_first_failure(
        self, monkeypatch: pytest.MonkeyPatch
    ) -> None:
        attempts: list[str] = []

        def fake_execute(query: str, config: dict) -> dict:
            attempts.append(config["driver"])
            if config["driver"] == "postgresql":
                return _SUCCESS_RESULT
            return {"status": "error", "message": "connection refused"}

        _patch_execute(monkeypatch, fake_execute)

        final_config, driver, errors = connect_with_fallback(
            BASE_CONFIG,
            [DatabaseDriver.REDSHIFT, "postgresql"],
        )

        assert attempts == ["redshift", "postgresql"]
        assert driver == "postgresql"
        assert final_config["driver"] == "postgresql"
        assert errors == [{"driver": "redshift", "message": "connection refused"}]

    def test_total_failure_returns_original_config_and_errors(
        self, monkeypatch: pytest.MonkeyPatch
    ) -> None:
        original = dict(BASE_CONFIG)

        def fake_execute(query: str, config: dict) -> dict:
            raise ConnectionError("network down")

        _patch_execute(monkeypatch, fake_execute)

        final_config, driver, errors = connect_with_fallback(
            original,
            ["sqlserver", "oracle"],
        )

        assert driver == ""
        assert final_config is original
        assert errors == [
            {"driver": "sqlserver", "message": "network down"},
            {"driver": "oracle", "message": "network down"},
        ]
