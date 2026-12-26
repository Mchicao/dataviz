import importlib.util
import sys
from pathlib import Path

SCRIPT = Path(__file__).resolve().parents[2] / "scripts/dev/test_rust.py"
sys.path.insert(0, str(SCRIPT.parent))
SPEC = importlib.util.spec_from_file_location("test_rust_script", SCRIPT)
assert SPEC and SPEC.loader
script = importlib.util.module_from_spec(SPEC)
sys.modules[SPEC.name] = script
SPEC.loader.exec_module(script)

PACKAGES = [
    script.Package("core", "service-core", set()),
    script.Package("query", "service-query", {"core"}),
    script.Package("server", "dataviz-server", {"query"}),
    script.Package("formula", "tableau-formula", set()),
]


def test_changed_files_select_only_their_packages():
    files = ["service-query/src/new.rs", "service-query/tests/a.rs", "tableau-formula/src/lib.rs"]
    assert script.touched(files, PACKAGES) == ["formula", "query"]
    assert script.touched(["notes.txt"], PACKAGES) == []


def test_shared_build_files_select_the_whole_workspace():
    for file in ("Cargo.toml", "Cargo.lock", ".cargo/config.toml"):
        assert script.touched(["service-query/src/lib.rs", file], PACKAGES) is None
    assert script.touched(["service-query/Cargo.toml"], PACKAGES) == ["query"]


def test_dependents_are_followed_to_the_end():
    assert script.with_dependents(["core"], PACKAGES) == ["core", "query", "server"]


def test_low_memory_refuses_with_the_figures(monkeypatch):
    monkeypatch.delenv("DATAVIZ_MIN_FREE_GIB", raising=False)
    assert script.shortage(4 * script.GIB, 4) is None
    message = script.shortage(3 * script.GIB, 4)
    assert message and "3.0 GiB" in message and "needs 4" in message
    monkeypatch.setenv("DATAVIZ_MIN_FREE_GIB", "2")
    assert script.shortage(3 * script.GIB, 4) is None


def test_jobs_follow_free_memory_and_leave_processors_free():
    assert script.safe_jobs(0, 12) == 1
    assert script.safe_jobs(5 * script.GIB, 12) == 3
    assert script.safe_jobs(64 * script.GIB, 12) == 6
    assert script.safe_jobs(64 * script.GIB, 1) == 1
    assert script.free_memory() > 0
