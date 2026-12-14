
from __future__ import annotations

import json
import zipfile
from pathlib import Path

import pytest

from scripts.package_public_demo import (
    DEFAULT_INCLUDE_ROOTS,
    PackagingConfig,
    build_manifest,
    main,
    pack,
    write_manifest,
)


def _build_synthetic_repo(repo: Path) -> PackagingConfig:
    (repo / "README.md").write_text("# Demo pública\n", encoding="utf-8")
    (repo / "pyproject.toml").write_text('[project]\nname = "demo"\n', encoding="utf-8")
    public_demos = repo / "Demos" / "tableau_document_api"
    public_demos.mkdir(parents=True)
    (public_demos / "sample-superstore.twb").write_text("<tableau></tableau>", encoding="utf-8")
    (public_demos / "LICENSE.tableau-document-api.txt").write_text("MIT License\n", encoding="utf-8")
    (repo / "Demos" / "README.md").write_text("# Corpus público\n", encoding="utf-8")

    (repo / ".env").write_text('API_KEY="supersecreto"\n', encoding="utf-8")
    (repo / "Demos" / "Sample Superstore Dashboard.twbx").write_bytes(b"client binary")
    (repo / "Demos" / "sample_-_superstore.xls").write_bytes(b"pending origin")
    client_dir = repo / "Ejemplos"
    client_dir.mkdir()
    (client_dir / "client_dashboard.twb").write_text("<confidencial/>", encoding="utf-8")
    (repo / "test_runs").mkdir()
    (repo / "test_runs" / "output.txt").write_text("salida anterior\n", encoding="utf-8")
    (repo / "output").mkdir()
    (repo / "output" / "stale.txt").write_text("stale\n", encoding="utf-8")

    return PackagingConfig(
        include_roots=(
            "README.md",
            "pyproject.toml",
            "Demos/README.md",
            "Demos/tableau_document_api",
        ),
    )


def _paths(manifest_dict: dict) -> set[str]:
    return {item["path"] for item in manifest_dict["files"]}


def test_manifest_includes_only_public_corpus(tmp_path: Path) -> None:
    repo = tmp_path / "repo"
    repo.mkdir()
    config = _build_synthetic_repo(repo)

    manifest = build_manifest(repo, config).to_dict()

    included = _paths(manifest)
    assert included == {
        "README.md",
        "pyproject.toml",
        "Demos/README.md",
        "Demos/tableau_document_api/sample-superstore.twb",
        "Demos/tableau_document_api/LICENSE.tableau-document-api.txt",
    }


def test_manifest_excludes_client_and_output_artifacts(tmp_path: Path) -> None:
    repo = tmp_path / "repo"
    repo.mkdir()
    config = _build_synthetic_repo(repo)
    config = PackagingConfig(
        include_roots=config.include_roots + ("Ejemplos", "test_runs", "output"),
    )

    manifest = build_manifest(repo, config).to_dict()

    included = _paths(manifest)
    assert not any(path.startswith("Ejemplos/") for path in included)
    assert not any(path.startswith("test_runs/") for path in included)
    assert not any(path.startswith("output/") for path in included)


def test_env_file_blocked_as_secret(tmp_path: Path) -> None:
    repo = tmp_path / "repo"
    repo.mkdir()
    (repo / "README.md").write_text("ok\n", encoding="utf-8")
    config = PackagingConfig(
        include_roots=("README.md", ".env"),
    )

    manifest = build_manifest(repo, config).to_dict()

    assert ".env" not in _paths(manifest)


def test_secret_in_python_file_blocks_packing(tmp_path: Path) -> None:
    repo = tmp_path / "repo"
    repo.mkdir()
    secret_file = repo / "scripts" / "leaky.py"
    secret_file.parent.mkdir(parents=True)
    secret_file.write_text('API_KEY = "AKIA1234567890ABCDEF"\n', encoding="utf-8")
    config = PackagingConfig(include_roots=("scripts/leaky.py",))

    manifest = build_manifest(repo, config).to_dict()
    assert manifest["summary"]["secretBlocks"] == 1
    assert manifest["secretFindings"][0]["file"] == "scripts/leaky.py"

    with pytest.raises(RuntimeError, match="secretos"):
        pack(repo, tmp_path / "out.zip", config)


def test_manifest_is_deterministic_across_runs(tmp_path: Path) -> None:
    repo = tmp_path / "repo"
    repo.mkdir()
    config = _build_synthetic_repo(repo)

    first = json.dumps(build_manifest(repo, config).to_dict(), sort_keys=True)
    second = json.dumps(build_manifest(repo, config).to_dict(), sort_keys=True)

    assert first == second


def test_manifest_records_sha256_and_size(tmp_path: Path) -> None:
    repo = tmp_path / "repo"
    repo.mkdir()
    config = _build_synthetic_repo(repo)

    manifest = build_manifest(repo, config).to_dict()
    readme_entry = next(item for item in manifest["files"] if item["path"] == "README.md")

    import hashlib

    content = (repo / "README.md").read_bytes()
    expected_hash = hashlib.sha256(content).hexdigest()
    assert readme_entry["sha256"] == expected_hash
    assert readme_entry["size"] == len(content)


def test_pack_produces_zip_with_manifest_inside(tmp_path: Path) -> None:
    repo = tmp_path / "repo"
    repo.mkdir()
    config = _build_synthetic_repo(repo)
    output = tmp_path / "dist" / "public_demo.zip"

    manifest = pack(repo, output, config).to_dict()

    assert output.exists()
    assert manifest["summary"]["fileCount"] > 0
    with zipfile.ZipFile(output) as archive:
        names = archive.namelist()
        assert "MANIFEST.json" in names
        assert "README.md" in names
        assert not any("Ejemplos/" in name for name in names)
        embedded = json.loads(archive.read("MANIFEST.json").decode("utf-8"))
    assert embedded["summary"]["fileCount"] == manifest["summary"]["fileCount"]


def test_pack_aborts_when_allowlist_resolves_nothing(tmp_path: Path) -> None:
    repo = tmp_path / "repo"
    repo.mkdir()
    (repo / "README.md").write_text("ok\n", encoding="utf-8")
    config = PackagingConfig(include_roots=("nonexistent/path",))

    with pytest.raises(RuntimeError, match="allowlist"):
        pack(repo, tmp_path / "empty.zip", config)


def test_write_manifest_roundtrip(tmp_path: Path) -> None:
    repo = tmp_path / "repo"
    repo.mkdir()
    config = _build_synthetic_repo(repo)
    out = tmp_path / "manifest.json"

    written = write_manifest(repo, out, config)
    reloaded = json.loads(out.read_text(encoding="utf-8"))

    assert reloaded == written.to_dict()
    assert reloaded["schemaVersion"] == 1


def test_cli_manifest_only_writes_json(tmp_path: Path, capsys: pytest.CaptureFixture[str]) -> None:
    repo = tmp_path / "repo"
    repo.mkdir()
    _build_synthetic_repo(repo)
    out = tmp_path / "out" / "m.json"

    rc = main(
        [
            "--repo-root",
            str(repo),
            "--output",
            str(out),
            "--manifest-only",
        ]
    )

    assert rc == 0
    assert out.exists()
    payload = json.loads(out.read_text(encoding="utf-8"))
    assert _paths(payload) == {
        "README.md",
        "pyproject.toml",
        "Demos/tableau_document_api/sample-superstore.twb",
        "Demos/tableau_document_api/LICENSE.tableau-document-api.txt",
    }


def test_default_include_roots_are_safe() -> None:
    forbidden = ("Ejemplos", "test_runs", "output", "bin", ".env")
    for root in DEFAULT_INCLUDE_ROOTS:
        assert not any(root == bad or root.startswith(bad + "/") for bad in forbidden)
