
from __future__ import annotations

from deploy.self_hosted.contracts import (
    SEMVER_RE,
    CompatibilityPolicy,
    VersionCompatibility,
    VersionIncompatibilityError,
)


def parse_version(version: str) -> tuple[int, int, int]:
    match = SEMVER_RE.match(version.strip())
    if not match:
        raise VersionIncompatibilityError(
            f"Invalid SemVer string: {version!r}",
            status_code=400,
            error_code="INVALID_SEMVER",
        )
    return int(match.group("major")), int(match.group("minor")), int(match.group("patch"))


def _distance_ok(
    current: tuple[int, int, int],
    artifact: tuple[int, int, int],
    policy: CompatibilityPolicy,
) -> bool:
    cur_maj, cur_min, _ = current
    art_maj, art_min, _ = artifact
    if policy is CompatibilityPolicy.EXACT:
        return current == artifact
    if policy is CompatibilityPolicy.PATCH_ONLY:
        return cur_maj == art_maj and cur_min == art_min
    if policy is CompatibilityPolicy.MINOR_AND_PATCH:
        return cur_maj == art_maj
    return True


def is_compatible(
    current_version: str,
    artifact_version: str,
    compatibility: VersionCompatibility,
) -> bool:
    current = parse_version(current_version)
    artifact = parse_version(artifact_version)

    if compatibility.min_version is not None and current < parse_version(compatibility.min_version):
        return False
    if compatibility.max_version is not None and current > parse_version(compatibility.max_version):
        return False
    return _distance_ok(current, artifact, compatibility.policy)


def assert_compatible(
    current_version: str,
    artifact_version: str,
    compatibility: VersionCompatibility,
) -> None:
    if not is_compatible(current_version, artifact_version, compatibility):
        raise VersionIncompatibilityError(
            f"Artifact v{artifact_version} is not compatible with current v{current_version} "
            f"under policy {compatibility.policy.value}",
            status_code=409,
            error_code="VERSION_INCOMPATIBLE",
        )
