import re
from collections.abc import Iterable
from dataclasses import dataclass
from pathlib import Path
from typing import Any

import pytest

ROOT = Path(__file__).resolve().parents[2]
PYTHON_BASE_IMAGE = "FROM python:3.14-slim-bookworm"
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
        dockerfile=Path("deploy/g2a/Dockerfile.api"),
        services=frozenset(
            {"api", "db", "db-grants", "logto", "migrate", "minio", "minio-init", "web", "worker"}
        ),
        one_shot=frozenset({"db-grants", "migrate", "minio-init"}),
        no_new_privileges=frozenset(
            {"api", "db", "db-grants", "migrate", "minio", "minio-init", "web", "worker"}
        ),
        cap_drop_all=frozenset({"api", "db", "db-grants", "migrate", "minio", "worker"}),
        read_only=frozenset({"api", "migrate", "worker"}),
    ),
    "compose": Stack(
        compose=Path("deploy/compose/compose.yaml"),
        overlay=Path("deploy/compose/compose.local.yaml"),
        env_example=Path("deploy/compose/.env.example"),
        dockerfile=Path("deploy/compose/Dockerfile"),
        services=frozenset(
            {"dataviz-service", "dataviz-worker", "migrate", "minio", "minio-init", "postgres"}
        ),
        one_shot=frozenset({"migrate", "minio-init"}),
        no_new_privileges=frozenset(
            {"dataviz-service", "dataviz-worker", "migrate", "minio", "minio-init", "postgres"}
        ),
        cap_drop_all=frozenset(
            {"dataviz-service", "dataviz-worker", "migrate", "minio", "postgres"}
        ),
        read_only=frozenset({"dataviz-service", "dataviz-worker", "migrate"}),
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
def test_runtime_image_uses_the_pinned_python_base(stack: str) -> None:
    spec = STACKS[stack]
    dockerfile = (ROOT / spec.dockerfile).read_text(encoding="utf-8")
    instructions = [line.strip() for line in dockerfile.splitlines()]
    assert PYTHON_BASE_IMAGE in instructions, (
        f"{spec.dockerfile}: runtime stage must use {PYTHON_BASE_IMAGE}"
    )
