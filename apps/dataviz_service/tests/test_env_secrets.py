from pathlib import Path

import pytest

from apps.dataviz_service.env_secrets import read_secret

NAME = "DATAVIZ_TEST_SECRET"


def _clear(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.delenv(NAME, raising=False)
    monkeypatch.delenv(f"{NAME}_FILE", raising=False)


def test_read_secret_requires_exactly_one_source(monkeypatch: pytest.MonkeyPatch, tmp_path: Path) -> None:
    _clear(monkeypatch)
    with pytest.raises(ValueError, match="Set exactly one of DATAVIZ_TEST_SECRET or DATAVIZ_TEST_SECRET_FILE"):
        read_secret(NAME)

    secret_file = tmp_path / "secret"
    secret_file.write_text("  from-file \n", encoding="utf-8")
    monkeypatch.setenv(f"{NAME}_FILE", str(secret_file))
    assert read_secret(NAME) == "from-file"

    monkeypatch.setenv(NAME, "inline")
    with pytest.raises(ValueError, match="Set exactly one of DATAVIZ_TEST_SECRET or DATAVIZ_TEST_SECRET_FILE"):
        read_secret(NAME)

    monkeypatch.setenv(NAME, "")
    assert read_secret(NAME) == "from-file"


def test_read_secret_strips_value_and_rejects_empty_secret(
    monkeypatch: pytest.MonkeyPatch, tmp_path: Path
) -> None:
    _clear(monkeypatch)
    monkeypatch.setenv(NAME, " inline ")
    assert read_secret(NAME) == "inline"

    monkeypatch.setenv(NAME, "   ")
    with pytest.raises(ValueError, match="DATAVIZ_TEST_SECRET must not be empty"):
        read_secret(NAME)

    empty_file = tmp_path / "empty"
    empty_file.write_text("  \n", encoding="utf-8")
    monkeypatch.delenv(NAME)
    monkeypatch.setenv(f"{NAME}_FILE", str(empty_file))
    with pytest.raises(ValueError, match="DATAVIZ_TEST_SECRET must not be empty"):
        read_secret(NAME)
