from __future__ import annotations

import hashlib
import re
from bisect import bisect_left
from dataclasses import dataclass
from pathlib import Path
from typing import Any
from zipfile import ZipFile

REDACTED = "[REDACTED]"
_MAX_SCAN_FILE_BYTES = 4 * 1024 * 1024
_TEXT_SUFFIXES = {
    ".json",
    ".xml",
    ".twb",
    ".tmdl",
    ".m",
    ".pq",
    ".txt",
    ".yaml",
    ".yml",
    ".query",
    ".config",
    ".js",
    ".ts",
    ".csv",
}
_ARCHIVE_SUFFIXES = {".pbit", ".zip", ".twbx"}
_SENSITIVE_KEY = re.compile(
    r"(?:secret[_-]?access[_-]?key|private[_-]?key|signing[_-]?key|"
    r"password|passwd|pwd|secret|token|api[_-]?key|access[_-]?token|"
    r"refresh[_-]?token|client[_-]?secret|authorization|sig)",
    re.IGNORECASE,
)
_PLACEHOLDER = re.compile(
    r"^(?:\*+|x+|<[^>]+>|your[_ -].*|change[_ -].*|none|null|false|true|"
    r"credential\.current\(\)|environment\.[a-z_]+)$",
    re.IGNORECASE,
)

_QUOTED_ASSIGNMENT = re.compile(
    r"(?P<key>secret[_-]?access[_-]?key|private[_-]?key|signing[_-]?key|"
    r"password|passwd|pwd|secret|token|api[_-]?key|access[_-]?token|"
    r"refresh[_-]?token|client[_-]?secret|authorization|sig)"
    r'["\']?\s*(?P<sep>[:=]\s*)(?P<quote>["\'])(?P<value>.*?)(?P=quote)',
    re.IGNORECASE,
)
_UNQUOTED_ASSIGNMENT = re.compile(
    r"(?P<key>secret[_-]?access[_-]?key|private[_-]?key|signing[_-]?key|"
    r"password|passwd|pwd|secret|token|api[_-]?key|access[_-]?token|"
    r"refresh[_-]?token|client[_-]?secret|authorization|sig)"
    r'(?P<sep>\s*[:=]\s*)(?P<value>[^;,&\s\]\}\)\'"][^;,&\s\]\}\)]*)',
    re.IGNORECASE,
)
_CONNECTION_STRING = re.compile(
    r"(?P<key>secret[_ -]?access[_ -]?key|private[_ -]?key|signing[_ -]?key|"
    r"password|pwd|user\s+id|uid|secret|access[_ -]?token)"
    r"(?P<sep>\s*=\s*)(?P<value>[^;\r\n]+)",
    re.IGNORECASE,
)
_BEARER = re.compile(r"(?P<prefix>\bBearer\s+)(?P<value>[A-Za-z0-9._~+/=-]{8,})", re.IGNORECASE)
_AUTH_BASIC = re.compile(
    r"(?P<prefix>\bAuthorization\s*:\s*Basic\s+)(?P<value>[A-Za-z0-9+/=._~-]{4,})",
    re.IGNORECASE,
)
_AUTH_DIGEST = re.compile(
    r"(?P<prefix>\bAuthorization\s*:\s*Digest\s+)(?P<value>[^\r\n;]+)",
    re.IGNORECASE,
)
_URL_USERINFO = re.compile(
    r"(?P<prefix>[a-zA-Z][a-zA-Z0-9+.-]*://)(?P<value>[^\s/@:]+:[^\s/@]+)(?=@)"
)
_PEM_PRIVATE_KEY = re.compile(
    r"(?P<value>-----BEGIN [^-]+ PRIVATE KEY-----[\s\S]*?-----END [^-]+ PRIVATE KEY-----"
    r"|-----BEGIN [^-]+ PRIVATE KEY-----[^\r\n]*)"
)
_KNOWN_TOKEN = re.compile(
    r"(?<![A-Za-z0-9_])"
    r"(?P<value>(?:AKIA[0-9A-Z]{12,}|ghp_[A-Za-z0-9]{12,}|sk_[A-Za-z0-9_-]{12,}))"
    r"(?![A-Za-z0-9_])"
)


@dataclass(frozen=True)
class CredentialFinding:
    kind: str
    severity: str
    source: str
    line: int | None
    message: str

    def to_dict(self) -> dict[str, Any]:
        return {
            "kind": self.kind,
            "severity": self.severity,
            "source": self.source,
            "line": self.line,
            "message": self.message,
        }


@dataclass(frozen=True)
class CredentialScanReport:
    findings: tuple[CredentialFinding, ...] = ()
    scanned_files: int = 0
    redactions: int = 0
    skipped_files: int = 0

    @property
    def has_credential_risk(self) -> bool:
        return bool(self.findings)

    @property
    def status(self) -> str:
        if self.has_credential_risk:
            return "warning"
        if self.skipped_files > 0:
            return "incomplete"
        return "clean"

    def to_dict(self) -> dict[str, Any]:
        return {
            "status": self.status,
            "has_credential_risk": self.has_credential_risk,
            "finding_count": len(self.findings),
            "redaction_count": self.redactions,
            "scanned_file_count": self.scanned_files,
            "skipped_file_count": self.skipped_files,
            "sanitized": True,
            "findings": [finding.to_dict() for finding in self.findings],
        }


def _is_literal(value: str) -> bool:
    cleaned = value.strip().strip("'\"")
    return bool(cleaned) and not _PLACEHOLDER.fullmatch(cleaned)


def _newline_offsets(text: str) -> list[int]:
    offsets: list[int] = []
    pos = text.find("\n")
    while pos != -1:
        offsets.append(pos)
        pos = text.find("\n", pos + 1)
    return offsets


def _line_number_at(newlines: list[int], offset: int) -> int:
    return bisect_left(newlines, offset) + 1


def _finding(
    kind: str, source: str, newlines: list[int], offset: int, key: str
) -> CredentialFinding:
    return CredentialFinding(
        kind=kind,
        severity="high" if kind in {"embedded_secret", "bearer_token"} else "warning",
        source=source,
        line=_line_number_at(newlines, offset),
        message=f"Possible embedded credential in field '{key}'. The value was redacted.",
    )


def _sanitize_text_python(
    text: str, *, source: str = "artifact"
) -> tuple[str, CredentialScanReport]:
    if not isinstance(text, str) or not text:
        return text, CredentialScanReport()

    newlines = _newline_offsets(text)
    findings: list[CredentialFinding] = []
    spans: list[tuple[int, int, str]] = []

    for pattern, kind in (
        (_QUOTED_ASSIGNMENT, "embedded_secret"),
        (_CONNECTION_STRING, "embedded_secret"),
        (_UNQUOTED_ASSIGNMENT, "embedded_secret"),
    ):
        for match in pattern.finditer(text):
            value = match.group("value")
            if (
                pattern is _UNQUOTED_ASSIGNMENT
                and match.group("key").lower() == "authorization"
                and value.lower() in {"bearer", "basic", "digest"}
            ):
                continue
            if not _is_literal(value):
                continue
            start, end = match.span("value")
            spans.append((start, end, REDACTED))
            findings.append(_finding(kind, source, newlines, match.start(), match.group("key")))

    for pattern, kind, label in (
        (_BEARER, "bearer_token", "Bearer"),
        (_AUTH_BASIC, "embedded_secret", "Authorization"),
        (_AUTH_DIGEST, "embedded_secret", "Authorization"),
        (_URL_USERINFO, "embedded_secret", "url_userinfo"),
        (_PEM_PRIVATE_KEY, "embedded_secret", "private_key"),
        (_KNOWN_TOKEN, "bearer_token", "token"),
    ):
        for match in pattern.finditer(text):
            value = match.group("value")
            if _is_literal(value):
                start, end = match.span("value")
                spans.append((start, end, REDACTED))
                findings.append(_finding(kind, source, newlines, match.start(), label))

    accepted: list[tuple[int, int, str]] = []
    for start, end, replacement in sorted(spans, key=lambda item: (item[0], -(item[1] - item[0]))):
        if accepted and start < accepted[-1][1]:
            if end > accepted[-1][1]:
                accepted[-1] = (accepted[-1][0], end, accepted[-1][2])
            continue
        accepted.append((start, end, replacement))

    if accepted:
        parts: list[str] = []
        cursor = 0
        for start, end, replacement in accepted:
            parts.append(text[cursor:start])
            parts.append(replacement)
            cursor = end
        parts.append(text[cursor:])
        sanitized = "".join(parts)
    else:
        sanitized = text

    unique_findings: list[CredentialFinding] = []
    seen: set[tuple[str, str, int | None]] = set()
    for finding in findings:
        key = (finding.kind, finding.source, finding.line)
        if key not in seen:
            unique_findings.append(finding)
            seen.add(key)
    report = CredentialScanReport(tuple(unique_findings), redactions=len(accepted))
    return sanitized, report


def _sanitize_json_value_python(
    value: Any, *, source: str = "artifact"
) -> tuple[Any, CredentialScanReport]:
    findings: list[CredentialFinding] = []
    redactions = 0

    def visit(item: Any, path: str) -> Any:
        nonlocal redactions
        if isinstance(item, str):
            safe, report = _sanitize_text_python(item, source=source)
            findings.extend(report.findings)
            redactions += report.redactions
            return safe
        if isinstance(item, dict):
            output: dict[Any, Any] = {}
            for key, child in item.items():
                key_text = str(key)
                if _SENSITIVE_KEY.search(key_text) and child not in (None, "", False):
                    output[key] = REDACTED
                    redactions += 1
                    findings.append(
                        CredentialFinding(
                            kind="sensitive_field",
                            severity="high",
                            source=source,
                            line=None,
                            message=f"Possible embedded credential in field '{key_text}'. The value was redacted.",
                        )
                    )
                else:
                    output[key] = visit(child, f"{path}.{key_text}")
            return output
        if isinstance(item, list):
            return [visit(child, f"{path}[{index}]") for index, child in enumerate(item)]
        if isinstance(item, tuple):
            return tuple(visit(child, f"{path}[{index}]") for index, child in enumerate(item))
        return item

    safe_value = visit(value, "root")
    unique: list[CredentialFinding] = []
    seen: set[tuple[str, str, int | None, str]] = set()
    for finding in findings:
        key = (finding.kind, finding.source, finding.line, finding.message)
        if key not in seen:
            unique.append(finding)
            seen.add(key)
    return safe_value, CredentialScanReport(tuple(unique), redactions=redactions)


def _merge_reports(
    reports: list[CredentialScanReport], *, scanned_files: int, skipped_files: int = 0
) -> CredentialScanReport:
    findings: list[CredentialFinding] = []
    seen: set[tuple[str, str, int | None, str]] = set()
    redactions = 0
    total_skipped = skipped_files
    for report in reports:
        redactions += report.redactions
        total_skipped += report.skipped_files
        for finding in report.findings:
            key = (finding.kind, finding.source, finding.line, finding.message)
            if key not in seen:
                findings.append(finding)
                seen.add(key)
    return CredentialScanReport(
        tuple(findings),
        scanned_files=scanned_files,
        redactions=redactions,
        skipped_files=total_skipped,
    )


def _scan_artifact_python(path: str | Path) -> CredentialScanReport:
    root = Path(path)
    reports: list[CredentialScanReport] = []
    scanned = 0
    skipped = 0

    if root.is_file() and root.suffix.lower() in _ARCHIVE_SUFFIXES:
        with ZipFile(root) as archive:
            for info in archive.infolist():
                if info.is_dir():
                    continue
                if info.file_size > _MAX_SCAN_FILE_BYTES:
                    skipped += 1
                    continue
                if Path(info.filename).suffix.lower() not in _TEXT_SUFFIXES:
                    skipped += 1
                    continue
                raw = archive.read(info)
                if b"\x00" in raw[:4096]:
                    skipped += 1
                    continue
                text = raw.decode("utf-8-sig", errors="replace")
                _, report = _sanitize_text_python(text, source=info.filename)
                reports.append(report)
                scanned += 1
        return _merge_reports(reports, scanned_files=scanned, skipped_files=skipped)

    if root.is_file():
        candidates = [root]
    elif root.is_dir():
        candidates = [p for p in root.rglob("*") if p.is_file()]
    else:
        return CredentialScanReport(skipped_files=1)

    for file_path in sorted(candidates):
        if file_path.stat().st_size > _MAX_SCAN_FILE_BYTES:
            skipped += 1
            continue
        if file_path.suffix.lower() not in _TEXT_SUFFIXES:
            skipped += 1
            continue
        raw = file_path.read_bytes()
        if b"\x00" in raw[:4096]:
            skipped += 1
            continue
        text = raw.decode("utf-8-sig", errors="replace")
        _, report = _sanitize_text_python(
            text, source=file_path.relative_to(root).as_posix() if root.is_dir() else file_path.name
        )
        reports.append(report)
        scanned += 1
    return _merge_reports(reports, scanned_files=scanned, skipped_files=skipped)


def _hash_safe_text_python(text: str) -> str:
    return hashlib.sha256(text.encode("utf-8")).hexdigest()


def _report_from_json_python(value: Any, *, source: str = "artifact") -> CredentialScanReport:
    _, report = _sanitize_json_value_python(value, source=source)
    return report


def sanitize_text(text: str, *, source: str = "artifact") -> tuple[str, CredentialScanReport]:
    from core.security import rust_credential_safety

    return rust_credential_safety.sanitize_text(text, source=source)


def sanitize_json_value(
    value: Any, *, source: str = "artifact"
) -> tuple[Any, CredentialScanReport]:
    from core.security import rust_credential_safety

    return rust_credential_safety.sanitize_json_value(value, source=source)


def scan_artifact(path: str | Path) -> CredentialScanReport:
    from core.security import rust_credential_safety

    return rust_credential_safety.scan_artifact(path)


def hash_safe_text(text: str) -> str:
    from core.security import rust_credential_safety

    return rust_credential_safety.hash_safe_text(text)


def report_from_json(value: Any, *, source: str = "artifact") -> CredentialScanReport:
    from core.security import rust_credential_safety

    return rust_credential_safety.report_from_json(value, source=source)


__all__ = [
    "CredentialFinding",
    "CredentialScanReport",
    "REDACTED",
    "hash_safe_text",
    "report_from_json",
    "sanitize_json_value",
    "sanitize_text",
    "scan_artifact",
]
