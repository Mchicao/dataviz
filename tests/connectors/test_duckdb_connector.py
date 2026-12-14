
from __future__ import annotations

from pathlib import Path
from typing import Any

import pytest

from core.connectors.duckdb_connector import (
    DUCKDB_CAPABILITY_CONTRACT,
    DuckDBConfig,
    DuckDBConnector,
    DuckDBConnectorError,
)
from core.contracts.connector import ConnectorCapabilityContract


class FakeCursor:
    def __init__(
        self,
        rows: list[tuple[Any, ...]] | None = None,
        description: list[tuple[Any, ...]] | None = None,
    ) -> None:
        self._rows = list(rows or [])
        self.description = list(description or [])

    def fetchall(self) -> list[tuple[Any, ...]]:
        rows, self._rows = self._rows, []
        return rows


class FakeConnection:
    def __init__(self) -> None:
        self.calls: list[tuple[str, tuple[Any, ...]]] = []
        self.closed = False

    def execute(self, sql: str, parameters: list[Any] | None = None) -> FakeCursor:
        params = tuple(parameters or ())
        self.calls.append((sql, params))
        normalized = " ".join(sql.split())

        if "information_schema.columns" in sql:
            return FakeCursor(
                [
                    ("main", "orders", "id", "BIGINT"),
                    ("main", "orders", "amount", "DECIMAL(12,2)"),
                    ("main", "orders", "created_at", "TIMESTAMP"),
                ]
            )
        if "read_parquet" in sql:
            description = [
                ("id", "BIGINT", None, None, None, None, None),
                ("amount", "DOUBLE", None, None, None, None, None),
            ]
            if "LIMIT 0" in sql:
                return FakeCursor([], description)
            if '"amount"' in sql and "*" not in sql:
                return FakeCursor(
                    [(10.5,), (20.0,)],
                    [("amount", "DOUBLE", None, None, None, None, None)],
                )
            return FakeCursor([(1, 10.5), (2, 20.0)], description)
        if "read_csv_auto" in sql:
            description = [
                ("name", "VARCHAR", None, None, None, None, None),
                ("active", "BOOLEAN", None, None, None, None, None),
            ]
            if "LIMIT 0" in sql:
                return FakeCursor([], description)
            return FakeCursor([("A", True), ("B", False)], description)
        if 'FROM "main"."orders"' in normalized:
            return FakeCursor(
                [(1, 10.5), (2, 20.0)],
                [
                    ("id", "BIGINT", None, None, None, None, None),
                    ("amount", "DOUBLE", None, None, None, None, None),
                ],
            )
        if "AS __dataviz_query" in sql:
            return FakeCursor(
                [(params[0],)],
                [("value", "INTEGER", None, None, None, None, None)],
            )
        raise AssertionError(f"unexpected SQL: {sql!r}, params={params!r}")

    def close(self) -> None:
        self.closed = True


def make_connector() -> tuple[DuckDBConnector, FakeConnection]:
    connection = FakeConnection()
    connector = DuckDBConnector(connection_factory=lambda config: connection)
    connector.connect()
    return connector, connection


def test_capability_contract_is_truthful_and_round_trips() -> None:
    contract = DUCKDB_CAPABILITY_CONTRACT
    assert contract.connector_id == "duckdb"
    assert contract.requires_network is False
    assert contract.query.dialect == "duckdb"
    assert contract.pushdown.projection is True
    assert contract.pushdown.limit is True
    assert contract.limits.row_limit is True
    assert contract.supported_types
    assert ConnectorCapabilityContract.from_dict(contract.to_dict()).to_dict() == contract.to_dict()


def test_connect_supports_memory_and_file_backed_configs(tmp_path: Path) -> None:
    seen: list[DuckDBConfig] = []
    connections: list[FakeConnection] = []

    def factory(config: DuckDBConfig) -> FakeConnection:
        seen.append(config)
        connection = FakeConnection()
        connections.append(connection)
        return connection

    memory = DuckDBConnector(connection_factory=factory).connect()
    database_path = tmp_path / "analytics.duckdb"
    file_backed = DuckDBConnector(
        DuckDBConfig(database=database_path),
        connection_factory=factory,
    ).connect()

    assert seen[0].database == ":memory:"
    assert seen[1].database == str(database_path)
    memory.close()
    file_backed.close()
    assert all(connection.closed for connection in connections)


def test_query_table_is_bounded_and_quotes_identifiers() -> None:
    connector, connection = make_connector()

    result = connector.query_table("main.orders", limit=2)

    assert result.rows == (
        {"id": 1, "amount": 10.5},
        {"id": 2, "amount": 20.0},
    )
    sql, params = connection.calls[-1]
    assert 'FROM "main"."orders"' in sql
    assert sql.endswith("LIMIT ?")
    assert params == (2,)


def test_parquet_and_csv_paths_are_bound_parameters() -> None:
    connector, connection = make_connector()
    parquet_path = "tenant/data's/orders.parquet"
    csv_path = "tenant/import/customers.csv"

    parquet = connector.query_parquet(parquet_path, columns=("amount",), limit=2)
    csv = connector.query_csv(csv_path, limit=5)

    parquet_sql, parquet_params = connection.calls[-2]
    csv_sql, csv_params = connection.calls[-1]
    assert parquet_path not in parquet_sql
    assert csv_path not in csv_sql
    assert parquet_params == (parquet_path, 2)
    assert csv_params == (csv_path, 5)
    assert parquet.rows == ({"amount": 10.5}, {"amount": 20.0})
    assert csv.rows == (
        {"name": "A", "active": True},
        {"name": "B", "active": False},
    )


def test_describe_file_and_discover_report_schema() -> None:
    connector, connection = make_connector()

    parquet = connector.describe_file("orders.parquet", file_format="parquet")
    discovery = connector.discover(column_limit=100)

    assert [(column.name, column.neutral_type) for column in parquet] == [
        ("id", "integer"),
        ("amount", "float"),
    ]
    assert discovery.table_count == 1
    table = discovery.get_table("main", "orders")
    assert table is not None
    assert [(column.name, column.neutral_type) for column in table.columns] == [
        ("id", "integer"),
        ("amount", "decimal"),
        ("created_at", "datetime"),
    ]
    assert connection.calls[-1][1] == (100,)


def test_read_only_query_is_outer_bounded_and_mutations_fail_closed() -> None:
    connector, connection = make_connector()

    result = connector.query("SELECT ? AS value", [42], limit=7)

    sql, params = connection.calls[-1]
    assert "AS __dataviz_query LIMIT ?" in sql
    assert params == (42, 7)
    assert result.rows == ({"value": 42},)
    for statement in (
        "CREATE TABLE unsafe(id INTEGER)",
        "INSERT INTO unsafe VALUES (1)",
        "SELECT 1; DROP TABLE unsafe",
    ):
        with pytest.raises(DuckDBConnectorError, match="read-only"):
            connector.query(statement)


def test_invalid_inputs_and_disconnected_queries_fail_closed() -> None:
    connector = DuckDBConnector(connection_factory=lambda config: FakeConnection())

    with pytest.raises(DuckDBConnectorError, match="not established"):
        connector.query_table("orders")
    connector.connect()
    with pytest.raises(ValueError, match="non-negative"):
        connector.query_csv("orders.csv", limit=-1)
    with pytest.raises(ValueError, match="file_format"):
        connector.describe_file("orders.json", file_format="json")
    with pytest.raises(ValueError, match="read_only"):
        DuckDBConfig(read_only=True)


def test_real_duckdb_reads_csv_parquet_and_file_backed_database(tmp_path: Path) -> None:
    pytest.importorskip("duckdb")
    pyarrow = pytest.importorskip("pyarrow")
    parquet = pytest.importorskip("pyarrow.parquet")

    csv_path = tmp_path / "customers.csv"
    csv_path.write_text("name,active\nA,true\nB,false\n", encoding="utf-8")
    parquet_path = tmp_path / "orders.parquet"
    parquet.write_table(
        pyarrow.table({"id": [1, 2], "amount": [10.5, 20.0]}),
        parquet_path,
    )

    with DuckDBConnector() as connector:
        csv_result = connector.query_csv(csv_path)
        parquet_result = connector.query_parquet(parquet_path, columns=("amount",))
        schema = connector.describe_file(parquet_path, file_format="parquet")

    assert csv_result.rows == (
        {"name": "A", "active": True},
        {"name": "B", "active": False},
    )
    assert parquet_result.rows == ({"amount": 10.5}, {"amount": 20.0})
    assert [column.name for column in schema] == ["id", "amount"]

    database_path = tmp_path / "analytics.duckdb"
    with DuckDBConnector(DuckDBConfig(database=database_path)):
        pass
    assert database_path.is_file()
