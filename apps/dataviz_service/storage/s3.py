
from __future__ import annotations

from datetime import UTC, datetime
from typing import Any, BinaryIO
from urllib.parse import urlparse

import boto3
from botocore.client import BaseClient, Config
from botocore.exceptions import ClientError

from apps.dataviz_service.contracts import ResourceNotFoundError


class S3ObjectBackend:

    def __init__(
        self,
        *,
        bucket: str,
        endpoint_url: str,
        access_key_id: str,
        secret_access_key: str,
        region: str = "us-east-1",
        allow_http: bool = False,
        client: Any | None = None,
    ) -> None:
        parsed = urlparse(endpoint_url)
        allowed_schemes = {"https"} | ({"http"} if allow_http else set())
        if parsed.scheme not in allowed_schemes or not parsed.hostname:
            raise ValueError("S3 endpoint must be an explicit HTTPS URL")
        if parsed.username or parsed.password or parsed.query or parsed.fragment:
            raise ValueError("S3 endpoint must not contain credentials, query or fragment")
        if not bucket or not access_key_id or not secret_access_key:
            raise ValueError("S3 bucket and credentials are required")
        if isinstance(client, BaseClient) and (client.meta.config.retries or {}).get("total_max_attempts") != 1:
            raise ValueError("Injected S3 clients require single-attempt destructive operations")
        self._bucket = bucket
        options = dict(endpoint_url=endpoint_url, aws_access_key_id=access_key_id,
                       aws_secret_access_key=secret_access_key, region_name=region,
                       use_ssl=parsed.scheme == "https")
        config = Config(signature_version="s3v4", s3={"addressing_style": "path"})
        self._client = client or boto3.client("s3", **options, config=config)
        self._delete_client = client or boto3.client(
            "s3", **options, config=config.merge(Config(retries={"total_max_attempts": 1})))

    def put_if_absent(self, key: str, data: bytes) -> bool:
        try:
            self._delete_client.put_object(
                Bucket=self._bucket,
                Key=key,
                Body=data,
                IfNoneMatch="*",
                ChecksumAlgorithm="SHA256",
            )
            return True
        except ClientError as exc:
            if _status(exc) in {409, 412}:
                return False
            raise

    def ready(self) -> bool:
        try:
            self._client.head_bucket(Bucket=self._bucket)
            return True
        except ClientError:
            return False

    def put_stream_if_absent(self, key: str, source: BinaryIO, size: int) -> bool:
        part_size = max(8 * 1024 * 1024, (size + 9999) // 10000)
        if size < part_size:
            try:
                self._client.put_object(Bucket=self._bucket, Key=key, Body=source,
                    ContentLength=size, IfNoneMatch="*", ChecksumAlgorithm="SHA256")
                return True
            except ClientError as exc:
                if _status(exc) in {409, 412}:
                    return False
                raise
        upload = self._client.create_multipart_upload(Bucket=self._bucket, Key=key)
        upload_id = upload["UploadId"]
        completed = False
        try:
            parts = []
            remaining = size
            while remaining:
                data = source.read(min(part_size, remaining))
                if len(data) != min(part_size, remaining):
                    raise ValueError("Object size mismatch")
                number = len(parts) + 1
                response = self._client.upload_part(Bucket=self._bucket, Key=key,
                    UploadId=upload_id, PartNumber=number, Body=data)
                parts.append({"PartNumber": number, "ETag": response["ETag"]})
                remaining -= len(data)
            if source.read(1):
                raise ValueError("Object size mismatch")
            self._client.complete_multipart_upload(Bucket=self._bucket, Key=key,
                UploadId=upload_id, MultipartUpload={"Parts": parts}, IfNoneMatch="*")
            completed = True
            return True
        except ClientError as exc:
            if _status(exc) in {409, 412}:
                return False
            raise
        finally:
            if not completed:
                self._client.abort_multipart_upload(Bucket=self._bucket, Key=key, UploadId=upload_id)

    def download_to(self, key: str, destination: BinaryIO, *, max_bytes: int) -> int:
        try:
            response = self._client.get_object(Bucket=self._bucket, Key=key)
        except ClientError as exc:
            if _status(exc) == 404 or exc.response.get("Error", {}).get("Code") == "NoSuchKey":
                raise ResourceNotFoundError("object", key) from exc
            raise
        body = response["Body"]
        try:
            if response.get("ContentLength", 0) > max_bytes:
                raise ValueError("Object exceeds download budget")
            total = 0
            while chunk := body.read(min(1024 * 1024, max_bytes - total + 1)):
                total += len(chunk)
                if total > max_bytes:
                    raise ValueError("Object exceeds download budget")
                destination.write(chunk)
            return total
        finally:
            body.close()

    def get(self, key: str) -> bytes:
        try:
            response = self._client.get_object(Bucket=self._bucket, Key=key)
        except ClientError as exc:
            if _status(exc) == 404 or exc.response.get("Error", {}).get("Code") == "NoSuchKey":
                raise ResourceNotFoundError("object", key) from exc
            raise
        body = response["Body"]
        try:
            return body.read()
        finally:
            body.close()

    def delete(self, key: str) -> None:
        if not self.exists(key):
            raise ResourceNotFoundError("object", key)
        self._delete_client.delete_object(Bucket=self._bucket, Key=key)

    def exists(self, key: str) -> bool:
        try:
            self._client.head_object(Bucket=self._bucket, Key=key)
            return True
        except ClientError as exc:
            if _status(exc) == 404:
                return False
            raise

    def list(self, prefix: str) -> list[str]:
        paginator = self._client.get_paginator("list_objects_v2")
        pages = paginator.paginate(Bucket=self._bucket, Prefix=prefix)
        return sorted(item["Key"] for page in pages for item in page.get("Contents", []))

    def list_uploaded(self, prefix: str) -> dict[str, datetime]:
        now = datetime.now(UTC)
        pages = self._client.get_paginator("list_objects_v2").paginate(
            Bucket=self._bucket, Prefix=prefix)
        return {item["Key"]: item.get("LastModified", now)
                for page in pages for item in page.get("Contents", [])}


def _status(exc: ClientError) -> int:
    return int(exc.response.get("ResponseMetadata", {}).get("HTTPStatusCode", 0))
