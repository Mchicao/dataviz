
from __future__ import annotations

import os
from pathlib import Path


def read_secret(name: str) -> str:
    direct = os.environ.get(name)
    file_name = os.environ.get(f"{name}_FILE")
    if bool(direct) == bool(file_name):
        raise ValueError(f"Set exactly one of {name} or {name}_FILE")
    value = Path(file_name).read_text(encoding="utf-8").strip() if file_name else direct
    if not value or not value.strip():
        raise ValueError(f"{name} must not be empty")
    return value.strip()


__all__ = ["read_secret"]
