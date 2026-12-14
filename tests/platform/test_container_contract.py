
from __future__ import annotations

import os
import subprocess
import sys
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]


def test_production_entrypoint_imports_under_minimal_app_path() -> None:
    source = (
        "import importlib, os\n"
        "mod = importlib.import_module('apps.dataviz_service.__main__')\n"
        "assert callable(mod.main), 'entrypoint exposes no main callable'\n"
        "import core\n"
        "roots = [os.path.abspath(path) for path in core.__path__]\n"
        "assert roots, 'core namespace package resolved to no paths'\n"
        "repo = os.path.abspath(os.environ['APP_ROOT'])\n"
        "assert all(root == repo or root.startswith(repo + os.sep) for root in roots), roots\n"
        "print('IMPORT OK', mod.__name__)\n"
    )
    env = {
        key: value
        for key, value in os.environ.items()
        if key.lower() not in {"pythonpath", "pythonhome"}
    }
    env["PYTHONPATH"] = str(REPO_ROOT)
    env["PYTHONNOUSERSITE"] = "1"
    env["APP_ROOT"] = str(REPO_ROOT)

    completed = subprocess.run(
        [sys.executable, "-c", source],
        cwd=str(REPO_ROOT),
        env=env,
        capture_output=True,
        text=True,
        timeout=30,
        check=False,
    )

    assert completed.returncode == 0, (
        "entrypoint import failed under minimal PYTHONPATH=/app\n"
        f"stdout:\n{completed.stdout}\nstderr:\n{completed.stderr}"
    )
    assert "IMPORT OK" in completed.stdout
