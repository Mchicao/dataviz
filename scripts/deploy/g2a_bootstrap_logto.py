from __future__ import annotations

import argparse
import hashlib
import ipaddress
import json
import os
import re
import secrets
import sys
import tempfile
import time
import urllib.error
import urllib.parse
import urllib.request
from collections.abc import Callable, Generator, Mapping, Sequence
from contextlib import contextmanager, nullcontext
from pathlib import Path
from typing import Any

if sys.platform == "win32":
    import msvcrt
else:
    import fcntl

MAX_URL_LENGTH = 2048
MAX_JWKS_BYTES = 256 * 1024
DEFAULT_TIMEOUT_SECONDS = 10.0
MAX_TIMEOUT_SECONDS = 60.0
LOCK_TIMEOUT_SECONDS = 60.0
EXIT_DRIFT = 2

LOOPBACK_HOSTS = frozenset({"localhost", "127.0.0.1", "::1"})
DOCKER_INTERNAL_HOSTS = frozenset({"logto", "host.docker.internal"})
ALLOWED_HTTP_FETCH_HOSTS = LOOPBACK_HOSTS | DOCKER_INTERNAL_HOSTS
PRIVATE_JWK_FIELDS = frozenset({"d", "p", "q", "dp", "dq", "qi", "oth", "k"})
FORBIDDEN_SPA_KEYS = frozenset({"clientSecret", "client_secret", "secret"})
API_SCOPES = ("dataviz:read", "dataviz:write", "jobs:run", "admin:all")
DEFAULT_SPA_SCOPES = (
    "openid",
    "profile",
    "email",
    "offline_access",
    "urn:logto:scope:organizations",
    *API_SCOPES,
)
SOCIAL_TARGETS = {"google": "google", "azuread": "microsoft"}

CLIENT_ID_PATTERN = re.compile(r"^[A-Za-z0-9_.~-]{1,128}$")
APP_PATH_PATTERN = re.compile(r"^/(?:[A-Za-z0-9_-]+(?:/[A-Za-z0-9_-]+)*)?$")
ENV_KEY_PATTERN = re.compile(r"^[A-Z][A-Z0-9_]*$")
CONTROL_CHAR_PATTERN = re.compile(r"[\x00-\x1f\x7f]")
UNSAFE_ENV_PATH_PATTERN = re.compile(r"[\x00-\x1f\x7f$#:'\"`\\]")

Opener = Callable[..., Any]


class BootstrapError(ValueError):
    pass


class _NoRedirectHandler(urllib.request.HTTPRedirectHandler):
    def redirect_request(
        self,
        req: urllib.request.Request,
        fp: Any,
        code: int,
        msg: str,
        headers: Any,
        newurl: str,
    ) -> urllib.request.Request | None:
        raise urllib.error.HTTPError(
            req.full_url,
            code,
            "HTTP redirects are not permitted when fetching JWKS",
            headers,
            fp,
        )


def _default_opener(request: urllib.request.Request, *, timeout: float) -> Any:
    opener = urllib.request.build_opener(_NoRedirectHandler)
    return opener.open(request, timeout=timeout)


def _internal_refresh_host(host: str) -> bool:
    if re.fullmatch(r"[A-Za-z][A-Za-z0-9_-]*", host):
        return True
    try:
        address = ipaddress.ip_address(host)
    except ValueError:
        return False
    if address.is_loopback:
        return True
    if isinstance(address, ipaddress.IPv6Address):
        return address.is_link_local or address in ipaddress.IPv6Network("fc00::/7")
    return any(
        address in ipaddress.IPv4Network(network)
        for network in ("10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16")
    )


def validate_url(
    raw: str,
    *,
    label: str,
    allow_http: bool,
    allow_docker_internal: bool = False,
    for_refresh: bool = False,
    allow_path: bool = True,
) -> str:
    if not isinstance(raw, str) or not raw or raw != raw.strip():
        raise BootstrapError(f"{label} must be a non-empty URL without surrounding whitespace")
    if len(raw) > MAX_URL_LENGTH or CONTROL_CHAR_PATTERN.search(raw):
        raise BootstrapError(f"{label} exceeds length limit or contains control characters")
    try:
        parsed = urllib.parse.urlsplit(raw)
    except ValueError as exc:
        raise BootstrapError(f"{label} has an invalid URL") from exc
    scheme = parsed.scheme.lower()
    if scheme not in {"https", "http"}:
        raise BootstrapError(
            f"{label} must use https (or http only with --allow-http on local hosts)"
        )
    if parsed.username is not None or parsed.password is not None:
        raise BootstrapError(f"{label} must not contain embedded credentials")
    if parsed.query or parsed.fragment:
        raise BootstrapError(f"{label} must not contain query parameters or fragments")
    hostname = parsed.hostname
    if not hostname:
        raise BootstrapError(f"{label} must include a hostname")
    try:
        _ = parsed.port
    except ValueError as exc:
        raise BootstrapError(f"{label} has an invalid port") from exc
    if scheme == "http":
        allowed_hosts = ALLOWED_HTTP_FETCH_HOSTS if allow_docker_internal else LOOPBACK_HOSTS
        permitted = (
            _internal_refresh_host(hostname) if for_refresh else hostname.lower() in allowed_hosts
        )
        if not allow_http or not permitted:
            raise BootstrapError(
                f"{label} rejected insecure http URL for host {hostname!r}; "
                "use https or pass --allow-http for local self-hosted hosts only"
            )
    normalized_path = parsed.path.rstrip("/")
    if not allow_path and normalized_path:
        raise BootstrapError(f"{label} must be an origin without a path")
    if not allow_path and raw.endswith("/"):
        raise BootstrapError(f"{label} must be an origin without a trailing slash")
    rebuilt = urllib.parse.urlunsplit((scheme, parsed.netloc, normalized_path, "", ""))
    return rebuilt


def build_jwks_url(issuer: str, *, allow_http: bool) -> str:
    normalized = validate_url(
        issuer,
        label="issuer",
        allow_http=allow_http,
        allow_docker_internal=True,
    )
    parsed = urllib.parse.urlsplit(normalized)
    path = parsed.path.rstrip("/")
    if path.endswith("/oidc"):
        jwks_path = f"{path}/jwks"
    else:
        jwks_path = f"{path}/oidc/jwks"
    return urllib.parse.urlunsplit((parsed.scheme, parsed.netloc, jwks_path, "", ""))


def refresh_uri(issuer: str, override: str | None, *, allow_http: bool) -> str:
    if override is not None:
        return validate_url(override, label="jwks_uri", allow_http=allow_http, for_refresh=True)
    public = build_jwks_url(issuer, allow_http=allow_http)
    parsed = urllib.parse.urlsplit(public)
    if parsed.hostname in LOOPBACK_HOSTS or (
        parsed.scheme == "http" and parsed.hostname == "host.docker.internal"
    ):
        if not allow_http:
            raise BootstrapError(
                "Set --jwks-uri to a container-reachable HTTPS URL or use --allow-http for the local Logto service"
            )
        return build_jwks_url("http://logto:3001", allow_http=allow_http)
    return public


def validate_jwks_document(payload: object) -> dict[str, Any]:
    if not isinstance(payload, dict):
        raise BootstrapError("JWKS response must be a JSON object")
    keys = payload.get("keys")
    if not isinstance(keys, list) or not keys:
        raise BootstrapError("JWKS document must contain a non-empty 'keys' list")
    validated_keys: list[dict[str, Any]] = []
    for index, entry in enumerate(keys):
        if not isinstance(entry, dict):
            raise BootstrapError(f"JWKS key at index {index} must be an object")
        kty = entry.get("kty")
        if not isinstance(kty, str) or not kty.strip():
            raise BootstrapError(f"JWKS key at index {index} is missing 'kty'")
        if kty.lower() == "oct":
            raise BootstrapError(f"JWKS key at index {index} uses forbidden symmetric kty 'oct'")
        leaked = PRIVATE_JWK_FIELDS.intersection(entry.keys())
        if leaked:
            raise BootstrapError(
                f"JWKS key at index {index} contains private key material: {sorted(leaked)}"
            )
        validated_keys.append(dict(entry))
    return {"keys": validated_keys}


def fetch_jwks(
    jwks_url: str,
    *,
    allow_http: bool,
    timeout: float = DEFAULT_TIMEOUT_SECONDS,
    opener: Opener | None = None,
) -> dict[str, Any]:
    validated_url = validate_url(
        jwks_url,
        label="jwks_url",
        allow_http=allow_http,
        allow_docker_internal=True,
    )
    if timeout <= 0 or timeout > MAX_TIMEOUT_SECONDS:
        raise BootstrapError(f"timeout must be between 0 and {MAX_TIMEOUT_SECONDS} seconds")
    request = urllib.request.Request(
        validated_url,
        headers={"Accept": "application/json", "User-Agent": "dataviz-g2a-bootstrap/1"},
        method="GET",
    )
    transport = opener or _default_opener
    try:
        with transport(request, timeout=timeout) as response:
            status = getattr(response, "status", None)
            if status is None and hasattr(response, "getcode"):
                status = response.getcode()
            if status != 200:
                raise BootstrapError(f"JWKS endpoint returned HTTP {status}")
            raw = response.read(MAX_JWKS_BYTES + 1)
    except BootstrapError:
        raise
    except urllib.error.HTTPError as exc:
        raise BootstrapError(f"JWKS endpoint returned HTTP {exc.code}: {exc.reason}") from exc
    except (urllib.error.URLError, OSError) as exc:
        raise BootstrapError(f"failed to fetch JWKS from {validated_url}: {exc}") from exc
    if len(raw) > MAX_JWKS_BYTES:
        raise BootstrapError(f"JWKS response exceeded {MAX_JWKS_BYTES} bytes")
    try:
        parsed = json.loads(raw.decode("utf-8"))
    except (UnicodeDecodeError, json.JSONDecodeError) as exc:
        raise BootstrapError("JWKS response is not valid UTF-8 JSON") from exc
    return validate_jwks_document(parsed)


def format_jwks_env_value(
    issuer: str,
    jwks_doc: Mapping[str, Any],
    *,
    allow_http: bool = False,
    jwks_uri: str | None = None,
) -> str:
    canonical_issuer = validate_url(
        issuer,
        label="issuer",
        allow_http=allow_http,
        allow_docker_internal=True,
    )
    validated_jwks = validate_jwks_document(dict(jwks_doc))
    validated_jwks["jwks_uri"] = refresh_uri(canonical_issuer, jwks_uri, allow_http=allow_http)
    rendered = json.dumps(
        {canonical_issuer: validated_jwks},
        separators=(",", ":"),
        sort_keys=True,
        ensure_ascii=True,
    )
    if "\n" in rendered or "\r" in rendered:
        raise BootstrapError("canonical DATAVIZ_JWKS_JSON must fit on a single line")
    return rendered


def build_spa_auth_config(
    *,
    issuer: str,
    client_id: str,
    audience: str,
    allow_http: bool = False,
    api_origins: Sequence[str] | None = None,
    social_targets: Sequence[str] = (),
    callback_path: str = "/auth/callback",
    signed_out_path: str = "/",
) -> dict[str, Any]:
    canonical_issuer = validate_url(
        issuer,
        label="issuer",
        allow_http=allow_http,
        allow_docker_internal=False,
    )
    if not isinstance(client_id, str) or not CLIENT_ID_PATTERN.fullmatch(client_id):
        raise BootstrapError("client_id must match ^[A-Za-z0-9_.~-]{1,128}$")
    canonical_resource = validate_url(
        audience,
        label="audience",
        allow_http=allow_http,
        allow_docker_internal=False,
    )
    if not APP_PATH_PATTERN.fullmatch(callback_path) or callback_path == "/":
        raise BootstrapError("callback_path must be a non-root application path")
    if not APP_PATH_PATTERN.fullmatch(signed_out_path):
        raise BootstrapError("signed_out_path must be a valid application path")
    auth: dict[str, Any] = {
        "mode": "oidc",
        "authority": canonical_issuer,
        "issuer": canonical_issuer,
        "clientId": client_id,
        "resource": canonical_resource,
        "scopes": list(DEFAULT_SPA_SCOPES),
        "organizations": True,
        "directSignIn": [
            name for target, name in SOCIAL_TARGETS.items() if target in social_targets
        ],
        "prompt": "consent",
        "callbackPath": callback_path,
        "signedOutPath": signed_out_path,
        "returnPathPrefixes": ["/app"],
    }
    if api_origins is not None:
        if not api_origins or len(api_origins) > 10:
            raise BootstrapError("api_origins must contain between 1 and 10 origins")
        validated_origins = list(
            dict.fromkeys(
                validate_url(
                    origin,
                    label="api_origin",
                    allow_http=allow_http,
                    allow_docker_internal=False,
                    allow_path=False,
                )
                for origin in api_origins
            )
        )
        auth["apiOrigins"] = validated_origins
    if FORBIDDEN_SPA_KEYS.intersection(auth.keys()):
        raise BootstrapError("SPA auth config must never contain client secrets")
    return {"auth": auth}


def render_spa_config_snippet(
    *,
    issuer: str,
    client_id: str,
    audience: str,
    allow_http: bool = False,
    api_origins: Sequence[str] | None = None,
    social_targets: Sequence[str] = (),
    callback_path: str = "/auth/callback",
    signed_out_path: str = "/",
) -> str:
    payload = build_spa_auth_config(
        issuer=issuer,
        client_id=client_id,
        audience=audience,
        allow_http=allow_http,
        api_origins=api_origins,
        social_targets=social_targets,
        callback_path=callback_path,
        signed_out_path=signed_out_path,
    )
    serialized = json.dumps(payload, indent=2, sort_keys=True, ensure_ascii=True)
    escaped = (
        serialized.replace("&", "\\u0026")
        .replace("<", "\\u003c")
        .replace(">", "\\u003e")
        .replace("\u2028", "\\u2028")
        .replace("\u2029", "\\u2029")
    )
    return f"window.__DATAVIZ_CONFIG__ = {escaped};\n"


def upsert_env_assignment(existing: str, key: str, value: str) -> str:
    if not ENV_KEY_PATTERN.fullmatch(key):
        raise BootstrapError(f"invalid environment variable name: {key!r}")
    if "\n" in value or "\r" in value:
        raise BootstrapError(f"{key} value must not contain newlines")
    line_ending = "\r\n" if "\r\n" in existing else "\n"
    assignment = f"{key}={value}"
    if not existing:
        return f"{assignment}\n"
    raw_lines = existing.splitlines(keepends=True)
    prefix = f"{key}="
    matches = [idx for idx, line in enumerate(raw_lines) if line.startswith(prefix)]
    if len(matches) > 1:
        raise BootstrapError(f"duplicate {key} entries found in target env file")
    if len(matches) == 1:
        idx = matches[0]
        ending = (
            "\r\n"
            if raw_lines[idx].endswith("\r\n")
            else ("\n" if raw_lines[idx].endswith("\n") else "")
        )
        raw_lines[idx] = f"{assignment}{ending}"
        return "".join(raw_lines)
    if not existing.endswith(("\n", "\r")):
        return f"{existing}{line_ending}{assignment}{line_ending}"
    return f"{existing}{assignment}{line_ending}"


def _try_lock(descriptor: int) -> bool:
    try:
        if sys.platform == "win32":
            msvcrt.locking(descriptor, msvcrt.LK_NBLCK, 1)
        else:
            fcntl.flock(descriptor, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except (BlockingIOError, PermissionError):
        return False
    return True


@contextmanager
def exclusive_run(name: str) -> Generator[None, None, None]:
    path = Path(tempfile.gettempdir()) / f"dataviz-logto-{name}.lock"
    flags = os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0)
    try:
        try:
            descriptor = os.open(path, flags | os.O_CREAT | os.O_EXCL, 0o644)
            os.chmod(path, 0o644)
        except FileExistsError:
            descriptor = os.open(path, flags)
    except OSError as exc:
        raise BootstrapError(f"cannot open the lock file {path}") from exc
    try:
        deadline = time.monotonic() + LOCK_TIMEOUT_SECONDS
        while not _try_lock(descriptor):
            if time.monotonic() >= deadline:
                raise BootstrapError("another run is still in progress on this computer")
            time.sleep(0.05)
        yield
    finally:
        os.close(descriptor)


def _sync_directory(path: Path) -> None:
    if sys.platform == "win32":
        return
    descriptor = os.open(path, os.O_RDONLY)
    try:
        os.fsync(descriptor)
    finally:
        os.close(descriptor)


def _read_output(path: Path) -> str | None:
    if path.is_symlink():
        raise BootstrapError(f"refusing to write through symlink: {path}")
    try:
        return path.read_text(encoding="utf-8")
    except FileNotFoundError:
        return None
    except UnicodeError:
        raise BootstrapError(f"{path} is not valid UTF-8") from None


def _sync_file(path: Path, render: Callable[[str], str], *, mode: int, mutate: bool) -> str:
    current = _read_output(path)
    content = render(current or "")
    if current == content:
        if mutate and mode == 0o600:
            os.chmod(path, mode)
        return "unchanged"
    if not mutate:
        return "would_create" if current is None else "would_update"
    path.parent.mkdir(parents=True, exist_ok=True)
    abandoned = re.compile(re.escape(f".{path.name}.") + r"[0-9a-f]{16}\.tmp")
    for item in list(path.parent.iterdir()):
        if abandoned.fullmatch(item.name):
            item.unlink(missing_ok=True)
    tmp_path = path.parent / f".{path.name}.{secrets.token_hex(8)}.tmp"
    fd = os.open(tmp_path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, mode)
    try:
        with os.fdopen(fd, "w", encoding="utf-8", newline="") as handle:
            handle.write(content)
            handle.flush()
            os.fsync(handle.fileno())
        os.chmod(tmp_path, mode)
        if _read_output(path) != current:
            raise BootstrapError(f"{path} changed during this run and was not replaced")
        os.replace(tmp_path, path)
        _sync_directory(path.parent)
    finally:
        tmp_path.unlink(missing_ok=True)
    return "created" if current is None else "updated"


def versioned_path(path: Path, content: str) -> Path:
    digest = hashlib.sha256(content.encode()).hexdigest()[:16]
    return path.parent.resolve() / f"{path.stem}.{digest}{path.suffix}"


def env_path(path: Path) -> str:
    value = path.as_posix()
    if UNSAFE_ENV_PATH_PATTERN.search(value.removeprefix(path.drive)):
        raise BootstrapError(
            f"{path} contains characters that Compose cannot read from an env file"
        )
    return value


def publish(
    output: Path | None,
    jwks_env_value: str,
    spa_output: Path | None,
    spa_snippet: str | None,
    *,
    mutate: bool,
) -> dict[str, str]:
    status = {
        "jwks_status": "validated",
        "spa_config_status": "skipped" if spa_snippet is None else "validated",
        "interrupted_run": "none",
    }
    files: list[tuple[str, Path, Callable[[str], str], int]] = []
    assignments = {"DATAVIZ_JWKS_JSON": jwks_env_value}
    as_json = output is not None and output.suffix.lower() == ".json"
    if output is not None and spa_output is not None and spa_snippet is not None:
        if as_json:
            raise BootstrapError(
                "a JSON --output cannot be published together with --spa-config-output. "
                "Use an env file for both or run the command once for each file"
            )
        version = versioned_path(spa_output, spa_snippet)
        assignments["DATAVIZ_WEB_AUTH_FILE"] = env_path(version)
        files.append(("spa_version_status", version, lambda _: spa_snippet, 0o644))
    if output is not None:

        def render_output(existing: str) -> str:
            if as_json:
                return f"{jwks_env_value}\n"
            for key, value in assignments.items():
                existing = upsert_env_assignment(existing, key, value)
            return existing

        files.append(("jwks_status", output, render_output, 0o600))
    if spa_output is not None and spa_snippet is not None:
        files.append(("spa_config_status", spa_output, lambda _: spa_snippet, 0o644))

    marker = output.with_name(output.name + ".logto-incomplete") if output is not None else None
    recorded = _read_output(marker) if marker is not None else None
    if recorded is not None:
        status["interrupted_run"] = "detected"
        if mutate and (spa_output is None or recorded != f"{spa_output.resolve()}\n"):
            raise BootstrapError(
                "an earlier run stopped before it wrote both files. Run it again with the same "
                f"--output and --spa-config-output {recorded.strip()}"
            )
    for key, path, render, mode in files:
        status[key] = _sync_file(path, render, mode=mode, mutate=False)
    if not mutate:
        return status

    written: list[str] = []
    try:
        for key, path, render, mode in files:
            status[key] = _sync_file(path, render, mode=mode, mutate=True)
            if status[key] != "unchanged":
                written.append(str(path))
        if marker is not None and recorded is not None:
            marker.unlink(missing_ok=True)
            _sync_directory(marker.parent)
            status["interrupted_run"] = "recovered"
    except (BootstrapError, OSError) as exc:
        raise BootstrapError(
            f"{exc}. Files written by this run: {', '.join(written) or 'none'}. "
            "Run the same command again"
        ) from exc
    return status


def provisioned_spa(path: Path, issuer: str) -> tuple[str, str, list[str]]:
    try:
        report = json.loads(path.read_text(encoding="utf-8-sig"))
        auth = report["auth"]
        client = auth["clientId"]
        resource = auth["resource"]
        callbacks = report["callbacks"]
        if (
            report["dryRun"] is not False
            or auth["issuer"] != issuer
            or not isinstance(client, str)
            or not isinstance(resource, str)
            or not isinstance(callbacks, dict)
        ):
            raise ValueError
        targets = [target for target in SOCIAL_TARGETS if target in callbacks]
        expected = [SOCIAL_TARGETS[target] for target in targets]
        if auth["directSignIn"] != expected:
            raise ValueError
        return client, resource, targets
    except (KeyError, TypeError, ValueError, OSError) as exc:
        raise BootstrapError("Expected a successful provisioning result for this issuer") from exc


def _build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(prog="g2a_bootstrap_logto")
    parser.add_argument("--issuer", required=True)
    parser.add_argument("--jwks-url", help="URL used by this command for the initial key fetch")
    parser.add_argument(
        "--jwks-uri",
        help="Key refresh URL for the API container. Loopback issuers use the Logto service by default.",
    )
    parser.add_argument("--allow-http", action="store_true")
    parser.add_argument("--output", type=Path, default=None)
    parser.add_argument("--client-id", default=None)
    parser.add_argument(
        "--provisioning-result",
        type=Path,
        help="Use the client, audience and enabled social connectors from g2a_provision_logto.py JSON output",
    )
    parser.add_argument("--audience", default=None)
    parser.add_argument("--api-origin", action="append", default=None)
    parser.add_argument(
        "--spa-config-output",
        type=Path,
        default=None,
        help="Web sign-in file. With an env --output, a copy named after its content is also written and DATAVIZ_WEB_AUTH_FILE selects it together with the new keys",
    )
    parser.add_argument("--timeout", type=float, default=DEFAULT_TIMEOUT_SECONDS)
    parser.add_argument("--check", action="store_true")
    parser.add_argument("--dry-run", action="store_true")
    return parser


def main(argv: Sequence[str] | None = None, *, opener: Opener | None = None) -> int:
    parser = _build_parser()
    args = parser.parse_args(list(argv) if argv is not None else None)
    mutate = not (args.check or args.dry_run)
    try:
        canonical_issuer = validate_url(
            args.issuer,
            label="issuer",
            allow_http=args.allow_http,
            allow_docker_internal=True,
        )
        jwks_url = (
            validate_url(
                args.jwks_url,
                label="jwks_url",
                allow_http=args.allow_http,
                allow_docker_internal=True,
            )
            if args.jwks_url
            else build_jwks_url(canonical_issuer, allow_http=args.allow_http)
        )
        jwks_uri = refresh_uri(canonical_issuer, args.jwks_uri, allow_http=args.allow_http)
        targets: list[str] = []
        if args.provisioning_result:
            if args.client_id is not None or args.audience is not None:
                raise BootstrapError("Use --provisioning-result without --client-id or --audience")
            args.client_id, args.audience, targets = provisioned_spa(
                args.provisioning_result, canonical_issuer
            )
        spa_requested = any(
            item is not None
            for item in (args.client_id, args.audience, args.api_origin, args.spa_config_output)
        )
        spa_snippet: str | None = None
        if spa_requested:
            if not args.client_id or not args.audience:
                raise BootstrapError(
                    "--client-id and --audience must both be provided to generate SPA auth config"
                )
            spa_snippet = render_spa_config_snippet(
                issuer=canonical_issuer,
                client_id=args.client_id,
                audience=args.audience,
                allow_http=args.allow_http,
                api_origins=args.api_origin,
                social_targets=targets,
            )
        jwks_doc = fetch_jwks(
            jwks_url,
            allow_http=args.allow_http,
            timeout=args.timeout,
            opener=opener,
        )
        jwks_env_value = format_jwks_env_value(
            canonical_issuer,
            jwks_doc,
            allow_http=args.allow_http,
            jwks_uri=jwks_uri,
        )
        with exclusive_run("bootstrap") if mutate else nullcontext():
            status = publish(
                args.output, jwks_env_value, args.spa_config_output, spa_snippet, mutate=mutate
            )
    except (BootstrapError, OSError) as exc:
        sys.stderr.write(f"error: {exc}\n")
        return 1

    key_ids = [
        str(key["kid"])
        for key in jwks_doc["keys"]
        if isinstance(key.get("kid"), str) and key["kid"]
    ]
    summary = {
        "issuer": canonical_issuer,
        "jwks_url": jwks_url,
        "jwks_uri": jwks_uri,
        "key_count": len(jwks_doc["keys"]),
        "key_ids": key_ids,
        **status,
    }
    sys.stdout.write(json.dumps(summary, sort_keys=True) + "\n")
    if args.check and {"would_create", "would_update", "detected"}.intersection(status.values()):
        return EXIT_DRIFT
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
