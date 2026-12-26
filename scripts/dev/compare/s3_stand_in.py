import email.utils
import hashlib
import secrets
import sys
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qsl, unquote, urlsplit
from xml.sax.saxutils import escape

XML = {"Content-Type": "application/xml"}
stored: dict[tuple[str, str], tuple[bytes, float]] = {}
uploads: dict[str, dict[int, bytes]] = {}
lock = threading.Lock()


def etag(data: bytes) -> str:
    return f'"{hashlib.md5(data).hexdigest()}"'


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    disable_nagle_algorithm = True

    def log_message(self, format: str, *args: object) -> None:
        return

    def target(self) -> tuple[str, str, dict[str, str]]:
        parts = urlsplit(self.path)
        bucket, _, key = unquote(parts.path).lstrip("/").partition("/")
        return bucket, key, dict(parse_qsl(parts.query, keep_blank_values=True))

    def body(self) -> bytes:
        return self.rfile.read(int(self.headers.get("Content-Length") or 0))

    def reply(self, code: int, body: bytes = b"", headers: dict[str, str] | None = None) -> None:
        self.send_response(code)
        for name, value in (headers or {}).items():
            self.send_header(name, value)
        if code != 204:
            self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        if self.command != "HEAD":
            self.wfile.write(body)

    def fail(self, code: int, name: str) -> None:
        text = f"<Error><Code>{name}</Code><Message>{name}</Message></Error>"
        self.reply(code, text.encode(), XML)

    def keep(self, bucket: str, key: str, data: bytes) -> bool:
        with lock:
            if self.headers.get("If-None-Match") == "*" and (bucket, key) in stored:
                return False
            stored[(bucket, key)] = (data, time.time())
        return True

    def do_PUT(self) -> None:
        bucket, key, query = self.target()
        data = self.body()
        if "partNumber" in query:
            with lock:
                uploads[query["uploadId"]][int(query["partNumber"])] = data
        elif not self.keep(bucket, key, data):
            return self.fail(412, "PreconditionFailed")
        self.reply(200, b"", {"ETag": etag(data)})

    def do_POST(self) -> None:
        bucket, key, query = self.target()
        self.body()
        place = f"<Bucket>{escape(bucket)}</Bucket><Key>{escape(key)}</Key>"
        if "uploads" in query:
            upload = secrets.token_hex(8)
            with lock:
                uploads[upload] = {}
            name = "InitiateMultipartUploadResult"
            text = f"<{name}>{place}<UploadId>{upload}</UploadId></{name}>"
            return self.reply(200, text.encode(), XML)
        with lock:
            parts = uploads.pop(query["uploadId"], {})
        data = b"".join(parts[number] for number in sorted(parts))
        if not self.keep(bucket, key, data):
            return self.fail(412, "PreconditionFailed")
        name = "CompleteMultipartUploadResult"
        text = f"<{name}><Location>x</Location>{place}<ETag>{escape(etag(data))}</ETag></{name}>"
        self.reply(200, text.encode(), XML)

    def do_DELETE(self) -> None:
        bucket, key, query = self.target()
        with lock:
            if "uploadId" in query:
                uploads.pop(query["uploadId"], None)
            else:
                stored.pop((bucket, key), None)
        self.reply(204)

    def do_HEAD(self) -> None:
        self.do_GET()

    def do_GET(self) -> None:
        bucket, key, query = self.target()
        if not key:
            return self.listing(bucket, query.get("prefix", ""))
        with lock:
            found = stored.get((bucket, key))
        if not found:
            return self.fail(404, "NoSuchKey")
        data, changed = found
        headers = {
            "ETag": etag(data),
            "Last-Modified": email.utils.formatdate(changed, usegmt=True),
            "Content-Type": "application/octet-stream",
            "Accept-Ranges": "bytes",
        }
        wanted = self.headers.get("Range", "")
        if not wanted.startswith("bytes="):
            return self.reply(200, data, headers)
        first, _, last = wanted[6:].partition("-")
        start = int(first) if first else max(len(data) - int(last), 0)
        end = min(int(last), len(data) - 1) if first and last else len(data) - 1
        headers["Content-Range"] = f"bytes {start}-{end}/{len(data)}"
        self.reply(206, data[start : end + 1], headers)

    def listing(self, bucket: str, prefix: str) -> None:
        with lock:
            rows = sorted(
                (key, len(data), changed)
                for (owner, key), (data, changed) in stored.items()
                if owner == bucket and key.startswith(prefix)
            )
        items = "".join(
            f"<Contents><Key>{escape(key)}</Key><LastModified>"
            f"{time.strftime('%Y-%m-%dT%H:%M:%S.000Z', time.gmtime(changed))}"
            f"</LastModified><ETag>0</ETag><Size>{size}</Size></Contents>"
            for key, size, changed in rows
        )
        text = (
            f"<ListBucketResult><Name>{escape(bucket)}</Name><Prefix>{escape(prefix)}</Prefix>"
            f"<KeyCount>{len(rows)}</KeyCount><MaxKeys>1000</MaxKeys>"
            f"<IsTruncated>false</IsTruncated>{items}</ListBucketResult>"
        )
        self.reply(200, text.encode(), XML)


if __name__ == "__main__":
    ThreadingHTTPServer(("127.0.0.1", int(sys.argv[1])), Handler).serve_forever()
