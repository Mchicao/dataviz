import ctypes
import os
import re
import sys
from pathlib import Path

GIB = 1 << 30
LOW_MEMORY = 3
OVERRIDE = "DATAVIZ_MIN_FREE_GIB"


def free_memory() -> int:
    if sys.platform != "win32":
        found = re.search(r"^MemAvailable:\s+(\d+) kB", Path("/proc/meminfo").read_text(), re.M)
        return int(found[1]) * 1024 if found else 0

    class Status(ctypes.Structure):
        _fields_ = [
            ("length", ctypes.c_ulong),
            ("load", ctypes.c_ulong),
            ("total_physical", ctypes.c_ulonglong),
            ("free_physical", ctypes.c_ulonglong),
            ("total_commit", ctypes.c_ulonglong),
            ("free_commit", ctypes.c_ulonglong),
            ("total_virtual", ctypes.c_ulonglong),
            ("free_virtual", ctypes.c_ulonglong),
            ("free_extended", ctypes.c_ulonglong),
        ]

    status = Status(length=ctypes.sizeof(Status))
    if not ctypes.windll.kernel32.GlobalMemoryStatusEx(ctypes.byref(status)):
        return 0
    return min(status.free_physical, status.free_commit)


def shortage(free: int, needed: float) -> str | None:
    needed = float(os.environ.get(OVERRIDE) or needed)
    if free >= needed * GIB:
        return None
    place = "Windows" if sys.platform == "win32" else "Linux"
    return (
        f"not started: {place} has {free / GIB:.1f} GiB of free memory and this needs {needed:g}; "
        f"close programs or wait for other builds, or set {OVERRIDE} to accept less"
    )


def main() -> int:
    message = shortage(free_memory(), float(sys.argv[1]))
    if message:
        print(message, file=sys.stderr)
    return LOW_MEMORY if message else 0


if __name__ == "__main__":
    sys.exit(main())
