
from __future__ import annotations

import threading
from datetime import UTC, datetime
from typing import BinaryIO, Protocol, runtime_checkable

from apps.dataviz_service.contracts import ResourceNotFoundError


@runtime_checkable
class ObjectBackend(Protocol):

    def put_if_absent(self, key: str, data: bytes) -> bool:
        ...

    def get(self, key: str) -> bytes:
        ...

    def delete(self, key: str) -> None:
        ...

    def exists(self, key: str) -> bool:
        ...

    def list(self, prefix: str) -> list[str]:
        ...


@runtime_checkable
class StreamingObjectBackend(ObjectBackend, Protocol):

    def put_stream_if_absent(self, key: str, source: BinaryIO, size: int) -> bool: ...

    def download_to(self, key: str, destination: BinaryIO, *, max_bytes: int) -> int: ...


class InMemoryObjectBackend:

    def __init__(self) -> None:
        self._objects: dict[str, bytes] = {}
        self._uploaded_at: dict[str, datetime] = {}
        self._lock = threading.RLock()

    def put_if_absent(self, key: str, data: bytes) -> bool:
        if not isinstance(key, str) or not key:
            raise ValueError("key must be a non-empty string")
        if not isinstance(data, (bytes, bytearray)):
            raise TypeError("data must be bytes")
        with self._lock:
            if key in self._objects:
                return False
            self._objects[key] = bytes(data)
            self._uploaded_at[key] = datetime.now(UTC)
            return True

    def get(self, key: str) -> bytes:
        with self._lock:
            if key not in self._objects:
                raise ResourceNotFoundError("object", key)
            return self._objects[key]

    def delete(self, key: str) -> None:
        with self._lock:
            if key not in self._objects:
                raise ResourceNotFoundError("object", key)
            del self._objects[key]
            self._uploaded_at.pop(key, None)

    def exists(self, key: str) -> bool:
        with self._lock:
            return key in self._objects

    def list(self, prefix: str) -> list[str]:
        with self._lock:
            return sorted(k for k in self._objects if k.startswith(prefix))

    def _snapshot(self) -> dict[str, bytes]:
        with self._lock:
            return dict(self._objects)

    def list_uploaded(self, prefix: str) -> dict[str, datetime]:
        with self._lock:
            return {key: self._uploaded_at[key] for key in self.list(prefix)}

    def put_stream_if_absent(self, key: str, source: BinaryIO, size: int) -> bool:
        data = source.read(size + 1)
        if len(data) != size:
            raise ValueError("Object size mismatch")
        return self.put_if_absent(key, data)

    def download_to(self, key: str, destination: BinaryIO, *, max_bytes: int) -> int:
        data = self.get(key)
        if len(data) > max_bytes:
            raise ValueError("Object exceeds download budget")
        destination.write(data)
        return len(data)
