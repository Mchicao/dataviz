import json
import os
import signal
import subprocess
import sys
import tempfile
from pathlib import Path

from programs import HYPERD, ROOT, SERVERS, corpus, require
from service import database, identity, object_store, settings, sql, stop, wait_for, work

PORT = 8765
HOURS = 24
INDEX = ROOT / ".cache/lab.json"


def reports(admin: str) -> list[dict[str, str]]:
    rows = sql(
        admin,
        """SELECT coalesce(json_agg(json_build_object('name', input->>'source_name',
          'status', status, 'project', project_id, 'version', project_id || '-v1')
          ORDER BY created_at), '[]') FROM jobs""",
    )
    return json.loads(rows)


def main() -> int:
    os.umask(0o077)
    name = "rust"
    names = sys.argv[1:]
    if names and names[0] in SERVERS:
        name, *names = names
    server = SERVERS[name]
    sources = [Path(value) for value in names] or corpus()
    require([server, HYPERD, *sources])
    keys, token = identity(HOURS)
    with (
        tempfile.TemporaryDirectory(prefix="dv-lab-") as scratch,
        object_store() as store,
        database("lab", server) as (admin, url),
    ):
        work(server, admin, url, store, scratch, sources)
        INDEX.parent.mkdir(parents=True, exist_ok=True)
        INDEX.write_text(json.dumps({"token": token, "reports": reports(admin)}))
        environment = settings(url, store, scratch)
        environment |= {
            "DATAVIZ_JWKS_JSON": keys,
            "DATAVIZ_OIDC_AUDIENCES": "aud",
            "DATAVIZ_CORS_ORIGINS": "http://localhost:3000",
            "DATAVIZ_ALLOWED_HOSTS": "localhost,127.0.0.1",
        }
        process = subprocess.Popen([server, "serve", "--port", str(PORT)], env=environment)
        signal.signal(signal.SIGTERM, lambda *_: process.terminate())
        try:
            wait_for(PORT, process)
            print(f"{name} serves {len(sources)} reports on port {PORT}", flush=True)
            process.wait()
        except KeyboardInterrupt:
            return 0
        finally:
            stop(process)
            INDEX.unlink(missing_ok=True)
    return 0


if __name__ == "__main__":
    sys.exit(main())
