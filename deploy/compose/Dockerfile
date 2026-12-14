FROM rust:1.100.1-slim-bookworm AS rust_workers
WORKDIR /src
COPY rust ./rust
COPY deploy/rust/build-workers.sh /usr/local/bin/build-workers
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/rust/target \
    bash /usr/local/bin/build-workers /src/rust /out

FROM python:3.14-slim-bookworm

ENV PYTHONUNBUFFERED=1 \
    PYTHONDONTWRITEBYTECODE=1 \
    PYTHONHASHSEED=random \
    PORT=8000

RUN groupadd --gid 10001 appgroup \
 && useradd --uid 10001 --gid appgroup --no-create-home --shell /usr/sbin/nologin appuser

WORKDIR /app
COPY deploy/compose/requirements.lock /tmp/requirements.lock
RUN python -m pip install --no-cache-dir --require-hashes -r /tmp/requirements.lock \
 && rm /tmp/requirements.lock

COPY --chown=10001:10001 apps /app/apps
COPY --chown=10001:10001 core /app/core
COPY --from=rust_workers /out/ /app/rust/target/release/

USER 10001:10001
EXPOSE 8000

HEALTHCHECK --interval=15s --timeout=3s --start-period=10s --retries=3 \
  CMD ["python", "-c", "import urllib.request as u; u.urlopen('http://127.0.0.1:8000/healthz', timeout=2).read()"]

CMD ["python", "-m", "apps.dataviz_service", "serve"]
