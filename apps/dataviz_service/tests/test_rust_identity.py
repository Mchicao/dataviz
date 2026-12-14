from __future__ import annotations

import base64
import json
import logging
import subprocess
from datetime import UTC, datetime, timedelta, timezone
from pathlib import Path
from typing import Any

import jwt
import pytest
from cryptography.hazmat.primitives.asymmetric import ec, rsa
from jwt.algorithms import ECAlgorithm, RSAAlgorithm

from apps.dataviz_service.contracts import Scope
from apps.dataviz_service.security import identity as identity_module
from apps.dataviz_service.security import rust_identity
from apps.dataviz_service.security.identity import (
    JWTVerifier,
    OIDCBoundary,
    OIDCTokenError,
    Principal,
)
from apps.dataviz_service.security.rust_identity import (
    BINARY_ENV,
    MODE_ENV,
    PROTOCOL,
    RustServiceIdentityError,
)
from core.rust_binary import workspace_binary

REPO_ROOT = Path(__file__).resolve().parents[3]
RELEASE_BINARY = (
    workspace_binary("dataviz-service-identity")
)

ISSUER = "https://identity.example.test"
AUDIENCE = "dataviz-api"
TENANT_A = "tenant-alpha"


@pytest.fixture
def release_binary(monkeypatch: pytest.MonkeyPatch) -> Path:
    assert RELEASE_BINARY.is_file(), f"Missing release binary at {RELEASE_BINARY}"
    monkeypatch.setenv(BINARY_ENV, str(RELEASE_BINARY))
    return RELEASE_BINARY


@pytest.fixture
def rsa_materials() -> tuple[Any, Any, dict[str, Any]]:
    key_1 = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    key_2 = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    jwk_1 = RSAAlgorithm.to_jwk(key_1.public_key(), as_dict=True)
    jwk_2 = RSAAlgorithm.to_jwk(key_2.public_key(), as_dict=True)
    jwk_1["kid"] = "k1"
    jwk_2["kid"] = "k2"
    return key_1, key_2, {"keys": [jwk_1, jwk_2]}


def _sign_token(
    private_key: Any,
    *,
    algorithm: str = "RS256",
    headers: dict[str, Any] | None = None,
    **overrides: Any,
) -> str:
    now = datetime.now(UTC)
    claims: dict[str, Any] = {
        "sub": "user-1",
        "iss": ISSUER,
        "aud": [AUDIENCE, "extra-aud"],
        "tenant_id": TENANT_A,
        "scope": "dataviz:read jobs:run admin:all unknown:scope",
        "roles": [" analyst ", "viewer"],
        "email": "user1@example.test",
        "iat": now,
        "exp": now + timedelta(minutes=5),
    }
    claims.update(overrides)
    hdr = {"kid": "k1"} if headers is None else headers
    return jwt.encode(claims, private_key, algorithm=algorithm, headers=hdr)


@pytest.mark.parametrize("mode", ["python", "shadow", "rust"])
def test_jwt_verifier_success_and_rejection_parity_across_modes(
    monkeypatch: pytest.MonkeyPatch,
    caplog: pytest.LogCaptureFixture,
    release_binary: Path,
    rsa_materials: tuple[Any, Any, dict[str, Any]],
    mode: str,
) -> None:
    monkeypatch.setenv(MODE_ENV, mode)
    key_1, key_2, jwks = rsa_materials

    with pytest.raises(ValueError, match="jwks_by_issuer must not be empty"):
        JWTVerifier(jwks_by_issuer={}, trusted_audiences={AUDIENCE})
    with pytest.raises(ValueError, match="trusted_audiences must not be empty"):
        JWTVerifier(jwks_by_issuer={ISSUER: jwks}, trusted_audiences=set())
    for forbidden_alg in ("none", "NONE", "None", "HS256", "hs512"):
        with pytest.raises(ValueError, match="explicitly forbidden"):
            JWTVerifier(
                jwks_by_issuer={ISSUER: jwks},
                trusted_audiences={AUDIENCE},
                algorithms=(forbidden_alg,),
            )

    verifier = JWTVerifier(
        jwks_by_issuer={ISSUER: jwks},
        trusted_audiences={AUDIENCE},
        algorithms=("RS256", "ES256"),
        clock_skew_seconds=30,
    )

    principal = verifier.verify(_sign_token(key_2, headers={"kid": "k2"}))
    assert isinstance(principal, Principal)
    assert principal.id == "user-1"
    assert principal.tenant_id == TENANT_A
    assert principal.issuer == ISSUER
    assert principal.audiences == frozenset({AUDIENCE, "extra-aud"})
    assert principal.scopes == frozenset({Scope.READ, Scope.RUN, Scope.ADMIN})
    assert principal.roles == frozenset({"analyst", "viewer"})
    assert principal.email == "user1@example.test"

    ec_key = ec.generate_private_key(ec.SECP256R1())
    ec_jwk = ECAlgorithm.to_jwk(ec_key.public_key(), as_dict=True)
    ec_verifier = JWTVerifier(
        jwks_by_issuer={ISSUER: {"keys": [ec_jwk]}},
        trusted_audiences={AUDIENCE},
    )
    ec_principal = ec_verifier.verify(_sign_token(ec_key, algorithm="ES256", headers={}))
    assert ec_principal.id == "user-1"

    with pytest.raises(OIDCTokenError) as empty_exc:
        verifier.verify("   ")
    assert empty_exc.value.status_code == 401
    assert empty_exc.value.error_code == "OIDC_TOKEN_INVALID"
    assert empty_exc.value.message == "Token string must not be empty."

    none_key: Any = None
    for bad_alg_token, expected_log in (
        (
            jwt.encode(
                {"sub": "u1", "iss": ISSUER, "aud": AUDIENCE, "tenant_id": TENANT_A, "exp": datetime.now(UTC) + timedelta(minutes=5)},
                none_key,
                algorithm="none",
            ),
            "OIDC JWT algorithm not permitted: none",
        ),
        (
            jwt.encode(
                {"sub": "u1", "iss": ISSUER, "aud": AUDIENCE, "tenant_id": TENANT_A, "exp": datetime.now(UTC) + timedelta(minutes=5)},
                "shared-secret-value-for-hs256-32bytes!",
                algorithm="HS256",
            ),
            "OIDC JWT algorithm not permitted: HS256",
        ),
        (
            _sign_token(key_1, headers={"kid": "k1"}),
            None,
        ),
    ):
        if expected_log is None:
            continue
        with caplog.at_level(logging.WARNING, logger=identity_module.logger.name):
            caplog.clear()
            with pytest.raises(OIDCTokenError) as err:
                verifier.verify(bad_alg_token)
        assert err.value.status_code == 401
        assert err.value.error_code == "OIDC_TOKEN_INVALID"
        assert [r.getMessage() for r in caplog.records if r.name == identity_module.logger.name] == [
            expected_log
        ]
        assert bad_alg_token not in caplog.text

    with caplog.at_level(logging.WARNING, logger=identity_module.logger.name):
        caplog.clear()
        with pytest.raises(OIDCTokenError):
            verifier.verify(_sign_token(key_1, iss="https://untrusted.example"))
    assert [r.getMessage() for r in caplog.records if r.name == identity_module.logger.name] == [
        "OIDC boundary: untrusted or missing issuer in unverified token"
    ]

    header_b64 = (
        base64.urlsafe_b64encode(
            json.dumps({"alg": "RS256", "typ": "JWT", "kid": 123}, separators=(",", ":")).encode()
        )
        .rstrip(b"=")
        .decode("ascii")
    )
    _, payload_b64, sig_b64 = _sign_token(key_1).split(".")
    bad_kid_token = f"{header_b64}.{payload_b64}.{sig_b64}"
    with caplog.at_level(logging.WARNING, logger=identity_module.logger.name):
        caplog.clear()
        with pytest.raises(OIDCTokenError):
            verifier.verify(bad_kid_token)
    assert [r.getMessage() for r in caplog.records if r.name == identity_module.logger.name] == [
        "OIDC JWT signature validation failed: InvalidTokenError"
    ]

    with monkeypatch.context() as mp:
        mp.setattr(jwt, "get_unverified_header", lambda _tok: {"alg": "RS256", "kid": 123})
        with caplog.at_level(logging.WARNING, logger=identity_module.logger.name):
            caplog.clear()
            with pytest.raises(OIDCTokenError):
                verifier.verify(_sign_token(key_1))
        assert [
            r.getMessage() for r in caplog.records if r.name == identity_module.logger.name
        ] == ["OIDC boundary: invalid kid header type 'int'"]

    with caplog.at_level(logging.WARNING, logger=identity_module.logger.name):
        caplog.clear()
        with pytest.raises(OIDCTokenError):
            verifier.verify(_sign_token(key_1, headers={}))
    assert [r.getMessage() for r in caplog.records if r.name == identity_module.logger.name] == [
        f"OIDC key lookup mismatch for issuer '{ISSUER}', kid 'None': found 2 candidates"
    ]

    dup_jwk_a = dict(jwks["keys"][0], kid="dup")
    dup_jwk_b = dict(jwks["keys"][1], kid="dup")
    dup_verifier = JWTVerifier(
        jwks_by_issuer={ISSUER: {"keys": [dup_jwk_a, dup_jwk_b]}},
        trusted_audiences={AUDIENCE},
    )
    with caplog.at_level(logging.WARNING, logger=identity_module.logger.name):
        caplog.clear()
        with pytest.raises(OIDCTokenError):
            dup_verifier.verify(_sign_token(key_1, headers={"kid": "dup"}))
    assert [r.getMessage() for r in caplog.records if r.name == identity_module.logger.name] == [
        f"OIDC key lookup mismatch for issuer '{ISSUER}', kid 'dup': found 2 candidates"
    ]

    with caplog.at_level(logging.WARNING, logger=identity_module.logger.name):
        caplog.clear()
        with pytest.raises(OIDCTokenError):
            verifier.verify("not-a-jwt")
    assert [r.getMessage() for r in caplog.records if r.name == identity_module.logger.name] == [
        "OIDC JWT signature validation failed: DecodeError"
    ]

    with caplog.at_level(logging.WARNING, logger=identity_module.logger.name):
        caplog.clear()
        with pytest.raises(OIDCTokenError):
            verifier.verify(_sign_token(key_1, tenant_id="   "))
    assert [r.getMessage() for r in caplog.records if r.name == identity_module.logger.name] == [
        "OIDC boundary: missing or empty tenant_id claim"
    ]


@pytest.mark.parametrize("mode", ["python", "shadow", "rust"])
def test_oidc_boundary_claims_skew_and_warnings_parity_across_modes(
    monkeypatch: pytest.MonkeyPatch,
    caplog: pytest.LogCaptureFixture,
    release_binary: Path,
    mode: str,
) -> None:
    monkeypatch.setenv(MODE_ENV, mode)
    now = datetime(2026, 6, 1, 12, 0, 0, tzinfo=UTC)
    offset_tz = timezone(timedelta(hours=-3))

    with pytest.raises(ValueError, match="trusted_issuers must not be empty"):
        OIDCBoundary(trusted_issuers=set(), trusted_audiences={AUDIENCE})
    with pytest.raises(ValueError, match="trusted_audiences must not be empty"):
        OIDCBoundary(trusted_issuers={ISSUER}, trusted_audiences=set())
    with pytest.raises(ValueError, match="clock_skew_seconds must not be negative"):
        OIDCBoundary(trusted_issuers={ISSUER}, trusted_audiences={AUDIENCE}, clock_skew_seconds=-1)

    boundary = OIDCBoundary(
        trusted_issuers={ISSUER},
        trusted_audiences={AUDIENCE},
        clock_skew_seconds=30,
        clock=lambda: now,
    )

    principal = boundary.validate(
        {
            "sub": "  user-99  ",
            "iss": ISSUER,
            "aud": ["  dataviz-api  ", "dataviz-api", 42],
            "exp": (now - timedelta(seconds=20)).astimezone(offset_tz),
            "nbf": datetime(2026, 6, 1, 12, 0, 25),
            "iat": now + timedelta(seconds=25),
            "tenant_id": "  tenant-z  ",
            "scope": "dataviz:write ignored:scope",
            "roles": " editor   owner ",
            "email": 12345,
            "extra_obj": object(),
            "extra_nan": float("nan"),
        }
    )
    assert principal.id == "user-99"
    assert principal.tenant_id == "tenant-z"
    assert principal.audiences == frozenset({AUDIENCE})
    assert principal.scopes == frozenset({Scope.WRITE})
    assert principal.roles == frozenset({"editor", "owner"})
    assert principal.email is None
    assert principal.expires_at == now - timedelta(seconds=20)

    base_claims: dict[str, Any] = {
        "sub": "user-1",
        "iss": ISSUER,
        "aud": AUDIENCE,
        "exp": now + timedelta(minutes=5),
        "tenant_id": TENANT_A,
    }

    for key, bad_val, expected_msg in (
        ("sub", "  ", "OIDC boundary: missing or empty 'sub' claim."),
        ("iss", 99, "OIDC boundary: missing or empty 'iss' claim."),
        ("aud", ["  "], "OIDC boundary: missing or empty 'aud' claim."),
        ("exp", "2026-06-01", "OIDC boundary: 'exp' claim must be a datetime."),
        ("nbf", 12345, "OIDC boundary: 'nbf' claim must be a datetime."),
        ("iat", True, "OIDC boundary: 'iat' claim must be a datetime."),
    ):
        claims = dict(base_claims)
        claims[key] = bad_val
        with pytest.raises(OIDCTokenError) as exc_info:
            boundary.validate(claims)
        assert exc_info.value.message == expected_msg
        assert exc_info.value.status_code == 401
        assert exc_info.value.error_code == "OIDC_TOKEN_INVALID"

    warning_cases: list[tuple[dict[str, Any], str]] = [
        (
            {**base_claims, "iss": f" {ISSUER} "},
            f"OIDC boundary: untrusted issuer ' {ISSUER} '",
        ),
        (
            {**base_claims, "aud": ["wrong-aud", "another"]},
            "OIDC boundary: audience mismatch (['another', 'wrong-aud'])",
        ),
        (
            {**base_claims, "exp": now - timedelta(seconds=31)},
            f"OIDC boundary: token expired (exp={now - timedelta(seconds=31)}, now={now})",
        ),
        (
            {**base_claims, "nbf": now + timedelta(seconds=31)},
            f"OIDC boundary: token not yet valid (nbf={now + timedelta(seconds=31)}, now={now})",
        ),
        (
            {**base_claims, "iat": now + timedelta(seconds=31)},
            f"OIDC boundary: token issued in the future (iat={now + timedelta(seconds=31)}, now={now})",
        ),
        (
            {**base_claims, "tenant_id": ""},
            "OIDC boundary: missing or empty tenant_id claim",
        ),
    ]
    for claims, expected_warning in warning_cases:
        with caplog.at_level(logging.WARNING, logger=identity_module.logger.name):
            caplog.clear()
            with pytest.raises(OIDCTokenError) as exc_info:
                boundary.validate(claims)
        assert exc_info.value.status_code == 401
        assert exc_info.value.error_code == "OIDC_TOKEN_INVALID"
        assert [r.getMessage() for r in caplog.records if r.name == identity_module.logger.name] == [
            expected_warning
        ]


def test_bridge_and_binary_enforce_json_and_byte_budgets(
    monkeypatch: pytest.MonkeyPatch, release_binary: Path
) -> None:
    monkeypatch.setenv(MODE_ENV, "rust")
    now = datetime(2026, 6, 1, 12, 0, 0, tzinfo=UTC)
    boundary = OIDCBoundary(
        trusted_issuers={ISSUER},
        trusted_audiences={AUDIENCE},
        clock=lambda: now,
    )

    monkeypatch.setattr(rust_identity, "MAX_REQUEST_BYTES", 64)
    with pytest.raises(RustServiceIdentityError, match="request budget"):
        boundary.validate(
            {
                "sub": "u" * 128,
                "iss": ISSUER,
                "aud": AUDIENCE,
                "exp": now + timedelta(minutes=5),
                "tenant_id": TENANT_A,
            }
        )

    monkeypatch.setattr(rust_identity, "MAX_REQUEST_BYTES", 16 * 1024 * 1024)
    monkeypatch.setattr(rust_identity, "MAX_RESPONSE_BYTES", 32)
    with pytest.raises(RustServiceIdentityError, match="budget"):
        boundary.validate(
            {
                "sub": "user-1",
                "iss": ISSUER,
                "aud": AUDIENCE,
                "exp": now + timedelta(minutes=5),
                "tenant_id": TENANT_A,
            }
        )

    for bad_input in [
        b'{"protocol":"dataviz.service_identity.v1","op":"validate_verifier_config","has_jwks":true,"trusted_audiences":["a"],"algorithms":["RS256"],"op":"validate_verifier_config"}',
        b'{"protocol":"dataviz.service_identity.v1","op":"validate_verifier_config","has_jwks":true,"trusted_audiences":["a"],"algorithms":["RS256"]}trailing',
        b'{"protocol":"dataviz.service_identity.v1","op":"validate_verifier_config","has_jwks":NaN,"trusted_audiences":["a"],"algorithms":["RS256"]}',
        b'{"protocol":"dataviz.service_identity.v1","op":"validate_verifier_config","has_jwks":1e500,"trusted_audiences":["a"],"algorithms":["RS256"]}',
        b'{"protocol":"dataviz.service_identity.v1","op":"validate_verifier_config","has_jwks":true,"trusted_audiences":["a"],"algorithms":'
        + (b"[" * 70)
        + b"1"
        + (b"]" * 70)
        + b"}",
        b'{"protocol":"dataviz.service_identity.v1","op":"unknown_op"}',
    ]:
        proc = subprocess.run(
            [str(release_binary)],
            input=bad_input,
            capture_output=True,
            check=False,
            timeout=5,
        )
        assert proc.returncode == 0
        payload = json.loads(proc.stdout.decode("utf-8"))
        assert payload["protocol"] == PROTOCOL
        assert payload["status"] == "rejected"
