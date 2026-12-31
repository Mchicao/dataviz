from __future__ import annotations

import json
import os
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
from collections.abc import Callable, Generator
from contextlib import contextmanager
from email.message import Message
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Any

import pytest

from scripts.deploy import g2a_bootstrap_logto as bootstrap
from scripts.deploy import g2a_provision_logto as logto
from tests.operations.test_g2a_provision_logto import AUTH, BASE, ENV, PROVIDERS, Logto, Response

ROOT = Path(__file__).resolve().parents[2]
KEYS = {"keys": [{"kty": "RSA", "kid": "test"}]}


@pytest.fixture(autouse=True)
def private_locks(tmp_path_factory: pytest.TempPathFactory, monkeypatch: pytest.MonkeyPatch) -> str:
    folder = str(tmp_path_factory.mktemp("locks"))
    monkeypatch.setattr(tempfile, "tempdir", folder)
    return folder


class Interfering(Logto):
    def __init__(self, act: Callable[[Interfering, str, str], None]):
        super().__init__()
        self.act = act

    def __call__(self, request: urllib.request.Request, *, timeout: float) -> Response:
        response = super().__call__(request, timeout=timeout)
        path = request.full_url.removeprefix(BASE + "/api").split("?")[0]
        self.act(self, request.get_method(), path)
        return response


def provision_fails(
    api: Logto, capsys: pytest.CaptureFixture[str], env: dict[str, str]
) -> tuple[str, dict[str, Any]]:
    assert logto.main(["--allow-http"], opener=api, env=env) == 1
    out, err = capsys.readouterr()
    assert not out and "private-" not in err
    message, _, report = err.partition("\n")
    return message, json.loads(report) if report else {}


def add_domain(api: Logto, organization: str) -> str:
    variables = api.objects[AUTH]["environmentVariables"]
    policy = json.loads(variables["DATAVIZ_POLICY"])
    policy["domains"][organization] = organization + ".example"
    updated = json.dumps(policy, sort_keys=True)
    api.objects[AUTH] = {
        **api.objects[AUTH],
        "environmentVariables": {"DATAVIZ_POLICY": updated},
    }
    return updated


def test_a_claims_policy_changed_meanwhile_is_not_replaced(
    capsys: pytest.CaptureFixture[str],
) -> None:
    changed: list[str] = []

    def act(api: Interfering, method: str, path: str) -> None:
        if api.lock() and method == "GET" and path == "/applications" and armed and not changed:
            changed.append(add_domain(api, "other"))

    armed = False
    api = Interfering(act)
    assert logto.main(["--allow-http"], opener=api, env=ENV) == 0
    capsys.readouterr()
    api.writes.clear()
    armed = True
    message, _ = provision_fails(api, capsys, PROVIDERS)
    assert "Another operation changed DataVIZ organization claims" in message
    assert ("PUT", AUTH) not in api.writes
    assert api.objects[AUTH]["environmentVariables"]["DATAVIZ_POLICY"] == changed[0]

    assert logto.main(["--allow-http"], opener=api, env=PROVIDERS) == 0
    capsys.readouterr()
    stored = json.loads(api.objects[AUTH]["environmentVariables"]["DATAVIZ_POLICY"])
    assert stored["domains"] == {"other": "other.example", "org1": "example.org"}


@pytest.mark.parametrize("trigger", [("PUT", AUTH), ("PATCH", "/sign-in-exp")])
def test_claims_overwritten_after_the_update_are_reported(
    trigger: tuple[str, str], capsys: pytest.CaptureFixture[str]
) -> None:
    def act(api: Interfering, method: str, path: str) -> None:
        if (method, path) == trigger:
            add_domain(api, "other")

    message, report = provision_fails(Interfering(act), capsys, PROVIDERS)
    assert "Could not confirm DataVIZ organization claims" in message
    assert report["partial"] is True
    assert f"PUT {AUTH} (DataVIZ organization claims)" in report["applied"]


def test_role_permissions_changed_meanwhile_are_not_replaced(
    capsys: pytest.CaptureFixture[str],
) -> None:
    listed = 0

    def act(api: Interfering, method: str, path: str) -> None:
        nonlocal listed
        if armed and api.lock() and method == "GET" and path == "/organization-roles":
            listed += 1
            if listed == 1:
                api.objects[path][1]["resourceScopes"] = [{"id": "other"}]

    armed = False
    api = Interfering(act)
    assert logto.main(["--allow-http"], opener=api, env=ENV) == 0
    capsys.readouterr()
    api.objects["/organization-roles"][1]["resourceScopes"] = []
    api.writes.clear()
    armed = True
    message, _ = provision_fails(api, capsys, ENV)
    assert "Another operation changed editor" in message
    assert not api.writes
    assert api.objects["/organization-roles"][1]["resourceScopes"] == [{"id": "other"}]


def test_a_server_with_etags_receives_a_conditional_update(
    capsys: pytest.CaptureFixture[str],
) -> None:
    conditions: list[str | None] = []

    class Tagged(Logto):
        def __call__(self, request: urllib.request.Request, *, timeout: float) -> Response:
            if request.get_method() == "PUT" and request.full_url.endswith(AUTH):
                conditions.append(request.get_header("If-match"))
                raise urllib.error.HTTPError(request.full_url, 412, "", Message(), None)
            response = super().__call__(request, timeout=timeout)
            if request.full_url.endswith(AUTH):
                headers = Message()
                headers["ETag"] = '"v1"'
                setattr(response, "headers", headers)
            return response

    api = Tagged()
    api.objects[AUTH] = {"environmentVariables": {"DATAVIZ_POLICY": '{"domains":{}}'}}
    message, report = provision_fails(api, capsys, ENV)
    assert conditions == ['"v1"']
    assert "another operation changed it" in message
    assert report["applied"][-1].startswith("unconfirmed: PUT")


def test_a_failed_request_reports_what_was_applied_and_a_new_run_finishes(
    capsys: pytest.CaptureFixture[str],
) -> None:
    def act(api: Interfering, method: str, path: str) -> None:
        if broken and (method, path) == ("POST", "/connectors"):
            raise OSError("private-detail")

    broken = True
    api = Interfering(act)
    message, report = provision_fails(api, capsys, PROVIDERS)
    assert "POST /connectors failed" in message
    assert report["applied"][0] == "POST /applications (DataVIZ SPA)"
    assert report["applied"][-1] == "unconfirmed: POST /connectors (google)"
    lock = api.lock()
    assert lock is not None and f"--recover-lock {lock['id']}" in message
    broken = False
    recovery = ["--allow-http", "--recover-lock", lock["id"]]
    assert logto.main(recovery, opener=api, env=PROVIDERS) == 0
    assert api.lock() is None
    changes = json.loads(capsys.readouterr().out)["changes"]
    assert "POST /applications (DataVIZ SPA)" not in changes
    assert "POST /connectors (google)" not in changes


def test_provisioning_waits_for_another_process_but_a_dry_run_does_not(
    capsys: pytest.CaptureFixture[str], monkeypatch: pytest.MonkeyPatch, private_locks: str
) -> None:
    script = (
        "import sys, tempfile\n"
        "tempfile.tempdir = sys.argv[1]\n"
        "from scripts.deploy.g2a_bootstrap_logto import exclusive_run\n"
        "with exclusive_run('provision'):\n"
        "    print('held', flush=True)\n"
        "    sys.stdin.read()\n"
    )
    monkeypatch.setattr(bootstrap, "LOCK_TIMEOUT_SECONDS", 0.2)
    with subprocess.Popen(
        [sys.executable, "-c", script, private_locks],
        cwd=ROOT,
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        text=True,
    ) as holder:
        assert holder.stdout is not None
        assert holder.stdout.readline().strip() == "held"
        api = Logto()
        message, _ = provision_fails(api, capsys, ENV)
        assert "another run is still in progress" in message
        assert not api.reads and not api.writes
        assert logto.main(["--allow-http", "--dry-run"], opener=api, env=ENV) == 0
        holder.communicate("")
    assert logto.main(["--allow-http"], opener=api, env=ENV) == 0
    capsys.readouterr()


class Hosted(Logto):
    def __init__(self) -> None:
        super().__init__()
        self.mutex = threading.Lock()
        self.on_policy: Callable[[urllib.request.Request], bool] = lambda request: True

    def __call__(self, request: urllib.request.Request, *, timeout: float) -> Response:
        path = urllib.parse.urlsplit(request.full_url).path.removeprefix("/api")
        with self.mutex:
            if "/jit/" in path:
                rows = self.objects.setdefault(path, [])
                if request.get_method() == "GET":
                    return Response(200, rows)
                assert isinstance(request.data, bytes)
                [values] = json.loads(request.data).values()
                rows.extend({"id": value} for value in values)
                return Response(201)
            return super().__call__(request, timeout=timeout)


@contextmanager
def served(api: Hosted) -> Generator[str, None, None]:
    class Handler(BaseHTTPRequestHandler):
        def handle_request(self) -> None:
            size = int(self.headers.get("Content-Length", 0))
            request = urllib.request.Request(
                BASE + self.path,
                data=self.rfile.read(size) if size else None,
                headers={"Authorization": self.headers["Authorization"]},
                method=self.command,
            )
            policy = self.path == "/api" + AUTH
            if policy and self.command == "PUT" and not api.on_policy(request):
                self.close_connection = True
                return
            response = api(request, timeout=10)
            if policy and self.command == "GET":
                time.sleep(0.1)
            body = response.read()
            self.send_response(response.status)
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        do_GET = do_POST = do_PUT = do_PATCH = do_DELETE = handle_request

        def log_message(self, format: str, *args: object) -> None:
            return

    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    thread = threading.Thread(target=server.serve_forever)
    thread.start()
    try:
        yield f"http://127.0.0.1:{server.server_port}"
    finally:
        server.shutdown()
        thread.join()
        server.server_close()


def enterprise_env(organization: str) -> dict[str, str]:
    env = {key: value for key, value in PROVIDERS.items() if "_SSO_" in key or "_M2M_" in key}
    return {
        **env,
        "LOGTO_SSO_ORGANIZATION_ID": organization,
        "LOGTO_SSO_DOMAIN": organization + ".example",
    }


def computer(endpoint: str, organization: str, folder: Path) -> subprocess.Popen[str]:
    folder.mkdir()
    inherited = {k: v for k, v in os.environ.items() if not k.startswith("LOGTO_")}
    temporary = dict.fromkeys(("TMPDIR", "TEMP", "TMP"), str(folder))
    return subprocess.Popen(
        [
            sys.executable,
            "-m",
            "scripts.deploy.g2a_provision_logto",
            "--allow-http",
            "--endpoint",
            endpoint,
        ],
        cwd=ROOT,
        env={**inherited, **temporary, **enterprise_env(organization)},
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )


def stored_domains(api: Logto) -> dict[str, str]:
    return json.loads(api.objects[AUTH]["environmentVariables"]["DATAVIZ_POLICY"])["domains"]


def test_computers_without_a_shared_disk_do_not_lose_policy_updates(tmp_path: Path) -> None:
    api = Hosted()
    names = ["org1", "org2", "org3"]
    with served(api) as endpoint:
        runs = [computer(endpoint, name, tmp_path / name) for name in names]
        results = [(*run.communicate(timeout=60), run.returncode) for run in runs]
    assert [code for *_, code in results] == [0] * len(names), results
    assert stored_domains(api) == {name: name + ".example" for name in names}
    assert [app["name"] for app in api.objects["/applications"]] == ["DataVIZ SPA"]
    assert api.lock() is None and api.locks == len(names)


def test_a_killed_run_keeps_the_lock_until_its_late_update_is_settled(
    tmp_path: Path, capsys: pytest.CaptureFixture[str], monkeypatch: pytest.MonkeyPatch
) -> None:
    api = Hosted()
    late: list[urllib.request.Request] = []
    runs: list[subprocess.Popen[str]] = []
    started = threading.Event()

    def kill(request: urllib.request.Request) -> bool:
        assert started.wait(10)
        late.append(request)
        runs[0].kill()
        return False

    api.on_policy = kill
    with served(api) as endpoint:
        runs.append(computer(endpoint, "org1", tmp_path / "first"))
        started.set()
        runs[0].communicate(timeout=60)
    assert late and runs[0].returncode != 0
    lock = api.lock()
    assert lock is not None

    monkeypatch.setattr(bootstrap, "LOCK_TIMEOUT_SECONDS", 0)
    second = enterprise_env("org2")
    before = list(api.writes)
    assert logto.main(["--allow-http"], opener=api, env=second) == 1
    assert f"--recover-lock {lock['id']}" in capsys.readouterr().err
    assert logto.main(["--allow-http", "--recover-lock", "other"], opener=api, env=second) == 1
    assert api.writes == before and api.lock() == lock

    api(late[0], timeout=10)
    recovery = ["--allow-http", "--recover-lock", lock["id"]]
    assert logto.main(recovery, opener=api, env=second) == 0
    assert stored_domains(api) == {"org1": "org1.example", "org2": "org2.example"}
    assert api.lock() is None


def test_a_timed_out_policy_update_keeps_the_lock(capsys: pytest.CaptureFixture[str]) -> None:
    def act(api: Interfering, method: str, path: str) -> None:
        if (method, path) == ("PUT", AUTH):
            raise TimeoutError

    api = Interfering(act)
    message, report = provision_fails(api, capsys, ENV)
    lock = api.lock()
    assert lock is not None and lock["id"] in message
    assert report["applied"][-1].startswith("unconfirmed: PUT")


@pytest.mark.parametrize("status", [500, None])
def test_an_ambiguous_lock_request_is_settled_by_reading_the_owner(
    status: int | None, capsys: pytest.CaptureFixture[str], monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setattr(logto, "LOCK_POLL_SECONDS", 0)
    interrupted: list[bool] = []

    class Ambiguous(Logto):
        def __call__(self, request: urllib.request.Request, *, timeout: float) -> Response:
            taking = isinstance(request.data, bytes) and b"locks.dataviz" in request.data
            if taking and not interrupted:
                interrupted.append(True)
                if status:
                    return Response(status)
                super().__call__(request, timeout=timeout)
                raise TimeoutError
            return super().__call__(request, timeout=timeout)

    api = Ambiguous()
    assert logto.main(["--allow-http"], opener=api, env=ENV) == 0
    capsys.readouterr()
    assert interrupted and api.locks == 1 and api.lock() is None


def test_a_lock_removed_during_the_run_stops_the_policy_update(
    capsys: pytest.CaptureFixture[str],
) -> None:
    def act(api: Interfering, method: str, path: str) -> None:
        lock = api.lock()
        if lock and method == "POST" and path == "/applications":
            api.objects["/resources"].remove(lock)

    api = Interfering(act)
    message, _ = provision_fails(api, capsys, ENV)
    assert "lock was lost" in message and ("PUT", AUTH) not in api.writes


def test_an_installed_policy_is_upgraded_once_and_unknown_formats_are_refused(
    capsys: pytest.CaptureFixture[str],
) -> None:
    api = Logto()
    assert logto.main(["--allow-http"], opener=api, env=ENV) == 0
    variables = api.objects[AUTH]["environmentVariables"]
    del variables["DATAVIZ_POLICY_FORMAT"]
    api.writes.clear()
    assert logto.main(["--allow-http"], opener=api, env=ENV) == 0
    assert api.writes == [("PUT", AUTH)]
    taken = api.locks
    assert logto.main(["--allow-http"], opener=api, env=ENV) == 0
    assert api.writes == [("PUT", AUTH)] and api.locks == taken
    capsys.readouterr()
    api.objects[AUTH]["environmentVariables"]["DATAVIZ_POLICY_FORMAT"] = "3"
    message, _ = provision_fails(api, capsys, PROVIDERS)
    assert "Refusing to replace" in message


def test_the_dataviz_tenant_is_reported_as_a_manual_step(
    capsys: pytest.CaptureFixture[str],
) -> None:
    assert logto.main(["--allow-http"], opener=Logto(), env=ENV) == 0
    assert "tenantProvisioning" not in json.loads(capsys.readouterr().out)
    for extra in ([], ["--dry-run"]):
        args = ["--allow-http", "--organization-name", "Example", *extra]
        assert logto.main(args, opener=Logto(), env=ENV) == 0
        assert json.loads(capsys.readouterr().out)["tenantProvisioning"] == "manual"


def boot(output: Path, spa: Path | None, *extra: str) -> int:
    args = ["--issuer", BASE + "/oidc", "--allow-http", "--output", str(output), *extra]
    if spa is not None:
        args += ["--client-id", "spa", "--audience", "http://localhost:8780/api"]
        args += ["--spa-config-output", str(spa)]
    return bootstrap.main(args, opener=lambda request, *, timeout: Response(200, KEYS))


def stop_before(monkeypatch: pytest.MonkeyPatch, target: Path, error: BaseException) -> None:
    original = os.replace

    def replace(source: Path, destination: Path) -> None:
        if Path(destination) == target:
            raise error
        original(source, destination)

    monkeypatch.setattr(os, "replace", replace)


def consumed(output: Path) -> tuple[str, str]:
    values = dict(line.split("=", 1) for line in output.read_text(encoding="utf-8").splitlines())
    issuer = next(iter(json.loads(values["DATAVIZ_JWKS_JSON"])))
    snippet = Path(values["DATAVIZ_WEB_AUTH_FILE"]).read_text(encoding="utf-8")
    config = json.loads(snippet.removeprefix("window.__DATAVIZ_CONFIG__ = ").removesuffix(";\n"))
    return issuer, config["auth"]["issuer"]


@pytest.mark.parametrize("step", ["version", "env", "requested"])
def test_a_crash_at_any_step_leaves_a_matching_pair(
    step: str,
    tmp_path: Path,
    capsys: pytest.CaptureFixture[str],
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    output, spa = tmp_path / "service.env", tmp_path / "auth.js"
    output.write_text("PASSWORD=private-password\n", encoding="utf-8")
    old, new = BASE + "/oidc", "http://127.0.0.1:8781/oidc"
    assert boot(output, spa) == 0
    assert consumed(output) == (old, old)
    original = os.replace

    def replace(source: Path, destination: Path) -> None:
        name = Path(destination).name
        current = {"service.env": "env", "auth.js": "requested"}.get(name, "version")
        if current == step:
            raise KeyboardInterrupt
        original(source, destination)

    with monkeypatch.context() as patched:
        patched.setattr(os, "replace", replace)
        with pytest.raises(KeyboardInterrupt):
            boot(output, spa, "--issuer", new)
    expected = new if step == "requested" else old
    assert consumed(output) == (expected, expected)
    assert boot(output, spa, "--issuer", new, "--check") == bootstrap.EXIT_DRIFT
    assert boot(output, spa, "--issuer", new) == 0
    assert consumed(output) == (new, new)
    assert boot(output, spa, "--issuer", new, "--check") == 0
    assert "PASSWORD=private-password" in output.read_text(encoding="utf-8")
    assert not list(tmp_path.glob("*.tmp")) and "private-" not in capsys.readouterr().out


def test_a_reader_never_sees_a_mixed_pair(tmp_path: Path) -> None:
    output, spa = tmp_path / "service.env", tmp_path / "auth.js"
    issuers = (BASE + "/oidc", "http://127.0.0.1:8781/oidc")
    assert boot(output, spa) == 0
    failures: list[object] = []
    pairs: set[tuple[str, str]] = set()
    done = threading.Event()

    def read() -> None:
        while not done.is_set():
            try:
                pairs.add(consumed(output))
            except PermissionError:
                continue
            except Exception as error:
                failures.append(error)
                return

    reader = threading.Thread(target=read)
    reader.start()
    try:
        for issuer in issuers * 10:
            for _ in range(50):
                if boot(output, spa, "--issuer", issuer) == 0:
                    break
            else:
                pytest.fail("could not publish")
    finally:
        done.set()
        reader.join()
    assert not failures
    assert pairs and all(keys == web for keys, web in pairs)


def test_an_interrupted_run_of_the_previous_release_is_recovered(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    output, spa = tmp_path / "service.env", tmp_path / "auth.js"
    assert boot(output, None) == 0
    marker = tmp_path / "service.env.logto-incomplete"
    marker.write_text(f"{spa.resolve()}\n", encoding="utf-8")
    assert boot(output, None, "--check") == bootstrap.EXIT_DRIFT
    assert boot(output, None) == 1
    assert str(spa.resolve()) in capsys.readouterr().err
    assert boot(output, spa) == 0
    assert json.loads(capsys.readouterr().out)["interrupted_run"] == "recovered"
    assert not marker.exists()


def test_pairs_that_cannot_be_selected_together_are_refused(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    assert boot(tmp_path / "keys.json", tmp_path / "auth.js") == 1
    assert "cannot be published together" in capsys.readouterr().err
    assert boot(tmp_path / "service.env", tmp_path / "a$b" / "auth.js") == 1
    assert "Compose cannot read" in capsys.readouterr().err
    assert not list(tmp_path.iterdir())


def test_a_failed_env_file_reports_the_written_copy(
    tmp_path: Path, capsys: pytest.CaptureFixture[str], monkeypatch: pytest.MonkeyPatch
) -> None:
    output, spa = tmp_path / "service.env", tmp_path / "auth.js"
    output.write_text("PASSWORD=private-password\n", encoding="utf-8")
    with monkeypatch.context() as patched:
        stop_before(patched, output, OSError("disk full"))
        assert boot(output, spa) == 1
    out, err = capsys.readouterr()
    assert not out and "private-" not in err and "disk full" in err
    [version] = tmp_path.glob("auth.*.js")
    assert f"Files written by this run: {version}." in err
    assert output.read_text(encoding="utf-8") == "PASSWORD=private-password\n"
    assert boot(output, spa) == 0


def test_an_unusable_second_file_stops_the_run_before_the_first_one(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    output, spa = tmp_path / "service.env", tmp_path / "auth.js"
    spa.write_bytes(b"\xff\xfe")
    assert boot(output, spa) == 1
    assert "not valid UTF-8" in capsys.readouterr().err
    assert {path.name for path in tmp_path.iterdir()} == {"auth.js"}


def test_an_edit_made_during_the_run_and_abandoned_copies(
    tmp_path: Path, capsys: pytest.CaptureFixture[str], monkeypatch: pytest.MonkeyPatch
) -> None:
    output = tmp_path / "service.env"
    output.write_text("PASSWORD=old\n", encoding="utf-8")
    (tmp_path / f".service.env.{'0' * 16}.tmp").write_text("private-copy", encoding="utf-8")
    kept = tmp_path / ".service.env.backup.tmp"
    kept.write_text("kept", encoding="utf-8")
    original = os.fsync

    def edit(descriptor: int) -> None:
        original(descriptor)
        output.write_text("PASSWORD=edited\n", encoding="utf-8")

    with monkeypatch.context() as patched:
        patched.setattr(os, "fsync", edit)
        assert boot(output, None) == 1
    assert "changed during this run" in capsys.readouterr().err
    assert output.read_text(encoding="utf-8") == "PASSWORD=edited\n"
    assert {path.name for path in tmp_path.iterdir()} == {"service.env", kept.name}
    assert boot(output, None) == 0
    assert output.read_text(encoding="utf-8").startswith("PASSWORD=edited\n")
