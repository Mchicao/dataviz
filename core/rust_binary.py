from __future__ import annotations

import os
import re
import stat
from pathlib import Path

_TARGET = Path(__file__).resolve().parents[1] / "rust" / "target"


def workspace_binary(name: str) -> Path:
    if not re.fullmatch(r"[a-zA-Z0-9_-]+", name):
        raise ValueError("Invalid Rust binary name.")
    suffix = ".exe" if os.name == "nt" else ""
    return _TARGET / "release" / f"{name}{suffix}"


def configured_rust_binary(
    name: str,
    env_var: str,
    error: type[Exception],
    label: str,
    *,
    check_override_parents: bool = True,
    reject_override_traversal: bool = False,
    empty_override_uses_default: bool = False,
) -> Path:
    def invalid(reason: str) -> Exception:
        return error(f"{label} binary requires an absolute regular executable path. {reason}")

    raw = os.environ.get(env_var)
    if raw == "" and empty_override_uses_default:
        raw = None
    if raw is not None and (not raw or "\x00" in raw):
        raise invalid("The configured path is invalid.")

    binary = workspace_binary(name) if raw is None else Path(raw)
    if not binary.is_absolute() or (reject_override_traversal and ".." in binary.parts):
        raise invalid("The path must be absolute and non-traversing.")

    parents = binary.parents if raw is None or check_override_parents else ()
    try:
        for component in (*reversed(parents), binary):
            status = component.lstat()
            if (
                stat.S_ISLNK(status.st_mode)
                or getattr(status, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT
            ):
                raise invalid("The path contains a link. Use a non-symlink path.")
    except FileNotFoundError:
        raise invalid("The executable is unavailable because the file does not exist.") from None
    except OSError:
        raise invalid("The executable is unavailable.") from None
    if not stat.S_ISREG(status.st_mode):
        raise invalid("The executable must be a regular file.")
    if os.name == "nt":
        if binary.suffix.lower() != ".exe":
            raise invalid("The executable must be a .exe on Windows.")
    elif not os.access(binary, os.X_OK):
        raise invalid("The file must be executable.")
    return binary
