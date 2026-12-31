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


def test_ci_includes_transitive_dependents_and_multiple_owners():
    files = ["rust/service-query/src/lib.rs", "rust/tableau-formula/tests/test.rs"]
    assert script.ci_selection(files, PACKAGES) == ["formula", "query", "server"]


def test_ci_falls_back_to_all_packages_for_shared_or_uncertain_changes():
    all_packages = ["core", "formula", "query", "server"]
    assert script.ci_selection([], PACKAGES) == all_packages
    for path in (
        "rust/Cargo.lock",
        "rust/.cargo/config.toml",
        "rust/service-core/src/lib.rs",
        "rust/service-query/src/ir.rs",
        "rust/service-query/Cargo.toml",
        "rust/removed/src/lib.rs",
        "Demos/sample.twbx",
        ".github/workflows/rust.yml",
    ):
        assert (
            script.ci_selection(["rust/service-query/src/lib.rs", path], PACKAGES) == all_packages
        )


def test_ci_reports_missed_failures_and_marks_inconclusive_logs():
    log = "error: test failed, to rerun pass `-p service-query --lib`"
    assert "missed failures in service-query" in script.failure_summary(log, ["service-query"])
    assert "were in the prediction" in script.failure_summary(log, ["server"])
    assert "manually" in script.failure_summary("process terminated", ["server"])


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
