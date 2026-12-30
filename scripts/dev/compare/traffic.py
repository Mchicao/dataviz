import http.client
import json
import multiprocessing
import os
import re
import statistics
import subprocess
import sys
import tempfile
import time
from collections.abc import Generator
from contextlib import ExitStack, contextmanager
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

from differences import Number, leaves, parsed, shown, spread
from programs import HYPERD, MCP, SERVERS, demos, require, show_load
from service import Api, api, free_port, stop, wait_for

SECONDS = 1
ROUNDS = 2
STARTS = 15
SOURCE = "Sample Superstore Dashboard.twbx"
DATASOURCE = "Sample - Superstore"
PROTOCOL = "2025-06-18"
ROUNDING = 1e-12
SHOWN = 6
VARYING = re.compile(
    r"\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(?:\.\d+)?(?:Z|[+-]\d\d:\d\d)"
    r"|[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}"
)
FAILED = (b'"isError":true', b'"error":{')


@dataclass
class Call:
    label: str
    path: str
    body: Any = None
    headers: dict[str, str] = field(default_factory=dict)

    def send(self, connection: http.client.HTTPConnection) -> tuple[int, bytes]:
        data = None if self.body is None else json.dumps(self.body).encode()
        connection.request("GET" if data is None else "POST", self.path, data, self.headers)
        response = connection.getresponse()
        return response.status, response.read()


def reference(name: str) -> dict[str, str]:
    return {"kind": "field_ref", "name": name}


def aggregate(op: str, name: str) -> dict[str, Any]:
    return {"kind": "agg", "name": op, "children": [reference(name)]}


def query() -> dict[str, Any]:
    keys = [reference("Region"), reference("Sub-Category")]
    return {
        "from_datasource": DATASOURCE,
        "select": [
            *({"expression": key, "alias": key["name"]} for key in keys),
            {"expression": aggregate("sum", "Sales"), "alias": "Total"},
            {"expression": aggregate("avg", "Discount"), "alias": "Average"},
        ],
        "group_by": keys,
        "sort_by": [{"expression": key, "direction": "asc"} for key in keys],
    }


def routes(token: str) -> list[Call]:
    headers = {
        "Host": "testserver",
        "Authorization": f"Bearer {token}",
        "Content-Type": "application/json",
    }
    return [
        Call("GET /healthz", "/healthz", None, headers),
        Call("GET job", "/api/jobs/job1", None, headers),
        Call("GET project list", "/api/workspaces/t1/projects", None, headers),
        Call("GET project", "/api/projects/p1/authoring", None, headers),
        Call("GET first page", "/api/versions/p1-v1/runtime?first_page=true", None, headers),
        Call("POST DuckDB query", "/api/versions/p1-v1/query", query(), headers),
    ]


def rpc(method: str, params: dict[str, Any]) -> dict[str, Any]:
    return {"jsonrpc": "2.0", "id": 1, "method": method, "params": params}


def initialize() -> dict[str, Any]:
    client = {"name": "compare", "version": "1"}
    return rpc(
        "initialize",
        {"protocolVersion": PROTOCOL, "capabilities": {}, "clientInfo": client},
    )


def tools(token: str) -> list[Call]:
    headers = {
        "Authorization": f"Bearer {token}",
        "Accept": "application/json, text/event-stream",
        "Content-Type": "application/json",
        "MCP-Protocol-Version": PROTOCOL,
    }
    calls: list[tuple[str, dict[str, Any]]] = [
        ("workspace_explorer", {"action": "projects", "workspace_id": "t1"}),
        ("inspect_project", {"project_id": "p1"}),
        ("semantic_explorer", {"action": "search", "project_id": "p1", "search": "Sales"}),
        ("versions", {"action": "list", "project_id": "p1"}),
    ]
    bodies = [("initialize", initialize()), ("tools/list", rpc("tools/list", {}))]
    bodies += [(name, rpc("tools/call", {"name": name, "arguments": args})) for name, args in calls]
    return [Call(label, "/mcp", body, headers) for label, body in bodies]


def client(port: int, call: Call, results: multiprocessing.Queue) -> None:
    connection = http.client.HTTPConnection("127.0.0.1", port, timeout=10)
    times, refused = [], 0
    end = time.perf_counter() + SECONDS
    try:
        while time.perf_counter() < end:
            start = time.perf_counter()
            status, body = call.send(connection)
            times.append(time.perf_counter() - start)
            refused += status != 200 or any(mark in body for mark in FAILED)
    except (OSError, http.client.HTTPException):
        refused += 1
    results.put((times, refused))


@dataclass
class Load:
    rate: float
    figures: str
    failed: int


def load(port: int, call: Call, clients: int) -> Load:
    results: multiprocessing.Queue = multiprocessing.Queue()
    workers = [
        multiprocessing.Process(target=client, args=(port, call, results)) for _ in range(clients)
    ]
    for worker in workers:
        worker.start()
    answers = [results.get() for _ in workers]
    for worker in workers:
        worker.join()
    times = sorted(value for values, _ in answers for value in values)
    refused = sum(count for _, count in answers)
    if not times:
        return Load(0, "no answers", max(refused, 1))
    rate = len(times) / SECONDS
    p50, p99 = statistics.median(times) * 1000, times[int(len(times) * 0.99)] * 1000
    return Load(rate, f"{rate:.0f} req/s, p50 {p50:.2f} ms, p99 {p99:.2f} ms", refused)


def opened(value: Any) -> Any:
    if isinstance(value, Number):
        return value
    if isinstance(value, dict):
        return {
            key: "<varies>" if key == "materialization_token" else opened(item)
            for key, item in value.items()
        }
    if isinstance(value, list):
        return [opened(item) for item in value]
    if isinstance(value, str) and value[:1] in ("{", "["):
        try:
            return opened(parsed(value.encode()))
        except ValueError:
            return value
    return VARYING.sub("<varies>", value) if isinstance(value, str) else value


def answer(port: int, call: Call) -> Any:
    connection = http.client.HTTPConnection("127.0.0.1", port, timeout=10)
    status, body = call.send(connection)
    connection.close()
    try:
        return {"status": status, "body": opened(parsed(body))}
    except ValueError:
        return {"status": status, "body": body.decode(errors="replace")}


def measure(ports: dict[str, int], calls: dict[str, list[Call]]) -> bool:
    passed = True
    for pair in zip(*calls.values(), strict=True):
        call = dict(zip(calls, pair, strict=True))
        answers = {name: answer(ports[name], call[name]) for name in ports}
        passed = compared(pair[0].label, answers) and passed
        for clients in (1, 8):
            loads: dict[str, list[Load]] = {name: [] for name in ports}
            for number in range(ROUNDS):
                for name in list(ports)[:: 1 if number % 2 == 0 else -1]:
                    loads[name].append(load(ports[name], call[name], clients))
            for name, values in loads.items():
                best = max(values, key=lambda one: one.rate)
                failed = sum(one.failed for one in values)
                passed = passed and failed == 0
                print(f"  {clients} clients, {name}: {best.figures}, failed {failed}", flush=True)
    return passed


def compared(label: str, answers: dict[str, Any]) -> bool:
    found = list(leaves(answers["rust"], answers["blood"]))
    spreads = [spread(one, other) for _, one, other in found]
    same = all(value is not None and value <= ROUNDING for value in spreads)
    state = "equal answers" if not found else f"{len(found)} different values"
    print(f"{label}: {state}{', rounding only' if found and same else ''}")
    for path, one, other in found[:SHOWN]:
        print(f"    {path}: rust {shown(one)}, blood {shown(other)}")
    if answers["rust"]["status"] != 200:
        print(f"    refused by rust: {shown(answers['rust'])}")
    return same


@contextmanager
def apis(source: Path) -> Generator[dict[str, Api]]:
    with ExitStack() as stack:
        yield {
            name: stack.enter_context(api(name, server, source)) for name, server in SERVERS.items()
        }


def run_http(source: Path) -> bool:
    with apis(source) as services:
        ports = {name: service.port for name, service in services.items()}
        calls = {name: routes(service.token) for name, service in services.items()}
        passed = measure(ports, calls)
        for name, service in services.items():
            print(f"{name} server peak {stop(service.process):.0f} MB", flush=True)
    return passed


def mcp_settings(service: Api) -> dict[str, str]:
    return dict(
        os.environ, DATAVIZ_MCP_SERVICE_URL=f"http://127.0.0.1:{service.port}", NO_COLOR="1"
    )


def cold_start(program: Path, service: Api) -> tuple[float, float]:
    environment = mcp_settings(service) | {"DATAVIZ_MCP_OIDC_TOKEN": service.token}
    start = time.perf_counter()
    process = subprocess.Popen(
        [program, "--service"],
        env=environment,
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.DEVNULL,
    )
    assert process.stdin and process.stdout
    process.stdin.write(json.dumps(initialize()).encode() + b"\n")
    process.stdin.flush()
    line = process.stdout.readline()
    elapsed = time.perf_counter() - start
    process.stdin.close()
    _, status, usage = os.wait4(process.pid, 0)
    process.returncode = os.waitstatus_to_exitcode(status)
    process.stdout.close()
    if "result" not in json.loads(line or b"{}") or process.returncode:
        raise SystemExit(f"{program.name}: stdio start failed, exit {process.returncode}")
    return elapsed, usage.ru_maxrss / 1024


def cold_starts(services: dict[str, Api]) -> None:
    starts: dict[str, list[tuple[float, float]]] = {name: [] for name in services}
    for _ in range(STARTS):
        for name, service in services.items():
            starts[name].append(cold_start(MCP[name], service))
    for name, values in starts.items():
        times = [elapsed * 1000 for elapsed, _ in values]
        print(
            f"{name} stdio start to first answer: median {statistics.median(times):.1f} ms, "
            f"best {min(times):.1f} ms, peak {max(peak for _, peak in values):.0f} MB",
            flush=True,
        )


def run_mcp(source: Path) -> bool:
    with apis(source) as services, tempfile.TemporaryFile() as log:
        cold_starts(services)
        ports = {name: free_port() for name in services}
        processes: dict[str, subprocess.Popen] = {}
        try:
            for name, service in services.items():
                environment = mcp_settings(service) | {
                    "DATAVIZ_MCP_HTTP_BIND": f"127.0.0.1:{ports[name]}",
                    "DATAVIZ_MCP_ALLOWED_HOSTS": "127.0.0.1",
                }
                processes[name] = subprocess.Popen(
                    [MCP[name], "--http"], env=environment, stdout=log, stderr=log
                )
                wait_for(ports[name], processes[name])
            calls = {name: tools(service.token) for name, service in services.items()}
            passed = measure(ports, calls)
        finally:
            peaks = {name: stop(process) for name, process in processes.items()}
        for name, peak in peaks.items():
            print(f"{name} MCP server peak {peak:.0f} MB", flush=True)
    return passed


def main() -> int:
    runners = {"http": run_http, "mcp": run_mcp}
    if len(sys.argv) != 2 or sys.argv[1] not in runners:
        raise SystemExit("usage: traffic.py http | mcp")
    os.umask(0o077)
    source = demos([SOURCE])[0]
    require([*SERVERS.values(), *MCP.values(), HYPERD, source])
    show_load()
    return 0 if runners[sys.argv[1]](source) else 1


if __name__ == "__main__":
    sys.exit(main())
