

import pytest

from core.db_connector import (
    DatabaseConfig,
    DatabaseConnector,
    DatabaseDriver,
    QueryCancelled,
)

S04_HOST = "127.0.0.1"
S04_PORT = 54329
S04_DATABASE = "dataviz_s04"
S04_USERNAME = "dataviz_s04"
S04_PASSWORD = "s04_local"


pytestmark = [
    pytest.mark.integration,
    pytest.mark.usefixtures("s04_listener"),
]


def test_live_postgres_roundtrip_with_parametrized_sql_and_cancel() -> None:
    config = DatabaseConfig(
        server=S04_HOST,
        port=S04_PORT,
        database=S04_DATABASE,
        username=S04_USERNAME,
        password=S04_PASSWORD,
        driver=DatabaseDriver.POSTGRESQL,
    )
    connector = DatabaseConnector(config).connect()
    try:
        assert connector.execute_scalar("SELECT 1") == 1

        connector.execute_query(
            """
            CREATE TEMP TABLE s04_roundtrip (
                id INTEGER PRIMARY KEY,
                label TEXT NOT NULL
            );
            SELECT 1;
            """
        )

        seeded_rows = [(1, "alpha"), (2, "beta"), (3, "gamma")]
        inserted: list[tuple[int, str]] = []
        for row_id, label in seeded_rows:
            inserted.extend(
                connector.execute_query(
                    "INSERT INTO s04_roundtrip (id, label) VALUES (%s, %s) "
                    "RETURNING id, label",
                    (row_id, label),
                )
            )
        assert inserted == seeded_rows

        fetched = connector.execute_query(
            "SELECT id, label FROM s04_roundtrip WHERE id > %s ORDER BY id",
            (1,),
        )
        assert fetched == [(2, "beta"), (3, "gamma")]

        assert (
            connector.execute_scalar(
                "SELECT COUNT(*) FROM s04_roundtrip WHERE label = %s",
                ("beta",),
            )
            == 1
        )

        with pytest.raises(QueryCancelled):
            connector.execute_scalar("SELECT 1", cancel=lambda: True)

        assert connector.execute_scalar("SELECT 40 + 2") == 42
    finally:
        connector.close()
