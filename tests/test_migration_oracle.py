import json
from hashlib import sha256

from core.migration_oracle import validate_migration_oracle


def _write_fixture(tmp_path, *, expected_rows: int = 2):
    data_dir = tmp_path / "Demo.SemanticModel" / "Data"
    data_dir.mkdir(parents=True)
    (data_dir / "Orders.csv").write_text(
        "Category,Sales\nFurniture,10.5\nOffice,20.0\n",
        encoding="utf-8",
    )
    manifest = {
        "schemaVersion": 1,
        "tables": {
            "Orders.csv": {
                "rowCount": expected_rows,
                "columns": ["Category", "Sales"],
                "numericSums": {"Sales": 30.5},
                "nonNull": {"Category": 2, "Sales": 2},
                "distinct": {"Category": 2, "Sales": 2},
            }
        },
    }
    manifest_path = tmp_path / "oracle.json"
    manifest_path.write_text(json.dumps(manifest), encoding="utf-8")
    return manifest_path


def test_migration_oracle_accepts_matching_csv(tmp_path):
    manifest_path = _write_fixture(tmp_path)

    report = validate_migration_oracle(manifest_path, tmp_path)

    assert report["success"] is True
    assert report["tables"]["Orders.csv"]["errors"] == []


def test_migration_oracle_rejects_row_count_mismatch(tmp_path):
    manifest_path = _write_fixture(tmp_path, expected_rows=3)

    report = validate_migration_oracle(manifest_path, tmp_path)

    assert report["success"] is False
    assert report["tables"]["Orders.csv"]["errors"] == [
        "rowCount esperado=3 actual=2"
    ]


def test_migration_oracle_verifies_pinned_source_hash(tmp_path):
    manifest_path = _write_fixture(tmp_path)
    source_path = tmp_path / "demo.twbx"
    source_path.write_bytes(b"public tableau fixture")
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    manifest["source"] = {"sha256": sha256(source_path.read_bytes()).hexdigest()}
    manifest_path.write_text(json.dumps(manifest), encoding="utf-8")

    report = validate_migration_oracle(manifest_path, tmp_path, source_path)

    assert report["success"] is True
    assert report["source"]["verified"] is True
