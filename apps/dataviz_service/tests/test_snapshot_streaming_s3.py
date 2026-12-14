from __future__ import annotations

import io

import pytest
from botocore.exceptions import ClientError

from apps.dataviz_service.storage.s3 import S3ObjectBackend


class BoundedSource(io.BytesIO):
    def read(self, size=-1):
        assert 0 <= size <= 8 * 1024 * 1024, "Unbounded object read"
        return super().read(size)


class LocalS3:
    def __init__(self):
        self.parts = []
        self.objects = {}
        self.abort_count = 0
        self.fail_part = False
        self.body = None

    def put_object(self, **kwargs):
        assert kwargs["IfNoneMatch"] == "*"
        if kwargs["Key"] in self.objects:
            raise ClientError({"ResponseMetadata": {"HTTPStatusCode": 412}}, "PutObject")
        source = kwargs["Body"]
        chunks = []
        while chunk := source.read(1024 * 1024):
            chunks.append(chunk)
        self.objects[kwargs["Key"]] = b"".join(chunks)

    def create_multipart_upload(self, **kwargs):
        self.parts = []
        return {"UploadId": "synthetic"}

    def upload_part(self, **kwargs):
        if self.fail_part:
            raise OSError("synthetic part failure")
        self.parts.append(kwargs["Body"])
        return {"ETag": f"part-{kwargs['PartNumber']}"}

    def complete_multipart_upload(self, **kwargs):
        assert kwargs["IfNoneMatch"] == "*"
        assert len(kwargs["MultipartUpload"]["Parts"]) == len(self.parts)
        if kwargs["Key"] in self.objects:
            raise ClientError({"ResponseMetadata": {"HTTPStatusCode": 412}}, "CompleteMultipartUpload")
        self.objects[kwargs["Key"]] = b"".join(self.parts)

    def abort_multipart_upload(self, **kwargs):
        self.abort_count += 1

    def get_object(self, **kwargs):
        data = self.objects[kwargs["Key"]]
        self.body = BoundedSource(data)
        return {"Body": self.body, "ContentLength": len(data)}


def backend(client):
    return S3ObjectBackend(bucket="synthetic", endpoint_url="https://s3.invalid",
        access_key_id="synthetic", secret_access_key="synthetic", client=client)


@pytest.mark.parametrize("size", [17, 9 * 1024 * 1024])
def test_streaming_conditional_upload_download_and_dedup(size):
    client = LocalS3()
    store = backend(client)
    data = b"a" * size
    assert store.put_stream_if_absent("dataset", BoundedSource(data), size)
    assert not store.put_stream_if_absent("dataset", BoundedSource(b"b" * size), size)
    target = io.BytesIO()
    assert store.download_to("dataset", target, max_bytes=size) == size
    assert target.getvalue() == data
    assert client.body.closed
    with pytest.raises(ValueError, match="budget"):
        store.download_to("dataset", io.BytesIO(), max_bytes=size - 1)
    assert client.body.closed


def test_multipart_failure_aborts_without_visible_object():
    client = LocalS3()
    client.fail_part = True
    store = backend(client)
    size = 9 * 1024 * 1024
    with pytest.raises(OSError, match="part failure"):
        store.put_stream_if_absent("dataset", BoundedSource(b"a" * size), size)
    assert not client.objects and client.abort_count == 1


def test_multipart_short_source_aborts_without_visible_object():
    client = LocalS3()
    store = backend(client)
    with pytest.raises(ValueError, match="size mismatch"):
        store.put_stream_if_absent("dataset", BoundedSource(b"a"), 9 * 1024 * 1024)
    assert not client.objects and client.abort_count == 1


def test_download_budget_enforced_when_content_length_is_wrong():
    class WrongLengthS3(LocalS3):
        def get_object(self, **kwargs):
            response = super().get_object(**kwargs)
            response["ContentLength"] = 1
            return response

    client = WrongLengthS3()
    client.objects["dataset"] = b"a" * 100
    store = backend(client)
    with pytest.raises(ValueError, match="budget"):
        store.download_to("dataset", io.BytesIO(), max_bytes=10)
    assert client.body.closed
