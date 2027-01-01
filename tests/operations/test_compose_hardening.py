from __future__ import annotations

import io
import json
import os
import re
import shutil
import stat
import subprocess
import urllib.error
import urllib.request
from collections.abc import Iterable
from dataclasses import dataclass
from pathlib import Path
from typing import Any

import pytest

from scripts.deploy import g2a_bootstrap_logto as bootstrap_logto

ROOT = Path(__file__).resolve().parents[2]
MIN_MEMORY_BYTES = 128 * 1024**2
MAX_MEMORY_BYTES = 16 * 1024**3
MIN_PIDS = 64
MAX_PIDS = 4096
MEMORY_UNIT_BYTES = {"": 1, "k": 1024, "m": 1024**2, "g": 1024**3, "t": 1024**4}
RESTART_POLICIES = frozenset({"no", "always", "on-failure", "unless-stopped"})
BLOCK_SCALAR_HEADERS = frozenset({"|", "|-", "|+", ">", ">-", ">+"})
INTERPOLATED = re.compile(r"^\$\{(?P<variable>[A-Z][A-Z0-9_]*):-(?P<default>[^}]+)\}$")
MEMORY_VALUE = re.compile(r"^(?P<amount>[0-9]+)(?P<unit>[kmgt]?)(?:i?b)?$", re.IGNORECASE)
PIDS_VALUE = re.compile(r"^[0-9]+$")
TMPFS_SIZE = re.compile(r"(?:^|[:,])size=(?P<size>[^,]+)")


@dataclass(frozen=True)
class Stack:
    compose: Path
    env_example: Path
    dockerfile: Path
    services: frozenset[str]
    one_shot: frozenset[str]
    no_new_privileges: frozenset[str]
    cap_drop_all: frozenset[str]
    read_only: frozenset[str]
    overlay: Path | None = None


STACKS = {
    "g2a": Stack(
        compose=Path("deploy/g2a/compose.yaml"),
        env_example=Path("deploy/g2a/.env.example"),
        dockerfile=Path("deploy/g2a/Dockerfile.server"),
        services=frozenset(
            {
                "api",
                "db",
                "db-grants",
                "logto",
                "mcp",
                "migrate",
                "minio",
                "minio-init",
                "monitor",
                "web",
                "worker",
            }
        ),
        one_shot=frozenset({"db-grants", "migrate", "minio-init"}),
        no_new_privileges=frozenset(
            {
                "api",
                "db",
                "db-grants",
                "mcp",
                "migrate",
                "minio",
                "minio-init",
                "monitor",
                "web",
                "worker",
            }
        ),
        cap_drop_all=frozenset(
            {"api", "db", "db-grants", "mcp", "migrate", "minio", "monitor", "web", "worker"}
        ),
        read_only=frozenset({"api", "mcp", "migrate", "monitor", "web", "worker"}),
    ),
    "compose": Stack(
        compose=Path("deploy/compose/compose.yaml"),
        overlay=Path("deploy/compose/compose.local.yaml"),
        env_example=Path("deploy/compose/.env.example"),
        dockerfile=Path("deploy/g2a/Dockerfile.server"),
        services=frozenset(
            {
                "dataviz-service",
                "dataviz-worker",
                "db-grants",
                "migrate",
                "minio",
                "minio-init",
                "monitor",
                "postgres",
            }
        ),
        one_shot=frozenset({"db-grants", "migrate", "minio-init"}),
        no_new_privileges=frozenset(
            {
                "dataviz-service",
                "dataviz-worker",
                "db-grants",
                "migrate",
                "minio",
                "minio-init",
                "monitor",
                "postgres",
            }
        ),
        cap_drop_all=frozenset(
            {
                "dataviz-service",
                "dataviz-worker",
                "db-grants",
                "migrate",
                "minio",
                "monitor",
                "postgres",
            }
        ),
        read_only=frozenset({"dataviz-service", "dataviz-worker", "migrate", "monitor"}),
    ),
}


def _lines(text: str) -> list[tuple[int, str]]:
    return [(len(raw) - len(raw.lstrip(" ")), raw.strip()) for raw in text.splitlines()]


def _next_entry(lines: list[tuple[int, str]], pos: int) -> int:
    while pos < len(lines) and (not lines[pos][1] or lines[pos][1].startswith("#")):
        pos += 1
    return pos


def _scalar(raw: str) -> str:
    if len(raw) > 1 and raw[0] == raw[-1] and raw[0] in "'\"":
        return raw[1:-1]
    return raw


def _value(lines: list[tuple[int, str]], raw: str, pos: int, indent: int) -> tuple[Any, int]:
    if raw in BLOCK_SCALAR_HEADERS:
        start = pos
        while pos < len(lines) and (not lines[pos][1] or lines[pos][0] > indent):
            pos += 1
        return "\n".join(text for _, text in lines[start:pos]), pos
    if raw:
        return _scalar(raw), pos
    nested = _next_entry(lines, pos)
    if nested < len(lines) and lines[nested][0] > indent:
        return _parse_block(lines, nested, lines[nested][0])
    return None, pos


def _parse_block(lines: list[tuple[int, str]], pos: int, indent: int) -> tuple[Any, int]:
    pos = _next_entry(lines, pos)
    sequence = lines[pos][1].startswith("-")
    block: Any = [] if sequence else {}
    while (pos := _next_entry(lines, pos)) < len(lines) and lines[pos][0] == indent:
        if lines[pos][1].startswith("-") != sequence:
            raise ValueError(f"mixed block content at line {pos + 1}")
        text = lines[pos][1]
        pos += 1
        if sequence:
            item = text[1:].strip()
            if not item or ": " in item or item.endswith(":"):
                raise ValueError(f"unsupported sequence item at line {pos}")
            value, pos = _value(lines, item, pos, indent)
            block.append(value)
            continue
        key, _, raw = text.partition(":")
        block[key], pos = _value(lines, raw.strip(), pos, indent)
    return block, pos


def _parse(text: str) -> dict[str, Any]:
    lines = _lines(text)
    document, pos = _parse_block(lines, 0, 0)
    pos = _next_entry(lines, pos)
    if pos != len(lines):
        raise ValueError(f"unsupported YAML at line {pos + 1}")
    assert isinstance(document, dict), "compose file must be a mapping"
    return document


def _document(path: Path) -> dict[str, Any]:
    services = _parse((ROOT / path).read_text(encoding="utf-8"))["services"]
    assert isinstance(services, dict), f"{path}: services must be a mapping"
    return services


def _services(stack: str) -> dict[str, dict[str, Any]]:
    spec = STACKS[stack]
    services = _document(spec.compose)
    if spec.overlay is not None:
        layer = _document(spec.overlay)
        services = {
            name: {**services.get(name, {}), **layer.get(name, {})}
            for name in services.keys() | layer.keys()
        }
    assert set(services) == spec.services, f"{stack}: service inventory changed"
    return services


def _limit_variables(services: Iterable[dict[str, Any]]) -> dict[str, str]:
    referenced: dict[str, str] = {}
    for service in services:
        for key in ("mem_limit", "pids_limit"):
            match = INTERPOLATED.fullmatch(str(service.get(key)))
            if match is not None:
                referenced[match["variable"]] = match["default"]
    return referenced


def _default(value: Any, where: str, key: str) -> str:
    assert isinstance(value, str) and value.strip(), f"{where}: {key} is missing or empty"
    match = INTERPOLATED.fullmatch(value)
    return match["default"] if match else value


def _memory_bytes(value: str, where: str) -> int:
    match = MEMORY_VALUE.fullmatch(value.strip())
    assert match, f"{where}: unparseable byte size {value!r}"
    return int(match["amount"]) * MEMORY_UNIT_BYTES[match["unit"].lower()]


def _pids(value: str, where: str) -> int:
    assert PIDS_VALUE.fullmatch(value.strip()), (
        f"{where}: pids limit must be a positive integer, got {value!r}"
    )
    return int(value)


def _tmpfs_bytes(service: dict[str, Any], where: str) -> int:
    mounts = service.get("tmpfs") or []
    assert isinstance(mounts, list), f"{where}: tmpfs must be a block sequence"
    total = 0
    for mount in mounts:
        match = TMPFS_SIZE.search(str(mount))
        assert match, f"{where}: tmpfs mount {mount!r} must declare size="
        total += _memory_bytes(match["size"], where)
    return total


@pytest.mark.parametrize("stack", sorted(STACKS))
def test_every_service_has_bounded_memory_and_pid_limits(stack: str) -> None:
    for name, service in _services(stack).items():
        where = f"{stack}/{name}"
        memory = _memory_bytes(_default(service.get("mem_limit"), where, "mem_limit"), where)
        pids = _pids(_default(service.get("pids_limit"), where, "pids_limit"), where)
        assert MIN_MEMORY_BYTES <= memory <= MAX_MEMORY_BYTES, (
            f"{where}: mem_limit resolves to {memory} bytes"
        )
        assert MIN_PIDS <= pids <= MAX_PIDS, f"{where}: pids_limit resolves to {pids}"
        scratch = _tmpfs_bytes(service, where)
        assert memory > scratch, (
            f"{where}: mem_limit {memory} must exceed its {scratch} bytes of tmpfs"
        )


@pytest.mark.parametrize("stack", sorted(STACKS))
def test_long_running_services_restart_and_one_shot_jobs_exit(stack: str) -> None:
    spec = STACKS[stack]
    for name, service in _services(stack).items():
        restart = service.get("restart")
        assert restart in RESTART_POLICIES, f"{stack}/{name}: restart is {restart!r}"
        assert (restart == "no") == (name in spec.one_shot), (
            f"{stack}/{name}: restart {restart!r} mismatch"
        )


@pytest.mark.parametrize("stack", sorted(STACKS))
def test_hardening_inventory_is_preserved(stack: str) -> None:
    spec = STACKS[stack]
    services = _services(stack)
    actual = {
        key: {
            name
            for name, service in services.items()
            if isinstance(service.get(key), list) and member in service[key]
        }
        for key, member in (("security_opt", "no-new-privileges:true"), ("cap_drop", "ALL"))
    }
    actual["read_only"] = {
        name for name, service in services.items() if service.get("read_only") == "true"
    }
    expected = {
        "security_opt": spec.no_new_privileges,
        "cap_drop": spec.cap_drop_all,
        "read_only": spec.read_only,
    }
    for key, hardened in expected.items():
        assert actual[key] == hardened, f"{stack}: {key} hardening changed"
    for name in sorted(spec.read_only):
        mounts = [
            mount
            for mount in services[name].get("tmpfs") or []
            if str(mount).partition(":")[0] == "/tmp"
        ]
        assert len(mounts) == 1, (
            f"{stack}/{name}: read-only root filesystem needs exactly one /tmp tmpfs"
        )
        options = set(mounts[0].partition(":")[2].split(","))
        assert {"noexec", "nosuid", "nodev"} <= options, (
            f"{stack}/{name}: /tmp tmpfs options weakened"
        )


@pytest.mark.parametrize("stack", sorted(STACKS))
def test_limit_variables_are_documented_with_their_defaults(stack: str) -> None:
    spec = STACKS[stack]
    example = (ROOT / spec.env_example).read_text(encoding="utf-8")
    documented = dict(
        line.split("=", 1) for line in example.splitlines() if line and not line.startswith("#")
    )
    referenced = _limit_variables(_services(stack).values())
    stale = {key for key in documented if key.endswith(("_MEM_LIMIT", "_PIDS_LIMIT"))} - set(
        referenced
    )
    assert not stale, f"{stack}: {spec.env_example} documents unused limits {sorted(stale)}"
    own = referenced if spec.overlay is None else _limit_variables(_document(spec.compose).values())
    missing = own.keys() - documented.keys()
    assert not missing, f"{stack}: document {sorted(missing)} in {spec.env_example}"
    for variable, default in sorted(referenced.items()):
        if variable in documented:
            assert documented[variable] == default, (
                f"{stack}: {spec.env_example} documents {variable}={documented[variable]}, "
                f"not {default}"
            )


@pytest.mark.parametrize("stack", sorted(STACKS))
def test_backend_services_run_the_native_image(stack: str) -> None:
    spec = STACKS[stack]
    text = (ROOT / spec.compose).read_text(encoding="utf-8")
    assert spec.dockerfile.as_posix() in text
    dockerfile = (ROOT / spec.dockerfile).read_text(encoding="utf-8")
    instructions = [line.strip() for line in dockerfile.splitlines()]
    bases = [line for line in instructions if line.startswith("FROM ")]
    assert not any("python" in base for base in bases)
    assert any(line.startswith("USER ") and line != "USER root" for line in instructions)


def test_compose_runs_with_a_restricted_runtime_role() -> None:
    folder = ROOT / "deploy/compose"
    document = _parse((folder / "compose.yaml").read_text(encoding="utf-8"))
    example = (folder / ".env.example").read_text(encoding="utf-8")
    documented = dict(re.findall(r"^# secrets/(\w+) -> (.+)$", example, re.MULTILINE))
    assert documented.keys() == document["secrets"].keys()
    assert documented["admin_database_url"].startswith("postgresql://dataviz_admin:")
    assert documented["database_url"].startswith("postgresql://dataviz_runtime:")

    roles = (folder / "db-init/01-databases.sh").read_text(encoding="utf-8")
    for role in ("dataviz_admin", "dataviz_runtime"):
        assert re.search(
            rf"CREATE ROLE {role} LOGIN PASSWORD :'\w+'\s+"
            "NOSUPERUSER NOBYPASSRLS NOCREATEROLE NOCREATEDB NOREPLICATION;",
            roles,
        )

    services = document["services"]
    assert "./db-init:/docker-entrypoint-initdb.d:ro" in services["postgres"]["volumes"]
    finished = {"condition": "service_completed_successfully"}
    assert services["db-grants"]["depends_on"]["migrate"] == finished
    for name in ("dataviz-service", "dataviz-worker", "monitor"):
        assert services[name]["depends_on"]["db-grants"] == finished
        assert "database_url" in services[name]["secrets"]
        assert "admin_database_url" not in services[name]["secrets"]


def test_g2a_web_is_non_root_hardened_and_aligned_on_port_8080() -> None:
    dockerfile = (ROOT / "deploy/g2a/Dockerfile.web").read_text(encoding="utf-8")
    dockerfile_lines = [line.strip() for line in dockerfile.splitlines()]
    assert "FROM nginxinc/nginx-unprivileged:1.27-alpine" in dockerfile_lines
    assert "COPY deploy/g2a/nginx.conf /etc/nginx/nginx.conf" in dockerfile_lines
    assert "USER 101:101" in dockerfile_lines
    assert "EXPOSE 8080" in dockerfile_lines
    assert "EXPOSE 80" not in dockerfile_lines

    nginx_conf = (ROOT / "deploy/g2a/nginx.conf").read_text(encoding="utf-8")
    assert "listen 8080;" in nginx_conf
    assert "listen 80;" not in nginx_conf
    assert "pid /tmp/nginx.pid;" in nginx_conf
    for temp_directive in (
        "client_body_temp_path /tmp/client_temp;",
        "proxy_temp_path /tmp/proxy_temp;",
        "fastcgi_temp_path /tmp/fastcgi_temp;",
        "uwsgi_temp_path /tmp/uwsgi_temp;",
        "scgi_temp_path /tmp/scgi_temp;",
    ):
        assert temp_directive in nginx_conf
    for required_fragment in (
        "server_tokens off;",
        'add_header X-Content-Type-Options "nosniff" always;',
        'add_header Referrer-Policy "strict-origin-when-cross-origin" always;',
        "location = /healthz {",
        "location /api/ {",
        'location ~ "^/api/projects/[^/]+/(connector-credentials|data-sources|upload-links)(/|$)" {',
        "location = /api/upload-links/file {",
        'location ~ "^/api/workspaces/[^/]+/(projects/[^/]+/)?invitations(/|$)" {',
        'location ~ "^/mcp(/|$)" {',
        'add_header Cache-Control "public, max-age=31536000, immutable";',
        'add_header Cache-Control "no-cache" always;',
        "try_files $uri /index.html;",
        "real_ip_header X-Forwarded-For;",
        "limit_req_status 429;",
        "limit_conn_status 429;",
    ):
        assert required_fragment in nginx_conf
    for block in nginx_conf.split("location ")[1:]:
        if "proxy_pass" in block:
            assert "limit_req zone=requests" in block
        if "/uploads$" in block or "= /api/upload-links/file" in block:
            for directive in (
                "limit_conn connections 100;",
                "limit_conn uploads 4;",
                "client_max_body_size 1g;",
                "proxy_http_version 1.1;",
                "proxy_request_buffering off;",
            ):
                assert directive in block

    web = _services("g2a")["web"]
    assert web["read_only"] == "true"
    assert "ALL" in web["cap_drop"]
    assert "no-new-privileges:true" in web["security_opt"]
    assert any(str(port).endswith(":8080") for port in web["ports"])
    assert not any(str(port).endswith(":80") for port in web["ports"])
    tmpfs_by_path = {
        str(mount).partition(":")[0]: set(str(mount).partition(":")[2].split(","))
        for mount in web["tmpfs"]
    }
    assert {"/tmp", "/var/cache/nginx"} <= tmpfs_by_path.keys()
    assert {"noexec", "nosuid", "nodev"} <= tmpfs_by_path["/var/cache/nginx"]
    healthcheck = web.get("healthcheck")
    assert isinstance(healthcheck, dict)
    assert "http://127.0.0.1:8080/" in str(healthcheck.get("test", ""))


def test_g2a_csv_uploads_stream_past_the_web_tmpfs() -> None:
    nginx_conf = (ROOT / "deploy/g2a/nginx.conf").read_text(encoding="utf-8")
    assert "limit_conn_zone $binary_remote_addr zone=uploads:10m;" in nginx_conf
    blocks = re.findall(r'location ~ "([^"]*)" \{([^{}]*)\}', nginx_conf)
    expected = {
        "/api/projects/p1/uploads": "1g",
        "/api/workspaces/w1/uploads": "1g",
        "/api/projects/p1/uploads/extra": None,
        "/api/workspaces/w1/projects/p1/uploads": None,
        "/api/projects/p1/tabular-sources": None,
        "/api/projects/p1/tabular-sources/": None,
        "/api/projects/p1/tabular-sources/uploads": "65m",
        "/api/projects/p1/tabular-sources/preview": "65m",
        "/api/projects/p1/tabular-sources/create": "65m",
        "/api/projects/p1/tabular-sources/reimport": "65m",
        "/api/projects/p1/tabular-sources/bind": "65m",
        "/api/projects/p1/tabular-sources/source-1/reimport": "65m",
        "/api/projects/p1/tabular-sources/prepare": "16640k",
        "/api/projects/p1/tabular-sources/postgres": None,
        "/api/projects/p1/tabular-sources/source-1/other": None,
        "/api/projects/p1/tabular-sources/preview/extra": None,
    }
    for path, limit in expected.items():
        bodies = [body for pattern, body in blocks if re.search(pattern, path)]
        if limit is None:
            assert not bodies, path
            continue
        assert len(bodies) == 1, path
        directives = [line.strip() for line in bodies[0].splitlines() if line.strip()]
        assert sorted(directives) == sorted(
            [
                "limit_req zone=requests burst=120 nodelay;",
                "limit_conn connections 100;",
                "limit_conn uploads 4;",
                f"client_max_body_size {limit};",
                "proxy_http_version 1.1;",
                "proxy_request_buffering off;",
                "proxy_pass http://api:8000;",
            ]
        ), path


def test_both_stacks_grant_the_runtime_role_the_same_access() -> None:
    policies = []
    for stack in ("g2a", "compose"):
        text = (ROOT / "deploy" / stack / "compose.yaml").read_text(encoding="utf-8")
        found = re.findall(r"<<-'SQL'\n(.*?)\n\s+SQL\n", text, re.DOTALL)
        assert len(found) == 1, stack
        policies.append([line.strip() for line in found[0].splitlines()])
    assert policies[0] == policies[1]
    for statement in (
        "REVOKE INSERT, UPDATE, DELETE ON public.schema_migrations FROM dataviz_runtime;",
        "REVOKE UPDATE, DELETE ON public.write_receipts FROM dataviz_runtime;",
        "GRANT EXECUTE ON FUNCTION public.active_tenant_ids() TO dataviz_runtime;",
    ):
        assert statement in policies[0]


def test_g2a_logto_has_healthcheck_and_api_depends_on_healthy_logto() -> None:
    services = _services("g2a")
    logto_healthcheck = services["logto"].get("healthcheck")
    assert isinstance(logto_healthcheck, dict)
    probe = str(logto_healthcheck.get("test", ""))
    assert "127.0.0.1:3001/" in probe
    assert "/oidc/.well-known/openid-configuration" in probe or "/api/status" in probe
    api_depends = services["api"].get("depends_on")
    assert isinstance(api_depends, dict)
    assert api_depends.get("logto") == {"condition": "service_healthy"}


class _FakeHTTPResponse:
    def __init__(self, payload: bytes, status: int = 200) -> None:
        self._stream = io.BytesIO(payload)
        self.status = status

    def read(self, size: int = -1) -> bytes:
        return self._stream.read(size)

    def __enter__(self) -> _FakeHTTPResponse:
        return self

    def __exit__(self, *args: object) -> None:
        self._stream.close()


SAMPLE_JWKS: dict[str, Any] = {
    "keys": [
        {
            "alg": "ES256",
            "crv": "P-256",
            "kid": "logto-key-1",
            "kty": "EC",
            "use": "sig",
            "x": "MKBCTNIcKUSDii11ySs3526iDZ8AiTo7Tu6KPAqv7D4",
            "y": "4Etl6SRW2YiLUrN5vfvVHuhp7x8PxltmWWlbbM4IFyM",
        }
    ]
}


def test_api_worker_and_monitor_serve_every_active_tenant_by_default() -> None:
    for stack, api, worker in [
        ("g2a", "api", "worker"),
        ("compose", "dataviz-service", "dataviz-worker"),
    ]:
        services = _document(STACKS[stack].compose)
        for name in (api, worker, "monitor"):
            assert services[name]["environment"]["DATAVIZ_WORKER_TENANTS"] == (
                "${DATAVIZ_WORKER_TENANTS:-*}"
            )


@pytest.mark.parametrize("stack", sorted(STACKS))
def test_the_monitor_watches_services_that_exist_and_can_reach_them(stack: str) -> None:
    services = _document(STACKS[stack].compose)
    monitor = services["monitor"]
    assert monitor["networks"] == ["frontend", "backend"]
    targets = monitor["environment"]["DATAVIZ_MONITOR_TARGETS"].split(",")
    hosts = {re.fullmatch(r"[a-z:]+=http://([a-z-]+):\d+/\S*", target)[1] for target in targets}
    assert hosts and hosts <= services.keys()


def test_logto_web_loads_only_the_public_snippet_before_studio(tmp_path: Path) -> None:
    folder = ROOT / "deploy/g2a"
    web = _services("g2a")["web"]
    assert web["volumes"] == [
        "${DATAVIZ_WEB_AUTH_FILE:-./auth-disabled.js}:/usr/share/nginx/html/dataviz-auth.js:ro"
    ]
    assert 'mode: "disabled"' in (folder / "auth-disabled.js").read_text(encoding="utf-8")
    nginx = (folder / "nginx.conf").read_text(encoding="utf-8")
    assert "location = /dataviz-auth.js {" in nginx
    dockerfile = (folder / "Dockerfile.web").read_text(encoding="utf-8")
    command = next(line for line in dockerfile.splitlines() if line.startswith("RUN node -e "))
    node = shutil.which("node")
    if not node:
        pytest.skip("Node required for the Studio HTML injection check")
    html = tmp_path / "dist/studio/index.html"
    html.parent.mkdir(parents=True)
    html.write_text(
        (ROOT / "apps/dataviz_web/index.html").read_text(encoding="utf-8"), encoding="utf-8"
    )
    subprocess.run(
        [node, "-e", command.removeprefix("RUN node -e '").removesuffix("'")],
        check=True,
        cwd=tmp_path,
    )
    output = html.read_text(encoding="utf-8")
    assert output.index('<script src="/dataviz-auth.js"></script>') < output.index(
        '<script type="module"'
    )


def test_bootstrap_logto_builds_jwks_url_and_canonical_jwks_json() -> None:
    assert (
        bootstrap_logto.build_jwks_url("https://auth.example.com", allow_http=False)
        == "https://auth.example.com/oidc/jwks"
    )
    assert (
        bootstrap_logto.build_jwks_url("https://auth.example.com/oidc/", allow_http=False)
        == "https://auth.example.com/oidc/jwks"
    )
    formatted = bootstrap_logto.format_jwks_env_value(
        "https://auth.example.com/oidc/",
        SAMPLE_JWKS,
        allow_http=False,
    )
    parsed = json.loads(formatted)
    assert parsed == {
        "https://auth.example.com/oidc": {
            **SAMPLE_JWKS,
            "jwks_uri": "https://auth.example.com/oidc/jwks",
        }
    }
    assert "\n" not in formatted


def test_bootstrap_logto_separates_refresh_from_fetch_and_untrusted_jwks(
    tmp_path: Path,
    capsys: pytest.CaptureFixture[str],
) -> None:
    output = tmp_path / "keys.json"
    issuer = "https://auth.example.com/oidc"
    refresh = "https://refresh.example.com/keys"
    fetch = "http://localhost:8781/oidc/jwks"
    args = ["--issuer", issuer, "--allow-http", "--jwks-url", fetch, "--output", str(output)]
    seen = []

    def fake_opener(request: urllib.request.Request, *, timeout: float) -> _FakeHTTPResponse:
        seen.append(request.full_url)
        payload = {**SAMPLE_JWKS, "jwks_uri": "https://invalid.example/", "tenant_ids": ["bad"]}
        return _FakeHTTPResponse(json.dumps(payload).encode())

    for uri in ("http://evil.example/keys", "https://user:pass@issuer.example/keys"):
        assert bootstrap_logto.main([*args, "--jwks-uri", uri], opener=fake_opener) == 1
    assert not seen and not output.exists()
    assert bootstrap_logto.main([*args, "--jwks-uri", refresh], opener=fake_opener) == 0
    assert seen == [fetch]
    assert json.loads(output.read_text(encoding="utf-8")) == {
        issuer: {**SAMPLE_JWKS, "jwks_uri": refresh}
    }
    assert json.loads(capsys.readouterr().out)["jwks_uri"] == refresh


def test_bootstrap_logto_rejects_http_fail_closed() -> None:
    issuer = "https://auth.example.com/oidc"
    for host in ("logto", "logto-dev", "10.0.1.10", "172.30.0.5", "192.168.0.1", "[fd00::1]"):
        uri = f"http://{host}:3001/oidc/jwks"
        assert bootstrap_logto.refresh_uri(issuer, uri, allow_http=True) == uri
        with pytest.raises(bootstrap_logto.BootstrapError):
            bootstrap_logto.refresh_uri(issuer, uri, allow_http=False)
    for host in ("8.8.8.8", "logto.example.com", "169.254.169.254", "172.32.0.1"):
        with pytest.raises(bootstrap_logto.BootstrapError):
            bootstrap_logto.refresh_uri(issuer, f"http://{host}/keys", allow_http=True)
    with pytest.raises(bootstrap_logto.BootstrapError):
        bootstrap_logto.build_jwks_url("http://10.0.1.10", allow_http=True)
    with pytest.raises(bootstrap_logto.BootstrapError):
        bootstrap_logto.build_jwks_url("http://localhost:8781/oidc", allow_http=False)
    with pytest.raises(bootstrap_logto.BootstrapError):
        bootstrap_logto.build_jwks_url("http://evil.example.com/oidc", allow_http=True)
    with pytest.raises(bootstrap_logto.BootstrapError):
        bootstrap_logto.build_jwks_url("http://169.254.169.254/latest", allow_http=True)
    with pytest.raises(bootstrap_logto.BootstrapError):
        bootstrap_logto.build_jwks_url("https://user:pass@auth.example.com/oidc", allow_http=False)
    assert (
        bootstrap_logto.build_jwks_url("http://localhost:8781/oidc", allow_http=True)
        == "http://localhost:8781/oidc/jwks"
    )
    assert (
        bootstrap_logto.build_jwks_url("http://logto:3001/oidc", allow_http=True)
        == "http://logto:3001/oidc/jwks"
    )


def test_bootstrap_logto_preserves_es384_public_key(tmp_path: Path) -> None:
    key = {
        "kid": "logto-es384",
        "kty": "EC",
        "alg": "ES384",
        "use": "sig",
        "crv": "P-384",
        "x": "eul5vS0XZa-lu8nowOXiU6BJSXO1EnzYcS-rd-wSX40UWiwG694kZHxFkekQdRew",
        "y": "C30yMPzTGocNtFs_ye6E8VGikHFthwR7-bDCowbYP4Ecmo0cyhZp17ovbe7kvYEQ",
    }
    output = tmp_path / "keys.json"
    issuer = "http://localhost:8781/oidc"

    def fake_opener(request: urllib.request.Request, *, timeout: float) -> _FakeHTTPResponse:
        return _FakeHTTPResponse(json.dumps({"keys": [key]}).encode())

    args = ["--issuer", issuer, "--allow-http", "--output", str(output)]
    assert bootstrap_logto.main(args, opener=fake_opener) == 0
    assert json.loads(output.read_text(encoding="utf-8"))[issuer]["keys"] == [key]
    with pytest.raises(bootstrap_logto.BootstrapError):
        bootstrap_logto.validate_jwks_document({"keys": [{**key, "d": "forbidden"}]})


def test_bootstrap_logto_rejects_invalid_jwks_and_redirects() -> None:
    with pytest.raises(bootstrap_logto.BootstrapError):
        bootstrap_logto.validate_jwks_document({"keys": []})
    with pytest.raises(bootstrap_logto.BootstrapError):
        bootstrap_logto.validate_jwks_document({"keys": [{"kty": "oct", "k": "secret"}]})
    with pytest.raises(bootstrap_logto.BootstrapError):
        bootstrap_logto.validate_jwks_document({"keys": [{"kty": "RSA", "n": "abc", "d": "priv"}]})

    handler = bootstrap_logto._NoRedirectHandler()
    req = urllib.request.Request("https://auth.example.com/oidc/jwks")
    with pytest.raises(urllib.error.HTTPError):
        handler.redirect_request(req, None, 302, "Found", {}, "http://169.254.169.254/")


def test_bootstrap_logto_spa_config_generation_and_validation() -> None:
    snippet = bootstrap_logto.render_spa_config_snippet(
        issuer="https://auth.example.com/oidc",
        client_id="dataviz_spa_01",
        audience="https://api.example.com/v1",
        allow_http=False,
    )
    assert snippet.startswith("window.__DATAVIZ_CONFIG__ = ")
    assert snippet.endswith(";\n")
    body = snippet.removeprefix("window.__DATAVIZ_CONFIG__ = ").removesuffix(";\n")
    parsed = json.loads(body)
    assert parsed["auth"] == {
        "authority": "https://auth.example.com/oidc",
        "callbackPath": "/auth/callback",
        "clientId": "dataviz_spa_01",
        "issuer": "https://auth.example.com/oidc",
        "mode": "oidc",
        "resource": "https://api.example.com/v1",
        "returnPathPrefixes": ["/app"],
        "organizations": True,
        "directSignIn": [],
        "prompt": "consent",
        "scopes": [
            "openid",
            "profile",
            "email",
            "offline_access",
            "urn:logto:scope:organizations",
            "dataviz:read",
            "dataviz:write",
            "jobs:run",
            "admin:all",
        ],
        "signedOutPath": "/",
    }
    for secret_key in ("clientSecret", "client_secret", "secret"):
        assert secret_key not in parsed["auth"]

    with pytest.raises(bootstrap_logto.BootstrapError):
        bootstrap_logto.render_spa_config_snippet(
            issuer="https://auth.example.com/oidc",
            client_id="bad client id!",
            audience="https://api.example.com",
        )
    with pytest.raises(bootstrap_logto.BootstrapError):
        bootstrap_logto.render_spa_config_snippet(
            issuer="https://auth.example.com/oidc",
            client_id="dataviz_spa_01",
            audience="not-a-url",
        )
    with pytest.raises(bootstrap_logto.BootstrapError):
        bootstrap_logto.render_spa_config_snippet(
            issuer="http://logto:3001/oidc",
            client_id="dataviz_spa_01",
            audience="http://localhost:8780/api",
            allow_http=True,
        )


def test_bootstrap_logto_cli_is_idempotent_zero_leak_and_supports_check_and_dry_run(
    tmp_path: Path,
    capsys: pytest.CaptureFixture[str],
) -> None:
    seen_urls: list[str] = []

    def fake_opener(request: urllib.request.Request, *, timeout: float) -> _FakeHTTPResponse:
        seen_urls.append(request.full_url)
        return _FakeHTTPResponse(json.dumps(SAMPLE_JWKS).encode("utf-8"), status=200)

    env_file = tmp_path / "g2a.env"
    env_file.write_text(
        "POSTGRES_PASSWORD=supersecretdbpass123\nDATAVIZ_JWKS_JSON=\nDATAVIZ_OIDC_AUDIENCES=http://localhost:8780/api\n",
        encoding="utf-8",
    )
    spa_file = tmp_path / "runtime-config.js"
    base_args = [
        "--issuer",
        "http://localhost:8781/oidc",
        "--allow-http",
        "--output",
        str(env_file),
        "--client-id",
        "dataviz-local",
        "--audience",
        "http://localhost:8780/api",
        "--spa-config-output",
        str(spa_file),
    ]

    rc_dry = bootstrap_logto.main([*base_args, "--dry-run"], opener=fake_opener)
    assert rc_dry == 0
    out_dry = capsys.readouterr().out
    assert "supersecretdbpass123" not in out_dry
    assert "MKBCTNIcKUSDii11ySs3526iDZ8AiTo7Tu6KPAqv7D4" not in out_dry
    assert json.loads(out_dry)["jwks_status"] == "would_update"
    assert json.loads(out_dry)["spa_config_status"] == "would_create"
    assert not spa_file.exists()
    assert "DATAVIZ_JWKS_JSON=\n" in env_file.read_text(encoding="utf-8")

    rc_drift = bootstrap_logto.main([*base_args, "--check"], opener=fake_opener)
    assert rc_drift == bootstrap_logto.EXIT_DRIFT
    capsys.readouterr()

    rc_first = bootstrap_logto.main(base_args, opener=fake_opener)
    assert rc_first == 0
    out_first = capsys.readouterr().out
    assert "supersecretdbpass123" not in out_first
    assert "MKBCTNIcKUSDii11ySs3526iDZ8AiTo7Tu6KPAqv7D4" not in out_first
    summary_first = json.loads(out_first)
    assert summary_first["jwks_status"] == "updated"
    assert summary_first["spa_config_status"] == "created"
    assert summary_first["key_ids"] == ["logto-key-1"]
    assert seen_urls[-1] == "http://localhost:8781/oidc/jwks"

    if os.name != "nt":
        assert stat.S_IMODE(env_file.stat().st_mode) == 0o600

    env_lines = env_file.read_text(encoding="utf-8").splitlines()
    assert env_lines[0] == "POSTGRES_PASSWORD=supersecretdbpass123"
    assert env_lines[1].startswith("DATAVIZ_JWKS_JSON=")
    written_jwks = json.loads(env_lines[1].split("=", 1)[1])
    assert written_jwks == {
        "http://localhost:8781/oidc": {
            **SAMPLE_JWKS,
            "jwks_uri": "http://logto:3001/oidc/jwks",
        }
    }
    assert env_lines[2] == "DATAVIZ_OIDC_AUDIENCES=http://localhost:8780/api"
    assert spa_file.read_text(encoding="utf-8").startswith("window.__DATAVIZ_CONFIG__ = ")

    rc_second = bootstrap_logto.main(base_args, opener=fake_opener)
    assert rc_second == 0
    summary_second = json.loads(capsys.readouterr().out)
    assert summary_second["jwks_status"] == "unchanged"
    assert summary_second["spa_config_status"] == "unchanged"

    rc_check_ok = bootstrap_logto.main([*base_args, "--check"], opener=fake_opener)
    assert rc_check_ok == 0
    capsys.readouterr()

    rc_reject_http = bootstrap_logto.main(
        ["--issuer", "http://localhost:8781/oidc"],
        opener=fake_opener,
    )
    assert rc_reject_http == 1
    assert "insecure http" in capsys.readouterr().err
