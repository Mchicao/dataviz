
from __future__ import annotations

import argparse
import hashlib
import json
import re
import sys
import zipfile
from collections.abc import Iterable
from dataclasses import dataclass
from fnmatch import fnmatch
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent

MANIFEST_SCHEMA_VERSION = 1
TOOL_VERSION = "1.0.0"

DEFAULT_EXCLUDE_DIRS: tuple[str, ...] = (
    ".git",
    ".venv",
    "__pycache__",
    ".pytest_cache",
    ".ruff_cache",
    ".mypy_cache",
    "node_modules",
    ".agent",
    ".gemini",
    ".idea",
    ".vscode",
    "bin",
    "output",
    "test_runs",
    "dist",
    "build",
    "Ejemplos",
)

DEFAULT_EXCLUDE_FILE_PATTERNS: tuple[str, ...] = (
    ".env",
    ".env.*",
    "*.pyc",
    "*.pyo",
    "*.log",
    "*.bak",
    "*.tmp",
    "Sample Superstore Dashboard.twbx",
    "sample_-_superstore.xls",
    "sample_-_superstore.xlsx",
    "Tableau Calculations.twbx",
    "Tableau Dashboards.twbx",
    "Tableau LOD Expressions.twbx",
)

SECRET_PATTERNS: dict[str, re.Pattern[str]] = {
    "generic_key": re.compile(
        r"(?i)(api_key|secret|password|passwd|pwd|token)[\"']?\s*[:=]\s*[\"'][^\"']+[\"']"
    ),
    "aws_key": re.compile(r"AKIA[0-9A-Z]{16}"),
    "private_key": re.compile(r"-----BEGIN PRIVATE KEY-----\r?\n[A-Za-z0-9+/=\r\n]{20,}"),
}

DEFAULT_INCLUDE_ROOTS: tuple[str, ...] = (
    "README.md",
    "pyproject.toml",
    "Demos/tableau_document_api",
    "Demos/tableau_hierarchy_navigator",
    "scripts/package_public_demo.py",
)


@dataclass(frozen=True)
class PackagingConfig:

    include_roots: tuple[str, ...] = DEFAULT_INCLUDE_ROOTS
    exclude_dirs: tuple[str, ...] = DEFAULT_EXCLUDE_DIRS
    exclude_file_patterns: tuple[str, ...] = DEFAULT_EXCLUDE_FILE_PATTERNS
    text_scan_extensions: tuple[str, ...] = (
        ".py",
        ".js",
        ".json",
        ".bat",
        ".ps1",
        ".md",
        ".txt",
        ".toml",
        ".yaml",
        ".yml",
        ".cfg",
        ".ini",
        ".twb",
    )


@dataclass(frozen=True)
class Manifest:

    schema_version: int
    tool_version: str
    repo_root: str
    config: dict
    files: list[dict]
    secret_findings: list[dict]
    summary: dict

    def to_dict(self) -> dict:
        return {
            "schemaVersion": self.schema_version,
            "toolVersion": self.tool_version,
            "repoRoot": self.repo_root,
            "config": self.config,
            "files": self.files,
            "secretFindings": self.secret_findings,
            "summary": self.summary,
        }


def _is_excluded_dir(name: str, exclude_dirs: Iterable[str]) -> bool:
    return name in exclude_dirs


def _is_excluded_file(name: str, patterns: Iterable[str]) -> bool:
    return any(fnmatch(name, pattern) for pattern in patterns)


def _scan_secrets(content: str) -> list[str]:
    return [label for label, pattern in SECRET_PATTERNS.items() if pattern.search(content)]


def _iter_files(
    repo_root: Path,
    config: PackagingConfig,
) -> Iterable[Path]:
    seen: set[Path] = set()
    for rel in config.include_roots:
        anchor = (repo_root / rel).resolve()
        if not anchor.exists():
            continue
        if anchor.is_file():
            if anchor not in seen and not _is_excluded_file(anchor.name, config.exclude_file_patterns):
                seen.add(anchor)
                yield anchor
            continue
        for path in sorted(anchor.rglob("*")):
            if path in seen or not path.is_file():
                continue
            parts = path.relative_to(repo_root).parts
            if any(_is_excluded_dir(part, config.exclude_dirs) for part in parts[:-1]):
                continue
            if _is_excluded_dir(path.name, config.exclude_dirs):
                continue
            if _is_excluded_file(path.name, config.exclude_file_patterns):
                continue
            seen.add(path)
            yield path


def _sha256(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(65536), b""):
            digest.update(chunk)
    return digest.hexdigest()


def build_manifest(repo_root: Path, config: PackagingConfig | None = None) -> Manifest:
    cfg = config or PackagingConfig()
    repo_root = Path(repo_root).resolve()

    files: list[dict] = []
    secret_findings: list[dict] = []

    for path in _iter_files(repo_root, cfg):
        rel = path.relative_to(repo_root).as_posix()
        if path.suffix.lower() in cfg.text_scan_extensions:
            try:
                text = path.read_text(encoding="utf-8", errors="ignore")
            except OSError:
                text = ""
            secrets = _scan_secrets(text)
            if secrets:
                secret_findings.append({"file": rel, "types": secrets})
                continue
        files.append(
            {
                "path": rel,
                "sha256": _sha256(path),
                "size": path.stat().st_size,
            }
        )

    files.sort(key=lambda item: item["path"])
    secret_findings.sort(key=lambda item: item["file"])

    return Manifest(
        schema_version=MANIFEST_SCHEMA_VERSION,
        tool_version=TOOL_VERSION,
        repo_root=str(repo_root),
        config={
            "includeRoots": list(cfg.include_roots),
            "excludeDirs": list(cfg.exclude_dirs),
            "excludeFilePatterns": list(cfg.exclude_file_patterns),
            "textScanExtensions": list(cfg.text_scan_extensions),
        },
        files=files,
        secret_findings=secret_findings,
        summary={
            "fileCount": len(files),
            "totalBytes": sum(item["size"] for item in files),
            "secretBlocks": len(secret_findings),
        },
    )


def write_manifest(
    repo_root: Path,
    output_path: Path,
    config: PackagingConfig | None = None,
) -> Manifest:
    manifest = build_manifest(repo_root, config)
    output_path = Path(output_path)
    output_path.parent.mkdir(parents=True, exist_ok=True)
    payload = json.dumps(manifest.to_dict(), indent=2, ensure_ascii=False)
    output_path.write_text(payload, encoding="utf-8")
    return manifest


def pack(
    repo_root: Path,
    output_zip: Path,
    config: PackagingConfig | None = None,
) -> Manifest:
    repo_root = Path(repo_root).resolve()
    output_zip = Path(output_zip)
    manifest = build_manifest(repo_root, config)

    if manifest.summary["secretBlocks"]:
        raise RuntimeError(
            "Se detectaron secretos en archivos publicables; empaquetado abortado. "
            f"Ver 'secretFindings': {manifest.secret_findings}"
        )
    if manifest.summary["fileCount"] == 0:
        raise RuntimeError(
            "El allowlist no resolvió ningún archivo publicable; revisa includeRoots."
        )

    output_zip.parent.mkdir(parents=True, exist_ok=True)
    fixed_ts = (1980, 1, 1, 0, 0, 0)

    with zipfile.ZipFile(output_zip, "w", compression=zipfile.ZIP_DEFLATED) as archive:
        for item in manifest.files:
            info = zipfile.ZipInfo(filename=item["path"], date_time=fixed_ts)
            info.compress_type = zipfile.ZIP_DEFLATED
            info.external_attr = (0o644 & 0xFFFF) << 16
            with (repo_root / item["path"]).open("rb") as source:
                archive.writestr(info, source.read())
        manifest_info = zipfile.ZipInfo(filename="MANIFEST.json", date_time=fixed_ts)
        manifest_info.compress_type = zipfile.ZIP_DEFLATED
        manifest_info.external_attr = (0o644 & 0xFFFF) << 16
        archive.writestr(
            manifest_info,
            json.dumps(manifest.to_dict(), indent=2, ensure_ascii=False).encode("utf-8"),
        )

    return manifest


def _parse_args(argv: list[str] | None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description=(
            "Empaqueta y manifiesta la demo pública del Migrador "
            "(sin secretos ni datos de cliente)."
        ),
        epilog=(
            "Ejemplo: uv run python scripts/package_public_demo.py "
            "--output dist/public_demo.zip"
        ),
    )
    parser.add_argument("--repo-root", default=str(REPO_ROOT), help="Raíz del repositorio")
    parser.add_argument(
        "--output",
        default=str(REPO_ROOT / "dist" / "public_demo.zip"),
        help="Ruta de salida (.zip empaquetado o .json sólo manifiesto)",
    )
    parser.add_argument(
        "--manifest-only",
        action="store_true",
        help="Sólo escribir el manifiesto JSON, sin crear ZIP",
    )
    return parser.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    args = _parse_args(argv)
    repo_root = Path(args.repo_root).resolve()
    output = Path(args.output)

    if args.manifest_only or output.suffix.lower() == ".json":
        manifest = write_manifest(repo_root, output)
    else:
        try:
            manifest = pack(repo_root, output)
        except RuntimeError as error:
            print(f"[ERROR] {error}", file=sys.stderr)
            return 2

    summary = manifest.summary
    print(f"Archivos publicables: {summary['fileCount']}")
    print(f"Bytes totales:        {summary['totalBytes']}")
    if summary["secretBlocks"]:
        print(f"[WARN] Secretos bloqueados: {summary['secretBlocks']}")
        for finding in manifest.secret_findings:
            print(f"   - {finding['file']}: {', '.join(finding['types'])}")
    print(f"Salida:               {output}")
    return 0

if __name__ == "__main__":
    sys.exit(main())
