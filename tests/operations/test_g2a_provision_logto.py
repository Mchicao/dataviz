from __future__ import annotations

import io
import json
import shutil
import subprocess
import urllib.error
import urllib.parse
import urllib.request
from email.message import Message
from pathlib import Path
from typing import Any

import pytest

from scripts.deploy import g2a_bootstrap_logto as bootstrap
from scripts.deploy import g2a_provision_logto as logto

ENV = {"LOGTO_M2M_CLIENT_ID": "machine", "LOGTO_M2M_CLIENT_SECRET": "private-machine"}
PROVIDERS = {
    **ENV,
    "LOGTO_GOOGLE_CLIENT_ID": "google-app",
    "LOGTO_GOOGLE_CLIENT_SECRET": "private-google",
    "LOGTO_MICROSOFT_CLIENT_ID": "ms-app",
    "LOGTO_MICROSOFT_CLIENT_SECRET": "private-ms",
    "LOGTO_SSO_CLIENT_ID": "sso-app",
    "LOGTO_SSO_CLIENT_SECRET": "private-sso",
    "LOGTO_SSO_ISSUER": "https://id.example.org",
    "LOGTO_SSO_DOMAIN": "Example.org",
    "LOGTO_SSO_ORGANIZATION_ID": "org1",
}
AUTH = "/configs/jwt-customizer/access-token"
JIT = "/organizations/org1/jit/"
API = "http://localhost:8780/api"
BASE = "http://localhost:8781"
MEMBERS = "/organizations/org1/users"
OWNER_ROLES = MEMBERS + "/owner42/roles"


class Response(io.BytesIO):
    def __init__(self, status: int, value: Any = None):
        super().__init__(json.dumps(value).encode() if value is not None else b"")
        self.status = status


class Logto:
    def __init__(self):
        self.objects: dict[str, Any] = {
            "/applications": [],
            "/organizations": [],
            "/users": [],
            MEMBERS: [],
            OWNER_ROLES: [],
            "/resources": [],
            "/organization-roles": [],
            "/connectors": [],
            "/sso-connectors": [],
            "/sign-in-exp": {
                "socialSignInConnectorTargets": ["github"],
                "socialSignIn": {"automaticAccountLinking": False},
                "singleSignOnEnabled": False,
            },
            JIT + "roles": [],
            JIT + "sso-connectors": [],
            JIT + "email-domains": [],
        }
        self.writes: list[tuple[str, str]] = []
        self.locks = 0
        self.reads: list[str] = []

    def lock(self) -> dict[str, Any] | None:
        rows = self.objects["/resources"]
        return next((row for row in rows if row["indicator"] == logto.LOCK_INDICATOR), None)

    def __call__(self, request: urllib.request.Request, *, timeout: float) -> Response:
        assert timeout == 10
        url = urllib.parse.urlsplit(request.full_url)
        assert url.netloc == "localhost:8781"
        method = request.get_method()
        if url.path == "/oidc/token":
            assert method == "POST"
            assert (request.get_header("Authorization") or "").startswith("Basic ")
            assert isinstance(request.data, bytes)
            assert urllib.parse.parse_qs(request.data.decode()) == {
                "resource": ["https://default.logto.app/api"],
                "grant_type": ["client_credentials"],
                "scope": ["all"],
            }
            return Response(200, {"access_token": "private-token"})
        assert request.get_header("Authorization") == "Bearer private-token"
        assert url.path.startswith("/api/")
        path = url.path.removeprefix("/api")
        db = self.objects
        if method == "GET":
            self.reads.append(path)
            if path == AUTH and path not in db:
                return Response(404)
            if path.endswith("/scopes") or path in (
                "/organization-roles",
                "/organizations",
                "/users",
                MEMBERS,
                OWNER_ROLES,
            ):
                query = urllib.parse.parse_qs(url.query)
                if path == "/users":
                    assert query["mode.primaryEmail"] == ["exact"]
                    assert query["search.primaryEmail"] == ["owner+test@example.org"]
                if path == MEMBERS:
                    assert query["q"] == ["owner42"]
                assert query["page_size"] == ["100"]
                start = (int(query["page"][0]) - 1) * 100
                return Response(200, db[path][start : start + 100])
            return Response(200, db[path])
        if method == "DELETE":
            lock = self.lock()
            if lock is None or path != f"/resources/{lock['id']}":
                return Response(404)
            db["/resources"].remove(lock)
            return Response(204)
        assert isinstance(request.data, bytes)
        data = json.loads(request.data)
        if path == "/resources" and data["indicator"] == logto.LOCK_INDICATOR:
            if self.lock():
                return Response(422)
            self.locks += 1
            db[path].append({"id": f"lock{self.locks}", **data})
            return Response(201, db[path][-1])
        self.writes.append((method, path))
        if path == MEMBERS:
            assert method == "POST" and data == {"userIds": ["owner42"]}
            db[path].append({"id": "owner42"})
            return Response(201, data)
        if path == OWNER_ROLES:
            role = next(r for r in db["/organization-roles"] if r["name"] == "owner")
            assert method == "POST" and data == {"organizationRoleIds": [role["id"]]}
            db[path].append(role)
            return Response(201, data)
        if method == "PUT" and path == AUTH:
            db[path] = data
            return Response(200, data)
        if method == "POST" and path.startswith(JIT):
            key = "organizationRoleIds" if path == JIT + "roles" else "ssoConnectorIds"
            db[path].extend({"id": value} for value in data[key])
            return Response(201)
        if method == "PATCH" and path == "/sign-in-exp":
            db[path].update(data)
            return Response(200, db[path])
        if method == "POST":
            obj = {"id": f"id{len(self.writes)}", **data}
            if path == "/organizations":
                assert set(data) == {"name"}
                obj["id"] = "org1"
            if path == "/resources":
                db[f"/resources/{obj['id']}/scopes"] = []
            if path == "/organization-roles":
                obj["scopes"] = []
                obj["resourceScopes"] = [{"id": value} for value in obj.pop("resourceScopeIds")]
            if path == "/applications":
                obj["secret"] = "private-application"
            if path == "/connectors":
                obj["target"] = obj["connectorId"].removesuffix("-universal")
            db[path].append(obj)
            return Response(200 if path in ("/connectors", "/sso-connectors") else 201, obj)
        if method == "PUT" and path.endswith("/resource-scopes"):
            role = next(row for row in db["/organization-roles"] if row["id"] == path.split("/")[2])
            role["resourceScopes"] = [{"id": value} for value in data["scopeIds"]]
            return Response(204)
        assert method == "PATCH"
        collection, key = path.rsplit("/", 1)
        row = next(row for row in db[collection] if row["id"] == key)
        row.update(data)
        return Response(200, row)


def run(
    api: Logto, capsys: pytest.CaptureFixture[str], *args: str, env: dict[str, str] = PROVIDERS
) -> dict[str, Any]:
    assert logto.main(["--allow-http", *args], opener=api, env=env) == 0
    out, err = capsys.readouterr()
    assert not err
    assert "private-" not in out and "clientSecret" not in out and "Bearer" not in out
    return json.loads(out)


def test_web_parser_accepts_provisioned_and_bootstrapped_auth(
    capsys: pytest.CaptureFixture[str], tmp_path: Path
) -> None:
    node = shutil.which("node")
    if not node:
        pytest.skip("Node required for web bootstrap contract")
    report = tmp_path / "provision.json"
    snippet = tmp_path / "auth.js"
    args = [
        "--issuer",
        BASE + "/oidc",
        "--allow-http",
        "--provisioning-result",
        str(report),
        "--spa-config-output",
        str(snippet),
    ]

    def opener(request: urllib.request.Request, *, timeout: float) -> Response:
        return Response(200, {"keys": [{"kty": "RSA", "kid": "test"}]})

    configs = []
    for prefix, expected in [("GOOGLE", ["google"]), ("MICROSOFT", ["microsoft"]), ("SSO", [])]:
        env = {**ENV, **{k: v for k, v in PROVIDERS.items() if k.startswith(f"LOGTO_{prefix}_")}}
        result = run(Logto(), capsys, env=env)
        report.write_text(json.dumps(result), encoding="utf-8")
        assert bootstrap.main(args, opener=opener) == 0
        capsys.readouterr()
        payload = snippet.read_text(encoding="utf-8")
        auth = json.loads(payload.removeprefix("window.__DATAVIZ_CONFIG__ = ").removesuffix(";\n"))[
            "auth"
        ]
        assert auth == result["auth"]
        assert auth["directSignIn"] == expected
        assert auth["organizations"] is True
        configs.append(auth)
    script = """
import { readFileSync } from 'node:fs';
import { parseAuthBootstrap } from './apps/dataviz_web/src/auth/config.ts';
import assert from 'node:assert/strict';
for (const auth of JSON.parse(readFileSync(0, 'utf8'))) {
  const parsed = parseAuthBootstrap(auth, 'http://localhost:8780');
  assert.equal(parsed.kind, 'oidc');
  for (const [key, value] of Object.entries(auth)) {
    if (key === 'mode') assert.equal(value, parsed.kind);
    else if (key === 'directSignIn') assert.deepEqual(value, parsed.directSignIn.map(p => p.provider));
    else assert.deepEqual(value, parsed[key]);
  }
}
"""
    subprocess.run(
        [node, "--input-type=module", "-e", script],
        input=json.dumps(configs),
        text=True,
        check=True,
        cwd=Path(__file__).resolve().parents[2],
    )
    for invalid in [{"dryRun": True}, {"auth": {**configs[0], "issuer": "https://other.example"}}]:
        report.write_text(json.dumps({**result, **invalid}), encoding="utf-8")
        assert bootstrap.main(args, opener=opener) == 1


def test_named_organization_and_owner_command(capsys: pytest.CaptureFixture[str]) -> None:
    api = Logto()
    api.objects["/users"] = [
        {"id": f"u{i}", "primaryEmail": f"{i}owner+test@example.org"} for i in range(100)
    ] + [{"id": "owner42", "primaryEmail": "Owner+test@EXAMPLE.org"}]
    env = {k: v for k, v in PROVIDERS.items() if k != "LOGTO_SSO_ORGANIZATION_ID"}
    args = ["--organization-name", "Example Group", "--owner-email", "Owner+Test@example.org"]
    dry = run(api, capsys, *args, "--dry-run", env=env)
    assert dry["organizationId"] is None and "nextCommand" not in dry
    assert not api.writes and not any("/jit/" in path for path in api.reads)
    assert any("/users/owner42/roles" in change for change in dry["changes"])
    applied = run(api, capsys, *args, env=env)
    assert api.objects["/organizations"] == [{"id": "org1", "name": "Example Group"}]
    assert applied["organizationId"] == "org1"
    assert applied["nextCommand"] == [
        "dataviz-server",
        "provision-tenant",
        "--tenant-id",
        "org1",
        "--name",
        "Example Group",
        "--owner-subject",
        "owner42",
        "--owner-issuer",
        BASE + "/oidc",
        "--dry-run",
    ]
    assert api.objects[MEMBERS] == [{"id": "owner42"}]
    assert [row["name"] for row in api.objects[OWNER_ROLES]] == ["owner"]
    assert "owner+test@" not in json.dumps(applied).lower()
    assert api.objects[JIT + "roles"] == [{"id": api.objects["/organization-roles"][0]["id"]}]
    api.writes.clear()
    assert not run(api, capsys, *args)["changes"]
    assert not api.writes


def test_add_owner_role_preserves_other_roles(capsys: pytest.CaptureFixture[str]) -> None:
    api = Logto()
    api.objects["/users"] = [{"id": "owner42", "primaryEmail": "owner+test@example.org"}]
    api.objects[MEMBERS] = [{"id": "owner42"}]
    args = ["--organization-name", "Example"]
    assert "nextCommand" not in run(api, capsys, *args, env=ENV)
    api.objects[OWNER_ROLES] = [{"id": "prior", "name": "editor"}]
    api.writes.clear()
    args.extend(["--owner-email", "owner+test@example.org"])
    preview = run(api, capsys, *args, "--dry-run", env=ENV)
    assert not api.writes and len(preview["changes"]) == 1
    run(api, capsys, *args, env=ENV)
    assert api.writes == [("POST", OWNER_ROLES)]
    assert [role["name"] for role in api.objects[OWNER_ROLES]] == ["editor", "owner"]
    assert not run(api, capsys, *args, env=ENV)["changes"]


def test_owner_email_requires_exact_unique_active_user_before_writes(
    capsys: pytest.CaptureFixture[str],
) -> None:
    api = Logto()
    email = "owner+test@example.org"
    args = ["--allow-http", "--owner-email", email]
    assert logto.main(args, env=ENV, opener=api) == 1
    assert "--organization-name" in capsys.readouterr().err
    args.extend(["--organization-name", "Example"])
    account = {"id": "owner42", "primaryEmail": email}
    for users, message in [
        (
            [{"id": "other", "primaryEmail": "x" + email}, {"id": "another", "username": email}],
            "sign up in Logto first",
        ),
        ([account, {"id": "other", "primaryEmail": email.upper()}], "Multiple"),
        ([{**account, "isSuspended": True}], "suspended"),
        ([{**account, "id": "../bad"}], "invalid"),
    ]:
        api.objects["/users"] = users
        assert logto.main(args, env=ENV, opener=api) == 1
        error = capsys.readouterr().err
        assert message in error and email not in error
    assert not api.writes


def test_organization_name_is_exact_and_unambiguous(capsys: pytest.CaptureFixture[str]) -> None:
    api = Logto()
    api.objects["/organizations"] = [{"id": f"org{i}", "name": "Ambiguous"} for i in range(2)]
    for name in ("Ambiguous", "Other", " x", "a\nb", "x" * 101):
        assert (
            logto.main(["--allow-http", "--organization-name", name], env=PROVIDERS, opener=api)
            == 1
        )
        assert "private-" not in capsys.readouterr().err
    assert not api.writes
    api.objects["/organizations"] = [{"name": f"Other {i}", "id": f"other{i}"} for i in range(100)]
    api.objects["/organizations"].append({"name": "Existing", "id": "found"})
    result = run(api, capsys, "--organization-name", "Existing", env=ENV)
    assert result["organizationId"] == "found"
    assert ("POST", "/organizations") not in api.writes


def test_dry_run_then_apply_then_no_writes(capsys: pytest.CaptureFixture[str]) -> None:
    api = Logto()
    dry = run(api, capsys, "--dry-run")
    assert dry["dryRun"] and not api.writes and dry["changes"]
    assert dry["auth"]["directSignIn"] == []
    assert "POST /applications (DataVIZ SPA)" in dry["changes"]
    result = run(api, capsys)
    db = api.objects
    assert result["auth"]["clientId"] == db["/applications"][0]["id"]
    assert result["auth"]["resource"] == db["/resources"][0]["indicator"] == API
    assert result["auth"]["prompt"] == "consent"
    assert result["auth"]["organizations"] is True
    assert result["auth"]["directSignIn"] == ["google", "microsoft"]
    assert result["auth"]["scopes"] == [
        "openid",
        "profile",
        "email",
        "offline_access",
        "urn:logto:scope:organizations",
        "dataviz:read",
        "dataviz:write",
        "jobs:run",
        "admin:all",
    ]
    app = db["/applications"][0]
    assert app["type"] == "SPA"
    assert app["oidcClientMetadata"] == {
        "redirectUris": ["http://localhost:8780/auth/callback"],
        "postLogoutRedirectUris": ["http://localhost:8780/"],
    }
    assert app["customClientMetadata"] == {
        "corsAllowedOrigins": ["http://localhost:8780"],
        "alwaysIssueRefreshToken": True,
    }
    resource = db["/resources"][0]["id"]
    names = {s["id"]: s["name"] for s in db[f"/resources/{resource}/scopes"]}
    assert {
        r["name"]: [names[s["id"]] for s in r["resourceScopes"]] for r in db["/organization-roles"]
    } == {
        "viewer": ["dataviz:read"],
        "editor": ["dataviz:read", "dataviz:write", "jobs:run"],
        "owner": ["dataviz:read", "dataviz:write", "jobs:run", "admin:all"],
    }
    assert [c["connectorId"] for c in db["/connectors"]] == [
        "google-universal",
        "azuread-universal",
    ]
    assert db["/connectors"][1]["config"]["disableEmailSync"] is True
    assert db["/sign-in-exp"] == {
        "socialSignInConnectorTargets": ["github", "google", "azuread"],
        "socialSignIn": {"automaticAccountLinking": False, "skipRequiredIdentifiers": True},
        "singleSignOnEnabled": True,
    }
    sso = db["/sso-connectors"][0]
    assert sso["providerName"] == "OIDC" and sso["domains"] == ["example.org"]
    assert sso["config"]["trustUnverifiedEmail"] is False
    assert db[JIT + "roles"] == [{"id": db["/organization-roles"][0]["id"]}]
    assert db[JIT + "sso-connectors"] == [{"id": sso["id"]}]
    assert not db[JIT + "email-domains"]
    assert result["callbacks"] == {
        "google": BASE + "/callback/dataviz-google",
        "azuread": BASE + "/callback/dataviz-azuread",
        "sso": BASE + "/callback/" + sso["id"],
    }
    api.writes.clear()
    assert not run(api, capsys)["changes"]
    assert not api.writes
    db["/sign-in-exp"]["socialSignIn"]["skipRequiredIdentifiers"] = False
    assert not run(api, capsys)["changes"]


def test_reconcile_drift_and_preserve_unrelated_metadata(
    capsys: pytest.CaptureFixture[str],
) -> None:
    api = Logto()
    run(api, capsys)
    db = api.objects
    db["/applications"][0]["customClientMetadata"]["idTokenTtl"] = 300
    db["/applications"][0]["oidcClientMetadata"]["redirectUris"] = []
    db["/resources"][0]["name"] = "old"
    path = f"/resources/{db['/resources'][0]['id']}/scopes"
    db[path][0]["description"] = "old"
    editor = db["/organization-roles"][1]
    editor["resourceScopes"] = [{"id": "other"}, {"id": db[path][-1]["id"]}]
    db[AUTH]["script"] = "stale"
    db["/connectors"][0]["config"]["clientSecret"] = "private-expired"
    db["/sso-connectors"][0]["config"]["issuer"] = "https://old.example.org"
    api.writes.clear()
    assert len(run(api, capsys, "--dry-run")["changes"]) == 7 and not api.writes
    assert len(run(api, capsys)["changes"]) == 7
    assert db["/applications"][0]["customClientMetadata"]["idTokenTtl"] == 300
    assert editor["resourceScopes"] == [
        {"id": "other"},
        *[{"id": row["id"]} for row in db[path][:3]],
    ]
    assert db["/connectors"][0]["config"]["clientSecret"] == PROVIDERS["LOGTO_GOOGLE_CLIENT_SECRET"]
    assert not run(api, capsys)["changes"]


def test_optional_connectors_and_file_credentials(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    path = tmp_path / "m2m"
    path.write_text("private-file\n", encoding="utf-8")
    api = Logto()
    env = {"LOGTO_M2M_CLIENT_ID": "machine", "LOGTO_M2M_CLIENT_SECRET_FILE": str(path)}
    assert not run(api, capsys, env=env)["callbacks"]
    assert not {"/connectors", "/sso-connectors", "/sign-in-exp"}.intersection(api.reads)
    api.objects["/organization-roles"][:0] = [{"name": f"other{i}"} for i in range(100)]
    assert not run(api, capsys, env=env)["changes"]


@pytest.mark.parametrize(
    "extra",
    [
        {"LOGTO_GOOGLE_CLIENT_ID": "incomplete"},
        {"LOGTO_M2M_CLIENT_SECRET_FILE": "private-path"},
        {"LOGTO_SSO_CLIENT_SECRET": "private-sso", "LOGTO_SSO_CLIENT_ID": "app"},
    ],
)
def test_invalid_settings_before_requests(
    extra: dict[str, str], capsys: pytest.CaptureFixture[str]
) -> None:
    assert (
        logto.main(["--allow-http"], opener=lambda *a, **kw: pytest.fail(), env={**ENV, **extra})
        == 1
    )
    assert "private-" not in capsys.readouterr().err


def test_no_secret_or_response_leaks_on_failure(capsys: pytest.CaptureFixture[str]) -> None:
    def fail(request: urllib.request.Request, *, timeout: float) -> Response:
        raise urllib.error.HTTPError(
            request.full_url, 401, "private-reason", Message(), io.BytesIO(b"private-body")
        )

    assert logto.main(["--allow-http"], opener=fail, env=PROVIDERS) == 1
    out, err = capsys.readouterr()
    assert not out and "401" in err and "private-" not in err
    assert (
        logto.main(["--allow-http", "--endpoint", "http://example.org"], opener=fail, env=ENV) == 1
    )
    assert "insecure" in capsys.readouterr().err


def test_refuse_foreign_customizer_and_privileged_jit(capsys: pytest.CaptureFixture[str]) -> None:
    api = Logto()
    api.objects[AUTH] = {"script": "private-customizer"}
    assert logto.main(["--allow-http"], opener=api, env=ENV) == 1
    assert not api.writes and "private-" not in capsys.readouterr().err
    del api.objects[AUTH]
    api.objects[JIT + "roles"] = [{"id": "owner"}]
    assert logto.main(["--allow-http"], opener=api, env=PROVIDERS) == 1
    assert not api.objects["/sso-connectors"]
    assert "more than viewer" in capsys.readouterr().err


def test_reject_extra_jit_permissions_and_secret_arguments(
    capsys: pytest.CaptureFixture[str],
) -> None:
    api = Logto()
    run(api, capsys, env=ENV)
    api.writes.clear()
    api.objects["/organization-roles"][0]["scopes"] = [{"id": "other"}]
    assert logto.main(["--allow-http"], opener=api, env=PROVIDERS) == 1
    assert "unrelated permissions" in capsys.readouterr().err
    assert logto.main(["--client-secret", "private-argument"], opener=api, env=ENV) == 1
    assert "private-" not in capsys.readouterr().err
    assert not api.writes


def test_installed_claims_in_node(capsys: pytest.CaptureFixture[str]) -> None:
    node = shutil.which("node")
    if not node:
        pytest.skip("Node unavailable")
    api = Logto()
    run(api, capsys)
    assert not run(api, capsys, env=ENV)["changes"]
    db = api.objects
    customizer = db[AUTH]
    assert customizer["blockIssuanceOnError"] is True
    viewer, _, owner = db["/organization-roles"]
    user = {
        "primaryEmail": "verified@example.org",
        "organizations": [{"id": "a"}, {"id": "b"}, {"id": "org1"}],
        "roles": [{"name": "owner"}],
        "customData": {"tenant_id": "other", "roles": ["owner"]},
        "organizationRoles": [
            {"organizationId": "a", "roleName": "viewer", "roleId": viewer["id"]},
            {"organizationId": "b", "roleName": "owner", "roleId": owner["id"]},
            {"organizationId": "org1", "roleName": "viewer", "roleId": viewer["id"]},
        ],
    }
    token = {"aud": API, "clientId": db["/applications"][0]["id"], "scope": "dataviz:read"}

    def case(
        org: str | None, changes: logto.Record | None = None, **overrides: Any
    ) -> logto.Record:
        return {
            "token": {**token, **overrides},
            "context": {
                "user": {**user, **(changes or {})},
                "organization": {"id": org} if org else None,
            },
        }

    cases = [
        case(None, {"organizations": []}),
        case(None),
        case(None, {"organizations": [{"id": "a"}]}),
        case("a", {"organizations": []}),
        case("missing"),
        case("a", scope="dataviz:read admin:all"),
        case("a", {"primaryEmail": None}),
        case("a", {"organizationRoles": []}),
        case("a", aud="other"),
        case("a", clientId="other"),
        case("a", scope=""),
        case("a"),
        case("b", scope="admin:all"),
        case("a", {"organizations": [{"id": "a"}]}),
        case("org1", {"primaryEmail": "user@other.example"}),
        case("org1"),
    ]
    source = (
        customizer["script"]
        + """
const api = {denyAccess: () => 'denied'};
const {cases, environmentVariables} = JSON.parse(require('node:fs').readFileSync(0, 'utf8'));
Promise.all(cases.map(input => getCustomJwtClaims({...input, environmentVariables, api})))
  .then(result => console.log(JSON.stringify(result)));
"""
    )
    result = subprocess.run(
        [node, "-e", source],
        check=True,
        timeout=10,
        text=True,
        capture_output=True,
        input=json.dumps(
            {"cases": cases, "environmentVariables": customizer["environmentVariables"]}
        ),
    )
    expected = {
        "tenant_id": "a",
        "roles": ["viewer"],
        "email": "verified@example.org",
        "email_verified": True,
    }
    assert json.loads(result.stdout) == [
        {},
        {},
        {},
        "denied",
        "denied",
        "denied",
        "denied",
        "denied",
        {},
        {},
        "denied",
        expected,
        {**expected, "tenant_id": "b", "roles": ["owner"]},
        expected,
        "denied",
        {**expected, "tenant_id": "org1"},
    ]
