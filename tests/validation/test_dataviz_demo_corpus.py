from pathlib import Path

from apps.dataviz_service.runtime.materializer import RuntimeMaterializationError
from scripts.validate_dataviz_demo_corpus import (
    discover_sources,
    validate_corpus,
    validate_tableau_source,
)


def test_discovers_tableau_and_pbix_recursively(tmp_path: Path) -> None:
    (tmp_path / "nested").mkdir()
    for name in ("b.twbx", "a.twb", "nested/c.pbix", "ignored.csv"):
        (tmp_path / name).write_bytes(b"source")

    assert [path.relative_to(tmp_path).as_posix() for path in discover_sources(tmp_path)] == [
        "a.twb",
        "b.twbx",
        "nested/c.pbix",
    ]


def test_tableau_case_separates_migration_from_acceptance(tmp_path: Path) -> None:
    source = tmp_path / "demo.twbx"
    source.write_bytes(b"source")

    case = validate_tableau_source(
        source,
        tmp_path,
        tmp_path / "out",
        builder=lambda _source, _output: {
            "visual_count": 2,
            "result_count": 2,
            "nonempty_result_count": 1,
            "required_empty_visuals": ["chart"],
            "unsupported_capabilities": 0,
            "non_supported_capabilities": 0,
        },
    )

    assert case["status"] == "migrated"
    assert case["acceptance"] == "blocked"
    assert case["blockers"] == ["empty_runtime_visuals"]


def test_invalid_pbix_fails_native_import(tmp_path: Path) -> None:
    pbix = tmp_path / "demo.pbix"
    pbix.write_bytes(b"PK\x03\x04")

    report = validate_corpus([pbix], tmp_path, tmp_path / "out")

    assert report["case_count"] == 1
    assert report["counts"] == {"ready_for_visual_validation": 0, "blocked": 1}
    assert report["cases"][0]["status"] == "failed"


def test_pbix_over_resource_budget_is_deferred(tmp_path: Path) -> None:
    pbix = tmp_path / "large.pbix"
    pbix.write_bytes(b"12345")

    report = validate_corpus(
        [pbix],
        tmp_path,
        tmp_path / "out",
        max_pbix_size_bytes=4,
    )

    assert report["cases"][0]["status"] == "deferred_resource_budget"
    assert report["cases"][0]["blockers"] == ["pbix_exceeds_configured_resource_budget"]


def test_pbix_structural_migration_remains_blocked_without_runtime_fidelity(
    tmp_path: Path,
) -> None:
    pbix = Path(__file__).parents[1] / "fixtures/pbi_import/synthetic_layout.pbix"
    report = validate_corpus([pbix], pbix.parent, tmp_path / "out")
    case = report["cases"][0]

    assert case["status"] == "migrated_structurally"
    assert case["acceptance"] == "blocked"
    assert case["summary"]["mode"] == "layout_only"
    assert case["summary"]["entities"] == 0
    assert case["summary"]["pages"] == 1
    assert case["summary"]["visual_count"] == 1
    assert case["summary"]["visuals_with_geometry"] == 1
    assert "power_bi_model_unavailable" in case["blockers"]
    assert "power_bi_runtime_results_not_validated" in case["blockers"]
    assert "power_bi_visual_fidelity_not_validated" in case["blockers"]
    assert not (tmp_path / "out").exists()


def test_unavailable_datasource_preserves_structural_migration_evidence(tmp_path: Path) -> None:
    source = tmp_path / "external.twb"
    source.write_bytes(b"source")

    def unavailable(_source: Path, _output: Path) -> dict[str, object]:
        raise RuntimeMaterializationError("Datasource 'sql' is not materialized")

    case = validate_tableau_source(
        source,
        tmp_path,
        tmp_path / "out",
        builder=unavailable,
        structural_builder=lambda _source: {
            "visual_count": 2,
            "non_supported_capabilities": 0,
        },
    )

    assert case["status"] == "migrated_without_runtime_data"
    assert case["acceptance"] == "blocked"
    assert case["blockers"] == ["runtime_datasource_not_materialized"]
    assert case["summary"]["visual_count"] == 2
