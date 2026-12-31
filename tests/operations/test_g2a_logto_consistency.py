from __future__ import annotations

import json
import os
import subprocess
import sys
import tempfile
import urllib.error
import urllib.request
from collections.abc import Callable
from email.message import Message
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
        if armed and method == "GET" and path == "/applications" and not changed:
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
        if armed and method == "GET" and path == "/organization-roles":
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
    broken = False
    assert logto.main(["--allow-http"], opener=api, env=PROVIDERS) == 0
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


def test_an_interrupted_bootstrap_is_detected_and_recovered(
    tmp_path: Path, capsys: pytest.CaptureFixture[str], monkeypatch: pytest.MonkeyPatch
) -> None:
    output, spa = tmp_path / "service.env", tmp_path / "auth.js"
    output.write_text("PASSWORD=private-password\n", encoding="utf-8")
    with monkeypatch.context() as patched:
        stop_before(patched, spa, KeyboardInterrupt())
        with pytest.raises(KeyboardInterrupt):
            boot(output, spa)
    assert "DATAVIZ_JWKS_JSON=" in output.read_text(encoding="utf-8") and not spa.exists()
    marker = tmp_path / "service.env.logto-incomplete"
    assert marker.read_text(encoding="utf-8") == f"{spa.resolve()}\n"

    before = {path: path.read_bytes() for path in tmp_path.iterdir()}
    assert boot(output, spa, "--check") == bootstrap.EXIT_DRIFT
    assert boot(output, None, "--check") == bootstrap.EXIT_DRIFT
    assert boot(output, spa, "--dry-run") == 0
    assert '"interrupted_run": "detected"' in capsys.readouterr().out
    assert boot(output, None) == 1
    assert str(spa.resolve()) in capsys.readouterr().err
    assert {path: path.read_bytes() for path in tmp_path.iterdir()} == before

    assert boot(output, spa) == 0
    assert json.loads(capsys.readouterr().out)["interrupted_run"] == "recovered"
    assert {path.name for path in tmp_path.iterdir()} == {"service.env", "auth.js"}
    assert "PASSWORD=private-password" in output.read_text(encoding="utf-8")
    assert boot(output, spa, "--check") == 0
    assert json.loads(capsys.readouterr().out)["interrupted_run"] == "none"


def test_a_failed_second_file_reports_the_first_one(
    tmp_path: Path, capsys: pytest.CaptureFixture[str], monkeypatch: pytest.MonkeyPatch
) -> None:
    output, spa = tmp_path / "service.env", tmp_path / "auth.js"
    output.write_text("PASSWORD=private-password\n", encoding="utf-8")
    with monkeypatch.context() as patched:
        stop_before(patched, spa, OSError("disk full"))
        assert boot(output, spa) == 1
    out, err = capsys.readouterr()
    assert not out and "private-" not in err
    assert f"Files written by this run: {output}." in err and "disk full" in err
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
