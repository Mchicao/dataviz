
from io import BytesIO

import pytest
from botocore.awsrequest import AWSResponse
from botocore.client import BaseClient
from botocore.exceptions import ClientError, ReadTimeoutError

from apps.dataviz_service.contracts import ResourceNotFoundError
from apps.dataviz_service.storage.s3 import S3ObjectBackend


class FakePaginator:
    def paginate(self, **kwargs):
        assert kwargs == {"Bucket": "artifacts", "Prefix": "tenant-a/"}
        return [{"Contents": [{"Key": "tenant-a/z"}, {"Key": "tenant-a/a"}]}]


class FakeClient:
    def __init__(self) -> None:
        self.put_error: ClientError | None = None
        self.get_error: ClientError | None = None
        self.put_kwargs = None

    def put_object(self, **kwargs):
        self.put_kwargs = kwargs
        if self.put_error:
            raise self.put_error

    def get_object(self, **kwargs):
        if self.get_error:
            raise self.get_error
        return {"Body": BytesIO(b"payload")}

    def head_object(self, **kwargs):
        return {}

    def head_bucket(self, **kwargs):
        return {}

    def delete_object(self, **kwargs):
        return {}

    def get_paginator(self, name: str):
        assert name == "list_objects_v2"
        return FakePaginator()


def _error(status: int, code: str) -> ClientError:
    return ClientError(
        {"ResponseMetadata": {"HTTPStatusCode": status}, "Error": {"Code": code}},
        "operation",
    )


def _backend(client: FakeClient | BaseClient) -> S3ObjectBackend:
    return S3ObjectBackend(
        bucket="artifacts",
        endpoint_url="https://objects.example.test",
        access_key_id="access",
        secret_access_key="secret",
        client=client,
    )


@pytest.mark.parametrize(("key", "method"), [
    ("tenant/blob.parquet", "DELETE"), ("tenant/dataset-gc/fence.json", "DELETE"),
    ("tenant/dataset-gc/fence.json", "PUT"),
])
def test_mutation_timeout_is_not_retried(monkeypatch, key: str, method: str) -> None:
    monkeypatch.setenv("AWS_MAX_ATTEMPTS", "3")
    backend = S3ObjectBackend(bucket="artifacts", endpoint_url="https://objects.example.test",
                             access_key_id="synthetic", secret_access_key="synthetic")
    assert backend._client.meta.config.retries["total_max_attempts"] == 3
    assert backend._delete_client.meta.config.retries["total_max_attempts"] == 1
    clients = {backend._client, getattr(backend, "_delete_client", backend._client)}
    attempts = []

    class EmptyBody:
        def stream(self, *args, **kwargs):
            return iter(())

    def transport(request, **kwargs):
        if request.method == method:
            attempts.append(request.url)
            if len(attempts) == 1:
                raise ReadTimeoutError(endpoint_url="https://objects.example.test")
        return AWSResponse(request.url, 200, {}, EmptyBody())

    for client in clients:
        monkeypatch.setattr(client._endpoint.http_session, "send", transport)
    with pytest.raises(ReadTimeoutError):
        if method == "PUT":
            backend.put_if_absent(key, b"marker")
        else:
            backend.delete(key)
    assert len(attempts) == 1


def test_injected_sdk_client_must_disable_destructive_retries(monkeypatch) -> None:
    monkeypatch.setenv("AWS_MAX_ATTEMPTS", "3")
    backend = S3ObjectBackend(bucket="artifacts", endpoint_url="https://objects.example.test",
                             access_key_id="synthetic", secret_access_key="synthetic")
    with pytest.raises(ValueError, match="single-attempt"):
        _backend(backend._client)
    assert _backend(backend._delete_client)._delete_client is backend._delete_client


def test_put_is_atomic_and_never_overwrites() -> None:
    client = FakeClient()

    assert _backend(client).put_if_absent("tenant-a/v1/ir.json", b"data") is True
    assert client.put_kwargs is not None
    assert client.put_kwargs["IfNoneMatch"] == "*"
    assert client.put_kwargs["ChecksumAlgorithm"] == "SHA256"


def test_get_closes_body_on_read_failure(monkeypatch) -> None:
    class FailedBody(BytesIO):
        def read(self, *args, **kwargs):
            raise OSError("body interrupted")

    client = FakeClient()
    body = FailedBody()
    monkeypatch.setattr(client, "get_object", lambda **kwargs: {"Body": body})
    with pytest.raises(OSError, match="body interrupted"):
        _backend(client).get("tenant-a/ir.json")
    assert body.closed


def test_precondition_failure_reports_existing_object() -> None:
    client = FakeClient()
    client.put_error = _error(412, "PreconditionFailed")

    assert _backend(client).put_if_absent("tenant-a/v1/ir.json", b"data") is False


def test_missing_object_maps_to_sanitized_not_found() -> None:
    client = FakeClient()
    client.get_error = _error(404, "NoSuchKey")

    with pytest.raises(ResourceNotFoundError):
        _backend(client).get("tenant-a/v1/missing.json")


def test_list_is_paginated_and_sorted() -> None:
    assert _backend(FakeClient()).list("tenant-a/") == ["tenant-a/a", "tenant-a/z"]


@pytest.mark.parametrize(
    "endpoint",
    ["http://public.example", "file:///etc/passwd", "https://user:pass@example.test", "x"],
)
def test_endpoint_validation_fails_closed(endpoint: str) -> None:
    with pytest.raises(ValueError):
        S3ObjectBackend(
            bucket="artifacts",
            endpoint_url=endpoint,
            access_key_id="access",
            secret_access_key="secret",
            client=FakeClient(),
        )
