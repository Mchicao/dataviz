import os
import sys
import urllib.error
import urllib.request


def probe_host(allowed_hosts: str) -> str:
    entries = [entry.strip() for entry in allowed_hosts.split(",") if entry.strip()]
    if not entries:
        raise ValueError("DATAVIZ_ALLOWED_HOSTS must list a probe host")
    concrete = next((entry for entry in entries if not entry.startswith("*")), None)
    if concrete is not None:
        return concrete
    return f"probe{entries[0][1:]}"


def main() -> None:
    try:
        host = probe_host(os.environ.get("DATAVIZ_ALLOWED_HOSTS", ""))
    except ValueError as exc:
        sys.exit(str(exc))
    port = os.environ.get("PORT", "8000")
    request = urllib.request.Request(f"http://127.0.0.1:{port}/readyz", headers={"Host": host})
    try:
        with urllib.request.urlopen(request, timeout=2) as response:
            status = response.status
    except urllib.error.HTTPError as exc:
        sys.exit(f"/readyz returned HTTP {exc.code} with Host {host!r}")
    except OSError as exc:
        sys.exit(f"/readyz probe with Host {host!r} failed: {exc}")
    if status != 200:
        sys.exit(f"/readyz returned HTTP {status}")


main()
