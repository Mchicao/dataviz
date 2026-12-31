from __future__ import annotations

import argparse
import base64
import json
import os
import re
import secrets
import sys
import time
import urllib.error
import urllib.parse
import urllib.request
from collections.abc import Callable, Generator, Mapping, Sequence
from contextlib import contextmanager, nullcontext
from datetime import UTC, datetime
from http.client import HTTPException
from pathlib import Path
from typing import Any

if __package__:
    from . import g2a_bootstrap_logto as bootstrap
else:
    import g2a_bootstrap_logto as bootstrap

MANAGEMENT = "https://default.logto.app/api"
CUSTOMIZER = "/configs/jwt-customizer/access-token"
SCOPES = bootstrap.API_SCOPES
ROLE_SCOPES = {"viewer": SCOPES[:1], "editor": SCOPES[:3], "owner": SCOPES}
APP_NAME = "DataVIZ SPA"
API_NAME = "DataVIZ API"
CLAIMS_LABEL = "DataVIZ organization claims"
POLICY_FORMAT = {"DATAVIZ_POLICY_FORMAT": "2"}
LOCK_INDICATOR = "https://locks.dataviz.invalid/provision"
LOCK_POLL_SECONDS = 1.0
STRONG_ETAG = re.compile(r'"[!#-~]+"')
OBJECT_ID = re.compile(r"(?!--)[a-zA-Z0-9_-]{1,128}")
DOMAIN = re.compile(r"(?:[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?\.)+[a-z]{2,63}")
MAX_BYTES = 4 * 1024 * 1024
Record = dict[str, Any]


class ProvisionError(ValueError):
    pass


def setting(env: Mapping[str, str], key: str) -> str:
    value = env.get(key, "")
    path = env.get(key + "_FILE")
    if path:
        if value:
            raise ProvisionError(f"Set only one of {key} and {key}_FILE")
        try:
            with Path(path).open(encoding="utf-8") as handle:
                value = handle.read(8193).rstrip("\r\n")
        except (OSError, UnicodeError, ValueError):
            raise ProvisionError(f"Cannot read {key}_FILE") from None
    if (
        (not value and (path or key in env))
        or len(value) > 8192
        or bootstrap.CONTROL_CHAR_PATTERN.search(value)
    ):
        raise ProvisionError(f"Invalid {key}")
    return value


def credentials(env: Mapping[str, str], provider: str) -> Record | None:
    prefix = f"LOGTO_{provider}_CLIENT_"
    client = setting(env, prefix + "ID")
    secret = setting(env, prefix + "SECRET")
    if not (client or secret) and provider != "M2M":
        return None
    if not client or not secret or ":" in client:
        raise ProvisionError(f"Set both {prefix}ID and {prefix}SECRET or their _FILE variants")
    return {"clientId": client, "clientSecret": secret}


def object_id(row: Record) -> str:
    value = row.get("id")
    if not isinstance(value, str) or not OBJECT_ID.fullmatch(value):
        raise ProvisionError("Missing or invalid Logto object id")
    return value


def unique(rows: list[Record], key: str, value: str) -> Record | None:
    matches = [row for row in rows if row.get(key) == value]
    if len(matches) > 1:
        raise ProvisionError(f"Ambiguous Logto {key} match. Resolve duplicate objects first")
    return next(iter(matches), None)


def confirm(matches: bool, label: str) -> None:
    if not matches:
        raise ProvisionError(
            f"Could not confirm {label} after the update. Another operation may have changed it. "
            "Run the command again"
        )


def recovery_hint(lock_id: str) -> str:
    return (
        "Wait for that run to finish. If it has stopped and no request is still in transit, "
        f"run the command again with --recover-lock {lock_id}"
    )


class Management:
    def __init__(
        self,
        endpoint: str,
        machine: Record,
        dry_run: bool,
        opener: bootstrap.Opener,
        applied: list[str],
    ):
        self.endpoint = endpoint
        self.opener = opener
        self.dry_run = dry_run
        self.plan: list[str] = []
        self.applied = applied
        self.etags: dict[str, str] = {}
        self.lock_id: str | None = None
        self.last_status: int | None = None
        self.uncertain = False
        basic = base64.b64encode(f"{machine['clientId']}:{machine['clientSecret']}".encode())
        self.authorization = "Basic " + basic.decode("ascii")
        result = self.request(
            "POST",
            "/oidc/token",
            {
                "grant_type": "client_credentials",
                "resource": MANAGEMENT,
                "scope": "all",
            },
        )
        token = result.get("access_token") if isinstance(result, dict) else None
        if not isinstance(token, str) or not re.fullmatch(r"[A-Za-z0-9._~+/=-]+", token):
            raise ProvisionError("Logto did not return a valid M2M access token")
        self.authorization = "Bearer " + token

    def request(
        self,
        method: str,
        path: str,
        body: Record | None = None,
        *,
        query: Mapping[str, str] | None = None,
    ) -> Any:
        login = path == "/oidc/token"
        url = self.endpoint + ("" if login else "/api") + path
        if query:
            url += "?" + urllib.parse.urlencode(query)
        headers = {"Authorization": self.authorization, "Accept": "application/json"}
        data = None
        if body is not None:
            headers["Content-Type"] = (
                "application/x-www-form-urlencoded" if login else "application/json"
            )
            data = (urllib.parse.urlencode(body) if login else json.dumps(body)).encode()
        etag = self.etags.pop(path, None)
        if method == "PUT" and etag:
            headers["If-Match"] = etag
        request = urllib.request.Request(url, data=data, headers=headers, method=method)
        self.last_status = None
        if method != "GET":
            self.uncertain = True
        try:
            with self.opener(request, timeout=bootstrap.DEFAULT_TIMEOUT_SECONDS) as response:
                status = response.status
                raw = response.read(MAX_BYTES + 1) if status in (200, 201) else b""
                etag = getattr(response, "headers", {}).get("ETag") if method == "GET" else None
                if etag and STRONG_ETAG.fullmatch(etag):
                    self.etags[path] = etag
        except urllib.error.HTTPError as error:
            status = error.code
            error.close()
            raw = b""
        except (OSError, HTTPException, ValueError):
            raise ProvisionError(f"{method} {path} failed. Check Logto endpoint and TLS") from None
        self.last_status = status
        if status < 500:
            self.uncertain = False
        if status == 404 and method == "GET" and path == CUSTOMIZER:
            return None
        if (status == 204 and method != "GET") or (status == 201 and "/jit/" in path):
            return None
        if status == 412:
            raise ProvisionError(
                f"{method} {path} was refused because another operation changed it. "
                "Run the command again"
            )
        if status not in (200, 201):
            hint = (
                " Check M2M credentials and the Logto Management API role."
                if status in (401, 403)
                else ""
            )
            raise ProvisionError(f"{method} {path} returned HTTP {status}.{hint}")
        if len(raw) > MAX_BYTES:
            raise ProvisionError(f"{method} {path} exceeded the response limit")
        try:
            return json.loads(raw)
        except (ValueError, RecursionError):
            raise ProvisionError(f"{method} {path} did not return valid JSON") from None

    def rows(
        self, path: str, *, paginate: bool = False, query: Mapping[str, str] | None = None
    ) -> list[Record]:
        rows: list[Record] = []
        for page in range(1, 101):
            params = dict(query or {})
            if paginate:
                params.update(page=str(page), page_size="100")
            items = self.request("GET", path, query=params)
            if not isinstance(items, list) or not all(isinstance(row, dict) for row in items):
                raise ProvisionError(f"Expected a list from {path}")
            rows.extend(items)
            if not paginate or len(items) < 100:
                return rows
        raise ProvisionError(f"Too many pages from {path}")

    def held_lock(self) -> Record | None:
        return unique(self.rows("/resources"), "indicator", LOCK_INDICATOR)

    def remove_lock(self, lock_id: str) -> bool:
        try:
            self.request("DELETE", f"/resources/{lock_id}")
        except ProvisionError:
            if self.last_status != 404:
                raise
            return False
        return True

    def acquire(self, recover: str | None) -> str:
        started = datetime.now(UTC).strftime("%Y-%m-%dT%H:%M:%SZ")
        name = f"DataVIZ provisioning lock {started} {secrets.token_hex(8)}"
        deadline = time.monotonic() + bootstrap.LOCK_TIMEOUT_SECONDS
        while True:
            failure = None
            holder = self.held_lock()
            if holder and recover == object_id(holder):
                self.remove_lock(recover)
                holder = None
            if holder is None:
                try:
                    self.request("POST", "/resources", {"name": name, "indicator": LOCK_INDICATOR})
                except ProvisionError as error:
                    if self.last_status in (400, 401, 403):
                        raise
                    failure = error
                holder = self.held_lock()
            if holder and holder.get("name") == name:
                return object_id(holder)
            if time.monotonic() >= deadline:
                if holder is None:
                    raise failure or ProvisionError("Could not take the Logto provisioning lock")
                raise ProvisionError(
                    f"Another provisioning run holds {json.dumps(holder.get('name'))[:200]}. "
                    + recovery_hint(object_id(holder))
                )
            time.sleep(LOCK_POLL_SECONDS)

    def release(self, lock_id: str) -> str:
        self.lock_id = None
        try:
            if self.remove_lock(lock_id):
                return ""
        except ProvisionError:
            return "Could not release the provisioning lock. " + recovery_hint(lock_id)
        return "The provisioning lock was removed during this run. Run the command again"

    @contextmanager
    def exclusive(self, recover: str | None) -> Generator[None, None, None]:
        lock_id = self.acquire(recover)
        self.lock_id = lock_id
        self.uncertain = False
        try:
            yield
        except BaseException as error:
            problem = (
                "The last update may still be applied, so the provisioning lock was kept. "
                + recovery_hint(lock_id)
                if self.uncertain
                else self.release(lock_id)
            )
            if problem and isinstance(error, Exception):
                known = isinstance(error, (ProvisionError, bootstrap.BootstrapError))
                detail = str(error) if known else "Invalid Logto data"
                raise ProvisionError(f"{detail}. {problem}") from error
            raise
        if problem := self.release(lock_id):
            raise ProvisionError(problem)

    def change(self, method: str, path: str, body: Record, label: str) -> Any:
        entry = f"{method} {path} ({label})"
        self.plan.append(entry)
        if self.dry_run:
            return None
        self.applied.append("unconfirmed: " + entry)
        result = self.request(method, path, body)
        self.applied[-1] = entry
        return result

    def replace(
        self,
        path: str,
        body: Record,
        label: str,
        *,
        read: Callable[[], Any],
        planned: Any,
        matches: Callable[[Any], bool],
    ) -> None:
        if not self.dry_run and read() != planned:
            raise ProvisionError(
                f"Another operation changed {label} during this run, so it was not replaced. "
                "Run the command again"
            )
        if not self.dry_run:
            holder = self.held_lock()
            if holder is None or object_id(holder) != self.lock_id:
                raise ProvisionError(f"The provisioning lock was lost before replacing {label}")
        self.change("PUT", path, body, label)
        if not self.dry_run:
            confirm(matches(read()), label)

    def ensure(
        self, path: str, current: Record | None, identity: Record, fields: Record, label: str
    ) -> str:
        if current is None:
            created = self.change("POST", path, {**identity, **fields}, label)
            if self.dry_run:
                return identity.get("id", f"planned-{len(self.plan)}")
            if not isinstance(created, dict):
                raise ProvisionError(f"Missing created object from {path}")
            return object_id(created)
        if any(current.get(key) != value for key, value in identity.items()):
            raise ProvisionError(f"Conflicting identity for {label}")
        key = object_id(current)
        patch = {k: v for k, v in fields.items() if current.get(k) != v}
        if patch:
            self.change("PATCH", f"{path}/{key}", patch, label)
        return key


def application(api: Management, origin: str) -> str:
    app = unique(api.rows("/applications"), "name", APP_NAME)
    if app and app.get("isThirdParty"):
        raise ProvisionError("Cannot provision a third-party SPA")
    current = app or {}
    return api.ensure(
        "/applications",
        app,
        {"name": APP_NAME, "type": "SPA"},
        {
            "oidcClientMetadata": {
                **current.get("oidcClientMetadata", {}),
                "redirectUris": [origin + "/auth/callback"],
                "postLogoutRedirectUris": [origin + "/"],
            },
            "customClientMetadata": {
                **current.get("customClientMetadata", {}),
                "corsAllowedOrigins": [origin],
                "alwaysIssueRefreshToken": True,
            },
        },
        APP_NAME,
    )


def role_scopes(roles: list[Record], name: str) -> set[str] | None:
    role = unique(roles, "name", name)
    return {object_id(scope) for scope in role["resourceScopes"]} if role else None


def replace_role_scopes(
    api: Management, name: str, role_id: str, existing: set[str], wanted: list[str]
) -> None:
    api.replace(
        f"/organization-roles/{role_id}/resource-scopes",
        {"scopeIds": wanted},
        name,
        read=lambda: role_scopes(api.rows("/organization-roles", paginate=True), name),
        planned=existing,
        matches=lambda stored: stored == set(wanted),
    )


def resource_roles(api: Management, audience: str, *, use_jit: bool) -> list[Record]:
    resources = api.rows("/resources")
    resource = unique(resources, "indicator", audience)
    if any(r.get("name") == API_NAME and r != resource for r in resources):
        raise ProvisionError(
            "DataVIZ API already has another immutable indicator. Check --audience"
        )
    resource_id = api.ensure(
        "/resources", resource, {"indicator": audience}, {"name": API_NAME}, API_NAME
    )
    path = f"/resources/{resource_id}/scopes"
    scopes = api.rows(path, paginate=True) if resource else []
    ids = {
        name: api.ensure(
            path,
            unique(scopes, "name", name),
            {"name": name},
            {"description": f"DataVIZ {name}"},
            name,
        )
        for name in SCOPES
    }
    roles = api.rows("/organization-roles", paginate=True)
    policy = []
    for name, permissions in ROLE_SCOPES.items():
        current = unique(roles, "name", name)
        description = f"DataVIZ organization {name}"
        desired = [ids[scope] for scope in permissions]
        if current:
            if current.get("description") != description or current.get("type") != "User":
                raise ProvisionError(f"Refusing to take over existing organization role {name}")
            role_id = object_id(current)
            existing = {object_id(scope) for scope in current["resourceScopes"]}
            retained = sorted(existing.difference(ids.values()))
            if use_jit and name == "viewer" and (retained or current["scopes"]):
                raise ProvisionError("JIT viewer would grant unrelated permissions")
            if existing.intersection(ids.values()) != set(desired):
                replace_role_scopes(api, name, role_id, existing, retained + desired)
        else:
            role_id = api.ensure(
                "/organization-roles",
                None,
                {"name": name, "type": "User"},
                {"description": description, "resourceScopeIds": desired},
                name,
            )
        policy.append({"name": name, "id": role_id, "scopes": permissions})
    return policy


def configure_claims(
    api: Management,
    client: str,
    audience: str,
    roles: list[Record],
    current: Record | None,
    domains: dict[str, str],
) -> Callable[[Any], bool]:
    policy = {"clientId": client, "resource": audience, "roles": roles, "domains": domains}
    payload = {
        "script": Path(__file__).with_name("g2a_logto_claims.js").read_text(encoding="utf-8"),
        "environmentVariables": {
            "DATAVIZ_POLICY": json.dumps(policy, sort_keys=True),
            **POLICY_FORMAT,
        },
        "blockIssuanceOnError": True,
    }

    def matches(stored: Any) -> bool:
        return isinstance(stored, dict) and all(stored.get(k) == v for k, v in payload.items())

    if not matches(current):
        api.replace(
            CUSTOMIZER,
            payload,
            CLAIMS_LABEL,
            read=lambda: api.request("GET", CUSTOMIZER),
            planned=current,
            matches=matches,
        )
    return matches


def connector_settings(
    env: Mapping[str, str], *, named: bool
) -> tuple[dict[str, Record], Record | None]:
    social = {}
    if google := credentials(env, "GOOGLE"):
        social["google"] = google
    if microsoft := credentials(env, "MICROSOFT"):
        tenant = setting(env, "LOGTO_MICROSOFT_TENANT_ID") or "common"
        if not OBJECT_ID.fullmatch(tenant) and not DOMAIN.fullmatch(tenant):
            raise ProvisionError("Invalid LOGTO_MICROSOFT_TENANT_ID")
        social["azuread"] = {
            **microsoft,
            "cloudInstance": "https://login.microsoftonline.com",
            "tenantId": tenant,
            "disableEmailSync": True,
        }
    sso = credentials(env, "SSO")
    if not sso:
        return social, None
    domain = setting(env, "LOGTO_SSO_DOMAIN").lower()
    organization = setting(env, "LOGTO_SSO_ORGANIZATION_ID")
    if (
        not DOMAIN.fullmatch(domain)
        or len(domain) > 253
        or (not OBJECT_ID.fullmatch(organization) and (organization or not named))
    ):
        raise ProvisionError(
            "Set LOGTO_SSO_DOMAIN and either LOGTO_SSO_ORGANIZATION_ID or --organization-name"
        )
    issuer = bootstrap.validate_url(
        setting(env, "LOGTO_SSO_ISSUER"), label="LOGTO_SSO_ISSUER", allow_http=False
    )
    return social, {
        "organization": organization,
        "domain": domain,
        "config": {**sso, "issuer": issuer, "trustUnverifiedEmail": False},
    }


def check_enterprise(
    api: Management, sso: Record, viewer: str, *, planned: bool
) -> tuple[Record | None, bool, list[Record]]:
    organization = sso["organization"]
    base = f"/organizations/{organization}/jit"
    defaults = [] if planned else api.rows(base + "/roles")
    if any(object_id(role) != viewer for role in defaults):
        raise ProvisionError("Existing JIT roles would grant more than viewer access")
    links = [] if planned else api.rows(base + "/sso-connectors")
    if not planned and not defaults and (links or api.rows(base + "/email-domains")):
        raise ProvisionError("Adding viewer would change unrelated JIT policies")
    name = f"DataVIZ OIDC {organization}"
    connectors = api.rows("/sso-connectors")
    current = unique(connectors, "connectorName", name)
    if any(row != current and sso["domain"] in row.get("domains", []) for row in connectors):
        raise ProvisionError("Another enterprise connector already uses LOGTO_SSO_DOMAIN")
    return current, bool(defaults), links


def enterprise(
    api: Management, sso: Record, viewer: str, state: tuple[Record | None, bool, list[Record]]
) -> str:
    current, defaults, links = state
    organization = sso["organization"]
    base = f"/organizations/{organization}/jit"
    key = api.ensure(
        "/sso-connectors",
        current,
        {"connectorName": f"DataVIZ OIDC {organization}", "providerName": "OIDC"},
        {"domains": [sso["domain"]], "config": sso["config"]},
        "enterprise OIDC",
    )
    if not defaults:
        api.change("POST", base + "/roles", {"organizationRoleIds": [viewer]}, "JIT viewer")
    if not any(object_id(link) == key for link in links):
        api.change(
            "POST", base + "/sso-connectors", {"ssoConnectorIds": [key]}, "JIT enterprise OIDC"
        )
    return key if current or not api.dry_run else "{generated-id}"


def configure_connectors(
    api: Management,
    social: dict[str, Record],
    sso_id: str | None,
) -> Record:
    if not social and not sso_id:
        return {}
    callbacks = {}
    connectors = api.rows("/connectors") if social else []
    for target, config in social.items():
        factory = target + "-universal"
        key = "dataviz-" + target
        current = unique(connectors, "connectorId", factory)
        if not current and unique(connectors, "id", key):
            raise ProvisionError(f"Connector id {key} is already in use")
        connector_id = api.ensure(
            "/connectors", current, {"id": key, "connectorId": factory}, {"config": config}, target
        )
        callbacks[target] = api.endpoint + "/callback/" + connector_id
    if sso_id:
        callbacks["sso"] = api.endpoint + "/callback/" + sso_id
    patch = sign_in_patch(api.request("GET", "/sign-in-exp"), social, sso_id)
    if patch:
        label = "enable configured providers"
        api.change("PATCH", "/sign-in-exp", patch, label)
        if not api.dry_run:
            stored = api.request("GET", "/sign-in-exp")
            confirm(not sign_in_patch(stored, social, sso_id), label)
    return callbacks


def sign_in_patch(experience: Record, social: dict[str, Record], sso_id: str | None) -> Record:
    patch: Record = {}
    if social:
        targets = experience["socialSignInConnectorTargets"]
        if not isinstance(targets, list) or not all(isinstance(t, str) for t in targets):
            raise ProvisionError("Invalid Logto sign-in targets")
        if missing := [t for t in social if t not in targets]:
            patch["socialSignInConnectorTargets"] = targets + missing
        policy = experience.get("socialSignIn") or {}
        if "skipRequiredIdentifiers" not in policy:
            patch["socialSignIn"] = {**policy, "skipRequiredIdentifiers": True}
    if sso_id and experience.get("singleSignOnEnabled") is not True:
        patch["singleSignOnEnabled"] = True
    return patch


def organization(api: Management, name: str, expected: str) -> str | None:
    rows = api.rows("/organizations", paginate=True)
    found = unique(rows, "name", name)
    if expected and (not found or object_id(found) != expected):
        raise ProvisionError("Organization name does not match LOGTO_SSO_ORGANIZATION_ID")
    if found:
        return object_id(found)
    key = api.ensure("/organizations", None, {"name": name}, {}, "Logto organization")
    if api.dry_run:
        return None
    created = unique(api.rows("/organizations", paginate=True), "name", name)
    if not created or object_id(created) != key:
        raise ProvisionError("Could not confirm the new Logto organization")
    return key


def owner_subject(api: Management, email: str) -> str:
    users = api.rows(
        "/users",
        paginate=True,
        query={
            "search.primaryEmail": email,
            "mode.primaryEmail": "exact",
            "isCaseSensitive": "false",
        },
    )
    matches = [
        user
        for user in users
        if isinstance(user.get("primaryEmail"), str) and user["primaryEmail"].lower() == email
    ]
    if not matches:
        raise ProvisionError("No matching primary email. The owner must sign up in Logto first.")
    if len(matches) != 1:
        raise ProvisionError(
            "Multiple Logto users match the owner email. Resolve duplicates first."
        )
    if matches[0].get("isSuspended"):
        raise ProvisionError("The Logto owner account is suspended.")
    return object_id(matches[0])


def assign_owner(api: Management, key: str | None, subject: str, role: str) -> None:
    members = f"/organizations/{key or 'planned-organization'}/users"
    existing = api.rows(members, paginate=True, query={"q": subject}) if key else []
    member = unique(existing, "id", subject)
    if not member:
        api.change("POST", members, {"userIds": [subject]}, "add organization member")
    path = f"{members}/{subject}/roles"
    roles = api.rows(path, paginate=True) if member or not api.dry_run else []
    if not unique(roles, "id", role):
        api.change("POST", path, {"organizationRoleIds": [role]}, "grant organization owner")


def provision(
    args: argparse.Namespace,
    env: Mapping[str, str],
    opener: bootstrap.Opener,
    applied: list[str],
) -> Record:
    endpoint = bootstrap.validate_url(
        args.endpoint, label="endpoint", allow_http=args.allow_http, allow_path=False
    )
    origin = bootstrap.validate_url(
        args.app_origin, label="app-origin", allow_http=args.allow_http, allow_path=False
    )
    audience = bootstrap.validate_url(
        args.audience or origin + "/api", label="audience", allow_http=args.allow_http
    )
    if audience in (MANAGEMENT, LOCK_INDICATOR):
        raise ProvisionError("--audience names a reserved Logto resource")
    recover = args.recover_lock
    if recover is not None and (args.dry_run or not OBJECT_ID.fullmatch(recover)):
        raise ProvisionError("Use --recover-lock with a reported lock id and without --dry-run")
    machine = credentials(env, "M2M")
    if machine is None:
        raise ProvisionError("Missing Logto M2M credentials")
    name = args.organization_name
    if name is not None and (
        not 1 <= len(name) <= 100 or name.strip() != name or not name.isprintable()
    ):
        raise ProvisionError(
            "Use an organization name of 1-100 printable characters without surrounding whitespace"
        )
    social, sso = connector_settings(env, named=name is not None)
    email = args.owner_email
    if email is not None:
        if not name:
            raise ProvisionError("--owner-email requires --organization-name")
        if (
            len(email) > 254
            or not email.isprintable()
            or not re.fullmatch(r"[^@\s]+@[^@\s]+", email)
        ):
            raise ProvisionError("Use the owner's complete Logto primary email")
        email = email.lower()
        if sso and email.split("@")[1] != sso["domain"]:
            raise ProvisionError("The owner email must match LOGTO_SSO_DOMAIN")
    api = Management(endpoint, machine, True, opener, applied)

    def run() -> Record:
        return reconcile(
            api,
            args,
            endpoint=endpoint,
            origin=origin,
            audience=audience,
            email=email,
            social=social,
            sso=dict(sso) if sso else None,
        )

    summary = run()
    if args.dry_run or not (api.plan or recover):
        return summary
    with api.exclusive(recover):
        api.dry_run = False
        api.plan = []
        return run()


def reconcile(
    api: Management,
    args: argparse.Namespace,
    *,
    endpoint: str,
    origin: str,
    audience: str,
    email: str | None,
    social: dict[str, Record],
    sso: Record | None,
) -> Record:
    name = args.organization_name
    subject = owner_subject(api, email) if email else None
    current = api.request("GET", CUSTOMIZER)
    variables = current.get("environmentVariables", {}) if current else {}
    extra = {key: value for key, value in variables.items() if key != "DATAVIZ_POLICY"}
    if current is not None and (
        "DATAVIZ_POLICY" not in variables or extra not in ({}, POLICY_FORMAT)
    ):
        raise ProvisionError("Refusing to replace an unmanaged tenant-wide JWT customizer")
    domains = (
        json.loads(current["environmentVariables"]["DATAVIZ_POLICY"]).get("domains", {})
        if current
        else {}
    )
    if not isinstance(domains, dict):
        raise ProvisionError("Invalid stored DataVIZ organization domains")
    onboarding: Record = {}
    key = None
    planned = False
    if name is not None:
        key = organization(api, name, sso["organization"] if sso else "")
        planned = key is None
        onboarding.update(organizationId=key, tenantProvisioning="manual")
        if email and key in domains and not sso and email.split("@")[1] != domains[key]:
            raise ProvisionError("The owner email must match the configured organization domain")
        if sso:
            sso["organization"] = key or "planned-organization"
    client = application(api, origin)
    roles = resource_roles(api, audience, use_jit=bool(sso or domains))
    viewer = next(role["id"] for role in roles if role["name"] == "viewer")
    state = check_enterprise(api, sso, viewer, planned=planned) if sso else None
    if sso:
        domains[sso["organization"]] = sso["domain"]
    claims_match = configure_claims(api, client, audience, roles, current, domains)
    sso_id = enterprise(api, sso, viewer, state) if sso and state else None
    callbacks = configure_connectors(api, social, sso_id)
    if subject:
        owner = next(role["id"] for role in roles if role["name"] == "owner")
        assign_owner(api, key, subject, owner)
        if key:
            onboarding["nextCommand"] = [
                "dataviz-server",
                "provision-tenant",
                "--tenant-id",
                key,
                "--name",
                name,
                "--owner-subject",
                subject,
                "--owner-issuer",
                endpoint + "/oidc",
                "--dry-run",
            ]
    if not api.dry_run:
        confirm(claims_match(api.request("GET", CUSTOMIZER)), CLAIMS_LABEL)
    auth = bootstrap.build_spa_auth_config(
        issuer=endpoint + "/oidc",
        client_id=client,
        audience=audience,
        allow_http=args.allow_http,
        social_targets=[] if args.dry_run else list(callbacks),
    )["auth"]
    return {
        "dryRun": args.dry_run,
        "changes": api.plan,
        "callbacks": callbacks,
        "auth": auth,
        **onboarding,
    }


def failed(message: str, applied: list[str]) -> int:
    print(f"error: {message}", file=sys.stderr)
    if applied:
        report = json.dumps({"partial": True, "applied": applied}, sort_keys=True)
        print(report, file=sys.stderr)
    return 1


def main(
    argv: Sequence[str] | None = None,
    *,
    env: Mapping[str, str] | None = None,
    opener: bootstrap.Opener | None = None,
) -> int:
    parser = argparse.ArgumentParser(
        description="Reconcile a dedicated self-hosted Logto tenant. Dry runs authenticate and read current state.",
        epilog="Provide LOGTO_{M2M,GOOGLE,MICROSOFT,SSO}_CLIENT_ID and matching _CLIENT_SECRET via environment or append _FILE. Only M2M is required. SSO needs LOGTO_SSO_ISSUER, LOGTO_SSO_DOMAIN and either LOGTO_SSO_ORGANIZATION_ID or --organization-name. Set LOGTO_MICROSOFT_TENANT_ID to restrict Microsoft sign-in.",
        allow_abbrev=False,
    )
    parser.add_argument("--endpoint", default="http://localhost:8781")
    parser.add_argument("--app-origin", default="http://localhost:8780")
    parser.add_argument("--audience", help="Defaults to APP_ORIGIN/api")
    parser.add_argument(
        "--organization-name",
        help="Find or create one organization by exact name",
    )
    parser.add_argument(
        "--owner-email",
        help="With --organization-name, grant owner to one existing Logto primary email and return the DataVIZ command",
    )
    parser.add_argument("--allow-http", action="store_true", help="Allow HTTP on loopback only")
    parser.add_argument("--dry-run", action="store_true")
    parser.add_argument(
        "--recover-lock",
        metavar="LOCK_ID",
        help="Remove the lock of a run that stopped, after confirming that it no longer runs on any computer",
    )
    args, unknown = parser.parse_known_args(argv)
    if unknown:
        print(
            "error: Unknown argument. Supply credentials only via environment or files.",
            file=sys.stderr,
        )
        return 1
    applied: list[str] = []
    try:
        with nullcontext() if args.dry_run else bootstrap.exclusive_run("provision"):
            summary = provision(
                args,
                os.environ if env is None else env,
                opener or bootstrap._default_opener,
                applied,
            )
    except (ProvisionError, bootstrap.BootstrapError) as error:
        return failed(str(error), applied)
    except (KeyError, AttributeError, TypeError, ValueError, OSError):
        return failed("Invalid Logto response, URL or unreadable claims script", applied)
    print(json.dumps(summary, sort_keys=True))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
