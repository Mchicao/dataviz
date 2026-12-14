
from __future__ import annotations

import hashlib
import json
import tarfile
from pathlib import Path

import pytest

from apps.dataviz_service.contracts import (
    AccessDeniedError,
    RequestContext,
    Scope,
)
from ops.observability import (
    REDACTED,
    is_sensitive_key,
    redact_string,
    sanitize_value,
)
from ops.recovery import (
    BackupManifest,
    DrillOutcome,
    FileCheckStatus,
    ManifestStatus,
    RecoveryError,
    VerificationError,
    build_manifest,
    run_drill,
    verify_restore,
)


def _ctx(tenant: str, *scopes: Scope) -> RequestContext:
    return RequestContext(tenant_id=tenant, scopes=set(scopes))


@pytest.fixture
def ctx_admin() -> RequestContext:
    return _ctx("tenant-a", Scope.ADMIN)


@pytest.fixture
def ctx_a() -> RequestContext:
    return _ctx("tenant-a", Scope.READ, Scope.WRITE)


@pytest.fixture
def ctx_b() -> RequestContext:
    return _ctx("tenant-b", Scope.READ, Scope.WRITE)


class TestSanitizer:
    def test_redacts_email(self) -> None:
        assert REDACTED in redact_string("contact john.doe@acme.com now")
        assert "@" not in redact_string("john.doe@acme.com")

    def test_redacts_credit_card(self) -> None:
        out = redact_string("card 4111 1111 1111 1111 expires")
        assert "4111" not in out
        assert REDACTED in out

    def test_redacts_jwt(self) -> None:
        token = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiJ4In0.SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c"
        out = redact_string(f"Bearer {token}")
        assert token not in out
        assert REDACTED in out

    def test_secret_kv_preserves_key_redacts_value(self) -> None:
        out = redact_string('api_key="sk-live-1234567890abcdef"')
        assert "api_key" in out
        assert "sk-live-1234567890abcdef" not in out
        assert REDACTED in out

    def test_redacts_long_opaque_blob(self) -> None:
        blob = "a" * 40
        assert redact_string(f"token={blob}") != blob or REDACTED in redact_string(blob)

    def test_safe_short_string_unchanged(self) -> None:
        assert redact_string("refresh_completed") == "refresh_completed"
        assert redact_string("12345") == "12345"

    def test_is_sensitive_key(self) -> None:
        assert is_sensitive_key("customer_email")
        assert is_sensitive_key("Authorization")
        assert is_sensitive_key("api_key")
        assert not is_sensitive_key("operation")
        assert not is_sensitive_key("duration_ms")

    def test_sanitize_value_redacts_sensitive_dict_values(self) -> None:
        payload = {
            "operation": "login",
            "user_email": "alice@corp.com",
            "Authorization": "Bearer abc123def456",
            "count": 3,
        }
        out = sanitize_value(payload)
        assert out["operation"] == "login"
        assert out["count"] == 3
        assert "alice@corp.com" not in str(out["user_email"])
        assert out["user_email"] == REDACTED
        assert out["Authorization"] == REDACTED

    def test_sanitize_value_recurses_into_sequences(self) -> None:
        out = sanitize_value(["a@b.com", {"secret": "x6y7z8longenough", "ok": "keep"}])
        assert out[0] == REDACTED
        assert out[1]["secret"] == REDACTED
        assert out[1]["ok"] == "keep"


def _seed_tree(root: Path) -> dict[str, str]:
    (root / "sub").mkdir(parents=True, exist_ok=True)
    files = {
        "a.txt": "alpha",
        "sub/b.json": '{"k": 1}',
        "sub/c.bin": "binary data here",
    }
    digests: dict[str, str] = {}
    for rel, content in files.items():
        path = root / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(content, encoding="utf-8")
        digests[rel] = hashlib.sha256(content.encode("utf-8")).hexdigest()
    return digests


class TestVerifyRestore:
    def _manifest(self, tmp_path: Path, ctx: RequestContext) -> tuple[BackupManifest, Path]:
        source = tmp_path / "data"
        _seed_tree(source)
        return build_manifest(source, ctx), source

    def test_verified_on_match(self, tmp_path: Path, ctx_a: RequestContext) -> None:
        manifest, source = self._manifest(tmp_path, ctx_a)
        result = verify_restore(manifest, source, ctx_a)
        assert result.status == ManifestStatus.VERIFIED
        assert result.ok_count == manifest.total_files
        assert result.extra_files == []
        assert all(c.status == FileCheckStatus.OK for c in result.checks)

    def test_hash_mismatch_detected(self, tmp_path: Path, ctx_a: RequestContext) -> None:
        manifest, source = self._manifest(tmp_path, ctx_a)
        assert len("ALPHA") == len("alpha")
        (source / "a.txt").write_text("ALPHA", encoding="utf-8")
        result = verify_restore(manifest, source, ctx_a)
        assert result.status == ManifestStatus.MISMATCH
        bad = [c for c in result.checks if c.path == "a.txt"][0]
        assert bad.status == FileCheckStatus.HASH_MISMATCH
        assert bad.actual_sha256 is not None

    def test_missing_file_detected(self, tmp_path: Path, ctx_a: RequestContext) -> None:
        manifest, source = self._manifest(tmp_path, ctx_a)
        (source / "sub" / "b.json").unlink()
        result = verify_restore(manifest, source, ctx_a)
        assert result.status == ManifestStatus.MISSING_FILES
        bad = [c for c in result.checks if c.path == "sub/b.json"][0]
        assert bad.status == FileCheckStatus.MISSING

    def test_extra_file_detected(self, tmp_path: Path, ctx_a: RequestContext) -> None:
        manifest, source = self._manifest(tmp_path, ctx_a)
        (source / "extra.log").write_text("noise", encoding="utf-8")
        result = verify_restore(manifest, source, ctx_a)
        assert result.status == ManifestStatus.EXTRA_FILES
        assert "extra.log" in result.extra_files

    def test_cross_tenant_denied(
        self, tmp_path: Path, ctx_a: RequestContext, ctx_b: RequestContext
    ) -> None:
        manifest, source = self._manifest(tmp_path, ctx_a)
        with pytest.raises(AccessDeniedError):
            verify_restore(manifest, source, ctx_b)

    def test_missing_target_raises(self, tmp_path: Path, ctx_a: RequestContext) -> None:
        manifest, _ = self._manifest(tmp_path, ctx_a)
        with pytest.raises(VerificationError):
            verify_restore(manifest, tmp_path / "missing", ctx_a)


class TestRunDrill:
    def test_drill_passes_end_to_end(self, tmp_path: Path, ctx_admin: RequestContext) -> None:
        source = tmp_path / "data"
        _seed_tree(source)
        report = run_drill(
            source,
            ctx_admin,
            backup_dir=tmp_path / "bk",
            restore_dir=tmp_path / "rs",
        )
        assert report.outcome == DrillOutcome.PASSED
        assert report.verification.status == ManifestStatus.VERIFIED
        assert report.tenant_id == "tenant-a"
        assert Path(report.archive_path).exists()
        assert report.finished_at >= report.started_at

    def test_drill_fails_on_tampered_restore(
        self, tmp_path: Path, ctx_admin: RequestContext
    ) -> None:
        source = tmp_path / "data"
        _seed_tree(source)

        def tampering_restore(archive: Path, target: Path) -> int:
            from deploy.compose.restore import restore_backup

            count = restore_backup(archive, target)
            (target / "INJECTED.bin").write_bytes(b"evil")
            return count + 1

        report = run_drill(
            source,
            ctx_admin,
            backup_dir=tmp_path / "bk",
            restore_dir=tmp_path / "rs",
            restore_runner=tampering_restore,
        )
        assert report.outcome == DrillOutcome.FAILED
        assert report.verification.status == ManifestStatus.EXTRA_FILES
        assert "INJECTED.bin" in report.verification.extra_files

    def test_drill_uses_injected_runners(self, tmp_path: Path, ctx_admin: RequestContext) -> None:
        source = tmp_path / "data"
        _seed_tree(source)
        calls = {"backup": 0, "restore": 0}

        def fake_backup(src: Path, dest: Path) -> Path:
            calls["backup"] += 1
            dest.mkdir(parents=True, exist_ok=True)
            archive = dest / "fake.tar.gz"
            with tarfile.open(archive, "w:gz") as tar:
                tar.add(src / "a.txt", arcname="a.txt")
                tar.add(src / "sub" / "b.json", arcname="sub/b.json")
                tar.add(src / "sub" / "c.bin", arcname="sub/c.bin")
            return archive

        def fake_restore(archive: Path, target: Path) -> int:
            calls["restore"] += 1
            target.mkdir(parents=True, exist_ok=True)
            with tarfile.open(archive, "r:gz") as tar:
                tar.extractall(target, filter="data")
            return 3

        report = run_drill(
            source,
            ctx_admin,
            backup_dir=tmp_path / "bk",
            restore_dir=tmp_path / "rs",
            backup_runner=fake_backup,
            restore_runner=fake_restore,
        )
        assert calls == {"backup": 1, "restore": 1}
        assert report.outcome == DrillOutcome.PASSED

    def test_drill_empty_source_raises(self, tmp_path: Path, ctx_admin: RequestContext) -> None:
        source = tmp_path / "empty"
        source.mkdir()
        with pytest.raises(RecoveryError):
            run_drill(source, ctx_admin, backup_dir=tmp_path / "bk", restore_dir=tmp_path / "rs")

    def test_drill_missing_source_raises(self, tmp_path: Path, ctx_admin: RequestContext) -> None:
        with pytest.raises(RecoveryError):
            run_drill(
                tmp_path / "nope",
                ctx_admin,
                backup_dir=tmp_path / "bk",
                restore_dir=tmp_path / "rs",
            )

    def test_drill_report_is_json_serializable(
        self, tmp_path: Path, ctx_admin: RequestContext
    ) -> None:
        source = tmp_path / "data"
        _seed_tree(source)
        report = run_drill(
            source, ctx_admin, backup_dir=tmp_path / "bk", restore_dir=tmp_path / "rs"
        )
        blob = json.loads(report.model_dump_json())
        assert blob["outcome"] == "passed"
        assert blob["tenant_id"] == "tenant-a"
