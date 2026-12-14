from __future__ import annotations

from pathlib import Path

import pytest

from scripts.regenerate_g0_final_corpus import _selected_cases, regenerate_case


def test_selected_cases_uses_inventory_denominator_not_names() -> None:
    inventory = {
        "denominator": {
            "demos": [
                {"case_id": "alpha", "status": "populated", "source_artifact": "Demos/a.twbx"},
                {"case_id": "beta", "status": "blocked", "source_artifact": "Demos/b.twbx"},
                {"case_id": "gamma", "status": "populated", "source_artifact": "Demos/c.pbix"},
            ]
        }
    }
    assert [row["case_id"] for row in _selected_cases(inventory)] == ["alpha"]
    assert [row["case_id"] for row in _selected_cases(inventory, {"alpha"})] == ["alpha"]


def test_regenerate_case_fails_before_build_on_source_hash_mismatch(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    source = tmp_path / "source.twb"
    source.write_text("<workbook />", encoding="utf-8")
    import scripts.regenerate_g0_final_corpus as module

    monkeypatch.setattr(module, "PROJECT_ROOT", tmp_path)
    with pytest.raises(ValueError, match="source hash mismatch"):
        regenerate_case(
            {
                "case_id": "neutral-case",
                "source_artifact": "source.twb",
                "source_sha256": "0" * 64,
            },
            web_root=tmp_path / "web",
            pbip_root=tmp_path / "pbip",
        )
