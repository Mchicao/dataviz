from threading import BoundedSemaphore

from psycopg2.extensions import connection
from psycopg2.pool import ThreadedConnectionPool

from apps.dataviz_service.contracts import SanitizedServiceError

POOL_WAIT_SECONDS = 2.0


class WaitingConnectionPool:
    def __init__(self, pool: ThreadedConnectionPool) -> None:
        self._pool = pool
        self._pool.minconn = pool.maxconn
        self._capacity = BoundedSemaphore(pool.maxconn)

    def getconn(self) -> connection:
        if not self._capacity.acquire(timeout=POOL_WAIT_SECONDS):
            raise SanitizedServiceError(
                "Database capacity is temporarily unavailable.", status_code=503, error_code="DATABASE_BUSY"
            )
        try:
            return self._pool.getconn()
        except BaseException:
            self._capacity.release()
            raise

    def putconn(self, conn: connection) -> None:
        try:
            self._pool.putconn(conn)
        finally:
            self._capacity.release()

    def closeall(self) -> None:
        self._pool.closeall()
