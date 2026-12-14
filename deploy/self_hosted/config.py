
from __future__ import annotations

import os
from collections.abc import Mapping

from deploy.self_hosted.contracts import ConfigValidationError, InstallConfig

REQUIRED_KEYS = ("DATAVIZ_DATA_DIR", "DATAVIZ_DATABASE_PATH", "DATAVIZ_ARTIFACT_DESCRIPTOR")


def _get(key: str, env: Mapping[str, str], overrides: Mapping[str, str]) -> str:
    if key in overrides:
        return str(overrides[key])
    return env.get(key, "")


def load_config(
    env: Mapping[str, str] | None = None,
    *,
    overrides: Mapping[str, str] | None = None,
) -> InstallConfig:
    env = env if env is not None else os.environ
    overrides = overrides or {}

    missing = [k for k in REQUIRED_KEYS if not _get(k, env, overrides).strip()]
    if missing:
        raise ConfigValidationError(
            f"Missing required configuration keys: {', '.join(missing)}",
            status_code=400,
            error_code="MISSING_REQUIRED_KEYS",
        )

    try:
        return InstallConfig(
            data_dir=_get("DATAVIZ_DATA_DIR", env, overrides),
            port=int(_get("DATAVIZ_PORT", env, overrides) or "8000"),
            env=_get("DATAVIZ_ENV", env, overrides) or "production",
            database_path=_get("DATAVIZ_DATABASE_PATH", env, overrides),
            artifact_descriptor_path=_get("DATAVIZ_ARTIFACT_DESCRIPTOR", env, overrides),
        )
    except ValueError as err:
        raise ConfigValidationError(
            f"Invalid configuration: {err}",
            status_code=400,
            error_code="INVALID_CONFIG",
        ) from err
