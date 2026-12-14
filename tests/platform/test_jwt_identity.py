
from datetime import UTC, datetime, timedelta

import jwt
import pytest
from cryptography.hazmat.primitives.asymmetric import rsa

from apps.dataviz_service.contracts import Scope
from apps.dataviz_service.security.identity import JWTVerifier, OIDCTokenError


@pytest.fixture
def jwt_material() -> tuple[object, dict[str, object]]:
    private_key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    public_jwk = jwt.algorithms.RSAAlgorithm.to_jwk(private_key.public_key(), as_dict=True)
    public_jwk["kid"] = "active-key"
    return private_key, {"keys": [public_jwk]}


def _token(private_key: object, **overrides: object) -> str:
    now = datetime.now(UTC)
    claims: dict[str, object] = {
        "sub": "user-1",
        "iss": "https://identity.example.test",
        "aud": "dataviz-api",
        "tenant_id": "tenant-a",
        "scope": "dataviz:read jobs:run",
        "iat": now,
        "exp": now + timedelta(minutes=5),
    }
    claims.update(overrides)
    return jwt.encode(claims, private_key, algorithm="RS256", headers={"kid": "active-key"})


def _verifier(jwks: dict[str, object]) -> JWTVerifier:
    return JWTVerifier(
        jwks_by_issuer={"https://identity.example.test": jwks},
        trusted_audiences={"dataviz-api"},
    )


def test_verifier_accepts_valid_signed_token(
    jwt_material: tuple[object, dict[str, object]],
) -> None:
    private_key, jwks = jwt_material

    principal = _verifier(jwks).verify(_token(private_key))

    assert principal.id == "user-1"
    assert principal.tenant_id == "tenant-a"
    assert principal.scopes == frozenset({Scope.READ, Scope.RUN})


def test_verifier_rejects_token_signed_by_another_key(
    jwt_material: tuple[object, dict[str, object]],
) -> None:
    _, jwks = jwt_material
    attacker_key = rsa.generate_private_key(public_exponent=65537, key_size=2048)

    with pytest.raises(OIDCTokenError):
        _verifier(jwks).verify(_token(attacker_key))


def test_verifier_rejects_unknown_key_id(jwt_material: tuple[object, dict[str, object]]) -> None:
    private_key, jwks = jwt_material
    token = jwt.encode(
        jwt.decode(_token(private_key), options={"verify_signature": False}),
        private_key,
        algorithm="RS256",
        headers={"kid": "retired-key"},
    )

    with pytest.raises(OIDCTokenError):
        _verifier(jwks).verify(token)


def test_verifier_rejects_unconfigured_issuer(
    jwt_material: tuple[object, dict[str, object]],
) -> None:
    private_key, jwks = jwt_material

    with pytest.raises(OIDCTokenError):
        _verifier(jwks).verify(_token(private_key, iss="https://attacker.example"))
