"""Entrada de proceso sintético con inyección privada y sin paquetes analíticos."""

import runpy
import sys
from pathlib import Path

worker = runpy.run_path(sys.argv[1])
fake = runpy.run_path(str(Path(__file__).with_name("fake_dbapi.py")))
connection = fake["Connection"]()
driver = fake["make_driver"](connection)


def attest(expected):
    if sys.argv[2] == "reject":
        raise worker["WorkerError"]("attest")
    return expected


result = worker["_serve"](
    sys.stdin.buffer.raw,
    sys.stdout.buffer,
    _attest=attest,
    _driver_loader=lambda paths: driver,
)
assert not {"pandas", "numpy", "pyarrow"}.intersection(sys.modules)
raise SystemExit(result)
