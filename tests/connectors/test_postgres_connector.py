
from __future__ import annotations

from typing import Any


class FakeCursor:
    def __init__(self, connection: FakeConnection) -> None:
        self.connection = connection
        self.executed: list[tuple[str, tuple[Any, ...]]] = []
        self.closed = False
        self._result: list[tuple[Any, ...]] = []
        self._description: list[tuple[Any, ...]] = []

    @property
    def description(self) -> list[tuple[Any, ...]]:
        return self._description

    def execute(self, sql: str, params: Any = None) -> None:
        self.executed.append((sql, tuple(params or ())))
        for key, rows in self.connection.statement_results.items():
            if key in sql:
                self._result = rows
                break
        else:
            self._result = []
        self._description = [
            (column, None, None, None, None, None, None) for column in self.connection.query_columns
        ]

    def fetchmany(self, size: int) -> list[tuple[Any, ...]]:
        chunk = self._result[:size]
        self._result = self._result[size:]
        return list(chunk)

    def fetchall(self) -> list[tuple[Any, ...]]:
        out = self._result
        self._result = []
        return list(out)

    def close(self) -> None:
        self.closed = True


class FakeConnection:
    def __init__(
        self,
        statement_results: dict[str, list[tuple[Any, ...]]] | None = None,
        query_columns: tuple[str, ...] = ("id", "amount"),
    ) -> None:
        self.statement_results = {"": []} if statement_results is None else statement_results
        self.query_columns = list(query_columns)
        self.cursors: list[FakeCursor] = []
        self.closed = False
        self.connect_kwargs: dict[str, Any] = {}

    def cursor(self) -> FakeCursor:
        cursor = FakeCursor(self)
        self.cursors.append(cursor)
        return cursor

    def close(self) -> None:
        self.closed = True
