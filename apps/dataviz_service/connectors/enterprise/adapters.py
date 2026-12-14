
from __future__ import annotations

import json
import math
import re
from collections.abc import Callable, Mapping
from dataclasses import replace
from datetime import datetime
from urllib.parse import quote, urlsplit

from apps.dataviz_service.rust_ops_engine import dispatch, result_as
from core.contracts.connector import PaginationKind, PaginationSupport

from .sdk import (
    EnterpriseConnector,
    HttpRequest,
    JsonObject,
    as_object,
    object_list,
    text,
)


def resource_id(value: str) -> str:
    return dispatch(
        "resource_id", lambda: {"value": value}, lambda: _resource_id(value),
        lambda result: result_as(result, str),
    )


def _resource_id(value: str) -> str:
    if not re.fullmatch(r"[A-Za-z0-9_,.-]{1,256}", value) or value in (".", ".."):
        raise ValueError("invalid scoped resource identifier")
    return quote(value, safe="")


def rich_text(value: object, depth: int = 0) -> str:
    return dispatch(
        "rich_text", lambda: {"value": value, "depth": depth}, lambda: _rich_text(value, depth),
        lambda result: result_as(result, str),
    )


def _rich_text(value: object, depth: int = 0) -> str:
    if depth > 12:
        return ""
    if isinstance(value, str):
        return value
    if isinstance(value, list):
        return " ".join(filter(None, (_rich_text(item, depth + 1) for item in value)))
    if isinstance(value, dict):
        for key in ("plain_text", "text", "content", "rich_text"):
            if key in value:
                return _rich_text(value[key], depth + 1)
    return ""


def _normalize_record(
    connector: EnterpriseConnector, item: JsonObject, observed: datetime,
    oracle: Callable[[], list],
):
    record_id, kind, title, content, url, updated = dispatch(
        "normalize_record",
        lambda: {
            "kind": connector.connector_id, "scope": connector.binding.scope,
            "base": connector.base_url, "item": item,
        },
        oracle,
        lambda value: result_as(value, list),
    )
    return connector.evidence(record_id, kind, title, content, url, observed, updated)


class JiraConnector(EnterpriseConnector):
    connector_id = "jira"
    description = "Jira Cloud project issues, status and issue links; no changelog or remote ACL sync"
    pagination_kind = PaginationKind.TOKEN

    def page_request(self, cursor: str | None, size: int, headers: Mapping[str, str]) -> HttpRequest:
        if not re.fullmatch(r"[A-Z][A-Z0-9_]{0,49}", self.binding.scope):
            raise ValueError("Jira scope must be an explicit project key")
        body: JsonObject = {
            "jql": f'project = "{self.binding.scope}" ORDER BY key ASC',
            "maxResults": size,
            "fields": ["summary", "description", "status", "updated", "project", "issuelinks"],
        }
        if cursor:
            body["nextPageToken"] = cursor
        return HttpRequest("POST", self.base_url + "/rest/api/3/search/jql", headers, body)

    def parse_page(self, payload: object) -> tuple[list[JsonObject], str | None]:
        data = as_object(payload)
        cursor = text(data.get("nextPageToken")) or None
        if data.get("isLast") is False and cursor is None:
            raise ValueError("incomplete Jira page without continuation")
        return object_list(data["issues"]), cursor

    def normalize(self, item: JsonObject, observed: datetime):
        return _normalize_record(self, item, observed, lambda: self._record(item))

    def _record(self, item: JsonObject) -> list:
        fields = as_object(item["fields"])
        project = as_object(fields["project"])
        if project.get("key") != self.binding.scope:
            raise ValueError("Jira returned an issue outside the authorized project")
        key = text(item["key"])
        summary = text(fields.get("summary"))
        status = text(as_object(fields.get("status", {})).get("name"))
        links = []
        for link in object_list(fields.get("issuelinks", [])):
            for direction in ("inwardIssue", "outwardIssue"):
                if direction in link:
                    links.append(text(as_object(link[direction]).get("key")))
        return [
            key, "document", summary,
            "\n".join([summary, f"status: {status}", _rich_text(fields.get("description")),
                       "related issues: " + ", ".join(links)]),
            self.base_url + "/browse/" + _resource_id(key), text(fields.get("updated")) or None,
        ]


class DynatraceConnector(EnterpriseConnector):
    connector_id = "dynatrace"
    description = "Dynatrace Classic Problems API v2; no Grail/DQL, metrics, or remote ACL sync"
    pagination_kind = PaginationKind.CURSOR

    def auth_headers(self, secrets: Mapping[str, str]) -> dict[str, str]:
        headers = super().auth_headers(secrets)
        return {"Authorization": headers["Authorization"].replace("Bearer ", "Api-Token ", 1)}

    def page_request(self, cursor: str | None, size: int, headers: Mapping[str, str]) -> HttpRequest:
        if not re.fullmatch(r"[A-Za-z0-9_.-]{1,64}", self.binding.scope):
            raise ValueError("Dynatrace scope must be an explicit management-zone ID")
        params: JsonObject = {"nextPageKey": cursor} if cursor else {
            "pageSize": size, "from": "now-2h", "to": "now",
            "problemSelector": f'managementZoneIds("{self.binding.scope}")',
        }
        return self.get("/api/v2/problems", params, headers)

    def parse_page(self, payload: object) -> tuple[list[JsonObject], str | None]:
        data = as_object(payload)
        return object_list(data["problems"]), text(data.get("nextPageKey")) or None

    def normalize(self, item: JsonObject, observed: datetime):
        return _normalize_record(self, item, observed, lambda: self._record(item))

    def _record(self, item: JsonObject) -> list:
        zones = object_list(item.get("managementZones", []))
        if not any(text(zone.get("id")) == self.binding.scope for zone in zones):
            raise ValueError("problem outside authorized management zone")
        record_id = text(item["problemId"])
        title = text(item.get("title"))
        content = {key: item.get(key) for key in ("status", "severityLevel", "impactLevel", "startTime", "endTime")}
        return [record_id, "event", title, title + "\n" + json.dumps(content),
                self.base_url + "/api/v2/problems/" + _resource_id(record_id), None]


class NotionConnector(EnterpriseConnector):
    connector_id = "notion"
    description = "Direct children of an explicitly shared Notion page/block; nested child content is excluded"

    def auth_headers(self, secrets: Mapping[str, str]) -> dict[str, str]:
        return {**super().auth_headers(secrets), "Notion-Version": "2026-03-11"}

    def page_request(self, cursor: str | None, size: int, headers: Mapping[str, str]) -> HttpRequest:
        params: JsonObject = {"page_size": size}
        if cursor:
            params["start_cursor"] = cursor
        return self.get("/v1/blocks/" + resource_id(self.binding.scope) + "/children", params, headers)

    def parse_page(self, payload: object) -> tuple[list[JsonObject], str | None]:
        data = as_object(payload)
        cursor = text(data.get("next_cursor")) or None
        if data.get("has_more") is True and not cursor:
            raise ValueError("Notion pagination incomplete")
        return object_list(data["results"]), cursor

    def normalize(self, item: JsonObject, observed: datetime):
        return _normalize_record(self, item, observed, lambda: self._record(item))

    def _record(self, item: JsonObject) -> list:
        record_id, kind = text(item["id"]), text(item["type"])
        content = _rich_text(item.get(kind, {}))
        if item.get("has_children"):
            content += "\n[child content not retrieved]"
        return [record_id, "document", kind, content,
                "https://www.notion.so/" + _resource_id(self.binding.scope),
                text(item.get("last_edited_time")) or None]


class TrelloConnector(EnterpriseConnector):
    connector_id = "trello"
    description = "Actions of one authorized Trello board; no complete card snapshot or attachment content"

    def auth_headers(self, secrets: Mapping[str, str]) -> dict[str, str]:
        key, token = secrets["api_key"], secrets["token"]
        if any(not re.fullmatch(r"[A-Za-z0-9_-]+", value) for value in (key, token)):
            raise ValueError("invalid Trello credentials")
        return {"Authorization": f'OAuth oauth_consumer_key="{key}", oauth_token="{token}"'}

    def page_request(self, cursor: str | None, size: int, headers: Mapping[str, str]) -> HttpRequest:
        params: JsonObject = {"limit": size, "filter": "all"}
        if cursor:
            params["before"] = cursor
        return self.get("/1/boards/" + resource_id(self.binding.scope) + "/actions", params, headers)

    def parse_page(self, payload: object) -> tuple[list[JsonObject], str | None]:
        items = object_list(payload)
        return items, text(items[-1]["id"]) if items else None

    def normalize(self, item: JsonObject, observed: datetime):
        data = as_object(item.get("data", {}))
        board = as_object(data.get("board", {}))
        if board.get("id") != self.binding.scope:
            raise ValueError("Trello action outside authorized board")
        card = as_object(data.get("card", {}))
        content = "\n".join(filter(None, [text(item.get("type")), text(card.get("name")), text(data.get("text"))]))
        return self.evidence(text(item["id"]), "event", text(card.get("name")) or text(item.get("type")),
                             content, "https://trello.com/b/" + resource_id(self.binding.scope), observed,
                             text(item.get("date")) or None)


class Microsoft365Connector(EnterpriseConnector):
    connector_id = "m365"
    description = "Fields of one authorized SharePoint list; no Outlook, Teams, tenant crawl or remote ACL sync"
    pagination_kind = PaginationKind.TOKEN

    def _path(self) -> str:
        parts = self.binding.scope.split("/")
        if len(parts) != 2:
            raise ValueError("M365 scope must be site-id/list-id")
        return f"/v1.0/sites/{resource_id(parts[0])}/lists/{resource_id(parts[1])}/items"

    def page_request(self, cursor: str | None, size: int, headers: Mapping[str, str]) -> HttpRequest:
        path = self._path()
        if cursor:
            expected, candidate = urlsplit(self.base_url + path), urlsplit(cursor)
            if (candidate.scheme, candidate.netloc, candidate.path) != (expected.scheme, expected.netloc, expected.path):
                raise ValueError("Graph continuation escaped scoped list")
            return HttpRequest("GET", cursor, headers)
        return self.get(path, {"$expand": "fields", "$top": size}, headers)

    def parse_page(self, payload: object) -> tuple[list[JsonObject], str | None]:
        data = as_object(payload)
        return object_list(data["value"]), text(data.get("@odata.nextLink")) or None

    def normalize(self, item: JsonObject, observed: datetime):
        record_id = text(item["id"])
        fields = as_object(item.get("fields", {}))
        content = json.dumps(fields, ensure_ascii=False, sort_keys=True)
        return self.evidence(record_id, "document", text(fields.get("Title")) or record_id,
                             content, text(item.get("webUrl")), observed,
                             text(item.get("lastModifiedDateTime")) or None)


class GoogleWorkspaceConnector(EnterpriseConnector):
    connector_id = "gworkspace"
    description = "Metadata of direct children in one authorized Drive folder; no Docs text, Gmail, Calendar or ACL sync"
    pagination_kind = PaginationKind.TOKEN

    def page_request(self, cursor: str | None, size: int, headers: Mapping[str, str]) -> HttpRequest:
        folder = self.binding.scope
        resource_id(folder)
        params: JsonObject = {
            "q": f"'{folder}' in parents and trashed = false", "pageSize": size,
            "fields": "nextPageToken,incompleteSearch,files(id,name,mimeType,modifiedTime,webViewLink,description,parents)",
        }
        if cursor:
            params["pageToken"] = cursor
        return self.get("/drive/v3/files", params, headers)

    def parse_page(self, payload: object) -> tuple[list[JsonObject], str | None]:
        data = as_object(payload)
        if data.get("incompleteSearch"):
            raise ValueError("Drive did not complete scoped search")
        return object_list(data["files"]), text(data.get("nextPageToken")) or None

    def normalize(self, item: JsonObject, observed: datetime):
        parents = item.get("parents")
        if (not isinstance(parents, list) or any(not isinstance(parent, str) for parent in parents)
                or self.binding.scope not in parents):
            raise ValueError("Drive returned file outside authorized folder")
        return self.evidence(text(item["id"]), "metadata", text(item.get("name")),
                             "\n".join(filter(None, [text(item.get("name")), text(item.get("description")), text(item.get("mimeType"))])),
                             text(item.get("webViewLink")), observed, text(item.get("modifiedTime")) or None)


class DatadogConnector(EnterpriseConnector):
    connector_id = "datadog"
    description = "Datadog v2 timeseries: one metric and explicit tag, last hour, one-minute buckets; no logs/traces or ACL sync"

    @property
    def capabilities(self):
        return replace(super().capabilities, pagination=PaginationSupport())

    def auth_headers(self, secrets: Mapping[str, str]) -> dict[str, str]:
        key, app = secrets["api_key"], secrets["app_key"]
        if any(not value or any(char in value for char in "\r\n") for value in (key, app)):
            raise ValueError("invalid Datadog credentials")
        return {"DD-API-KEY": key, "DD-APPLICATION-KEY": app}

    def page_request(self, cursor: str | None, size: int, headers: Mapping[str, str]) -> HttpRequest:
        scope = self.binding.scope.split("|")
        if len(scope) != 2 or not re.fullmatch(r"[A-Za-z][A-Za-z0-9_.]{0,199}", scope[0]) or not re.fullmatch(r"[A-Za-z0-9_.-]+:[A-Za-z0-9_.-]+", scope[1]):
            raise ValueError("Datadog scope must be metric|tag:value")
        end = int(self.now().timestamp() * 1000)
        body: JsonObject = {"data": {"type": "timeseries_request", "attributes": {
            "from": end - 3600000, "to": end, "interval": 60000,
            "queries": [{"data_source": "metrics", "name": "a", "query": f"avg:{scope[0]}{{{scope[1]}}}"}],
            "formulas": [{"formula": "a"}],
        }}}
        return HttpRequest("POST", self.base_url + "/api/v2/query/timeseries", headers, body)

    def parse_page(self, payload: object) -> tuple[list[JsonObject], str | None]:
        data = as_object(payload)
        if data.get("errors"):
            raise ValueError("Datadog returned query errors")
        attributes = as_object(as_object(data["data"])["attributes"])
        series = object_list(attributes["series"])
        times, values = attributes["times"], attributes["values"]
        if not isinstance(times, list) or not isinstance(values, list) or len(series) != len(values) or len(times) > 61:
            raise ValueError("invalid or unbounded timeseries")
        records = []
        for index, item in enumerate(series):
            points = values[index]
            if not isinstance(points, list) or len(points) != len(times):
                raise ValueError("timeseries values do not align with timestamps")
            if any(value is not None and (isinstance(value, bool) or not isinstance(value, (int, float)) or not math.isfinite(value)) for value in points):
                raise ValueError("invalid numerical timeseries")
            records.append({"id": str(index), "times": times, "values": points, "series": item})
        return records, None

    def normalize(self, item: JsonObject, observed: datetime):
        title = self.binding.scope.split("|")[0]
        return self.evidence(title + ":" + text(item["id"]), "metric", title,
                             json.dumps(item, sort_keys=True), self.base_url + "/api/v2/query/timeseries", observed)
