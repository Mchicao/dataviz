"""DBAPI sintética privada; nunca seleccionable mediante mensajes del worker."""

from types import SimpleNamespace


class Cursor:
    def __init__(self, connection, name=None):
        self.connection = connection
        self.name = name
        self.position = 0
        self.description = [("value",)]

    def execute(self, sql, params=None):
        self.connection.calls.append((sql, params))
        if self.connection.failure == "execute":
            raise RuntimeError("secret-password host private-dsn")

    def fetchmany(self, size):
        self.connection.sizes.append(size)
        if self.name is None:
            return [("value", "bigint", "NO", 64, 0)][:size]
        rows = self.connection.rows[self.position : self.position + size]
        self.position += len(rows)
        return rows

    def close(self):
        pass


class Connection:
    def __init__(self, rows=None, failure=None):
        self.rows = [(1,), (2,)] if rows is None else rows
        self.failure = failure
        self.calls = []
        self.sizes = []
        self.closed = False
        self.readonly = False

    def set_session(self, *, readonly, autocommit):
        assert readonly and not autocommit
        self.readonly = readonly

    def cursor(self, name=None):
        assert self.readonly
        return Cursor(self, name)

    def rollback(self):
        if self.failure == "rollback":
            raise RuntimeError("secret-password host private-dsn")

    def close(self):
        self.closed = True


def make_driver(connection):
    casters = {}

    def register(caster, conn):
        assert conn is connection
        casters[caster[0][0]] = caster[2]

    def connect(**kwargs):
        assert kwargs["password"] == "synthetic-only"
        assert kwargs["passfile"]
        return connection

    return SimpleNamespace(
        connect=connect,
        casters=casters,
        extensions=SimpleNamespace(
            DATE=lambda value, cursor: value,
            PYDATETIME=lambda value, cursor: value,
            PYDATETIMETZ=lambda value, cursor: value,
            new_type=lambda oids, name, caster: (oids, name, caster),
            register_type=register,
        ),
    )
