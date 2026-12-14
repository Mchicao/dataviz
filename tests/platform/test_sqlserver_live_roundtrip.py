
from __future__ import annotations

import os
import socket
from collections.abc import Iterator
from decimal import Decimal
from typing import TYPE_CHECKING

import pytest

if TYPE_CHECKING:
    import pyodbc

HOST = "127.0.0.1"
PORT = 14333
SOCKET_TIMEOUT_S = 3.0
LOGIN_TIMEOUT_S = 5

SA_USER = "sa"
SA_PASSWORD_ENV = "DATAVIZ_S04_MSSQL_SA_PASSWORD"
ODBC_DRIVER = "{ODBC Driver 18 for SQL Server}"


@pytest.fixture()
def mssql_connection() -> Iterator[pyodbc.Connection]:
    try:
        with socket.create_connection((HOST, PORT), timeout=SOCKET_TIMEOUT_S):
            pass
    except OSError:
        pytest.skip(f"sin listener en {HOST}:{PORT}")
    sa_password = os.environ.get(SA_PASSWORD_ENV)
    if not sa_password:
        pytest.skip(f"define {SA_PASSWORD_ENV} para autenticar el contenedor local")

    try:
        import pyodbc
    except ImportError as exc:
        pytest.skip(f"pyodbc/ODBC driver missing ({exc})")

    connection_string = (
        f"DRIVER={ODBC_DRIVER};SERVER={HOST},{PORT};UID={SA_USER};PWD={sa_password};"
        "TrustServerCertificate=yes;"
    )
    try:
        connection = pyodbc.connect(connection_string, timeout=LOGIN_TIMEOUT_S)
    except Exception as exc:
        pytest.skip(f"pyodbc/ODBC driver missing ({exc})")

    yield connection
    connection.close()


def test_sqlserver_live_roundtrip(mssql_connection: pyodbc.Connection) -> None:
    cursor = mssql_connection.cursor()
    cursor.execute(
        "CREATE TABLE #s04 (id INT NOT NULL PRIMARY KEY, valor DECIMAL(10, 2) NOT NULL)"
    )

    casos: list[tuple[int, Decimal]] = [
        (1, Decimal("1234.56")),
        (2, Decimal("-0.01")),
        (3, Decimal("999999.99")),
    ]
    for id_fila, valor in casos:
        cursor.execute("INSERT INTO #s04 (id, valor) VALUES (?, ?)", id_fila, valor)
    mssql_connection.commit()

    cursor.execute("SELECT id, valor FROM #s04 ORDER BY id")
    filas = cursor.fetchall()
    assert len(filas) == len(casos), f"esperadas {len(casos)} filas, obtuve {len(filas)}"
    for fila, (id_esperado, valor_esperado) in zip(filas, casos, strict=True):
        assert int(fila.id) == id_esperado
        assert fila.valor == valor_esperado, (
            f"fila {id_esperado}: esperado {valor_esperado}, obtuve {fila.valor}"
        )
