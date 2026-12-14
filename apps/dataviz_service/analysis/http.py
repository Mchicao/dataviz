from __future__ import annotations

import json
from collections.abc import Callable, Sequence
from typing import Any

from starlette.concurrency import run_in_threadpool
from starlette.requests import Request
from starlette.responses import JSONResponse, Response
from starlette.routing import Route

from apps.dataviz_service.analysis.advanced import (
    AdvancedAnalyticsError,
    AnalysisRequestError,
    execute,
)
from apps.dataviz_service.contracts import Scope
from apps.dataviz_service.security.identity import Principal
from core.contracts.dataset import Dataset
from core.contracts.query_ast import QuerySpec

ANALYSIS_HEADERS = {"Cache-Control": "private, no-store", "Vary": "Authorization"}


class _Denied(Exception):
    pass


def analysis_routes(store: Any, verifier: Any, can_deliver: Callable[[Principal, str], bool]) -> list[Route]:
    from apps.dataviz_service import server
    from apps.dataviz_service.runtime.query_planner import QueryPlanner

    def respond(principal: Principal, version_id: str, token: str | None, body: bytes) -> Response:
        try:
            raw = json.loads(body)
        except (ValueError, RecursionError):
            return server._error(400, "INVALID_ANALYSIS_REQUEST")
        store.consume_api_request(principal.tenant_id)
        if not can_deliver(principal, version_id):
            return server._error(403, "ACCESS_DENIED")
        planner = QueryPlanner()

        def run(queries: Sequence[QuerySpec]) -> list[Dataset]:
            if not 1 <= len(queries) <= server.QUERY_BATCH_LIMIT:
                raise AnalysisRequestError("ANALYSIS_TOO_MANY_QUERIES")
            try:
                planned = [planner.plan(query).query for query in queries]
            except (TypeError, ValueError):
                raise AnalysisRequestError("INVALID_ANALYSIS_QUERY") from None
            store.consume_api_request(principal.tenant_id, len(planned))
            if not can_deliver(principal, version_id):
                raise _Denied
            outcomes = list(store.execute_query_batch(
                principal.tenant_id, version_id, planned, principal=principal, materialization_token=token,
            ))
            if not can_deliver(principal, version_id):
                raise _Denied
            for outcome in outcomes:
                if isinstance(outcome, Exception):
                    raise outcome
            return outcomes

        def model() -> Any:
            return store.get_query_semantic_model(principal.tenant_id, version_id, principal=principal)

        try:
            result = execute(raw, run, model)
        except _Denied:
            return server._error(403, "ACCESS_DENIED")
        except AnalysisRequestError as exc:
            return server._error(exc.status, exc.code)
        except AdvancedAnalyticsError:
            return server._error(503, "ANALYSIS_ENGINE_UNAVAILABLE")
        except Exception as exc:
            return server._error(*server._query_failure(exc, version_id))
        if not can_deliver(principal, version_id):
            return server._error(403, "ACCESS_DENIED")
        return JSONResponse(result, headers=ANALYSIS_HEADERS)

    async def analysis(request: Request) -> Response:
        principal = server._authenticate(request, verifier)
        if Scope.ADMIN not in principal.scopes and Scope.READ not in principal.scopes:
            return server._error(403, "ACCESS_DENIED")
        version_id = request.path_params["version_id"]
        token = request.query_params.get("materialization_token")
        if set(request.query_params) - {"materialization_token"} or len(
                request.query_params.getlist("materialization_token")) > 1:
            return server._error(400, "INVALID_ANALYSIS_REQUEST")
        if token is not None and not server._valid_runtime_materialization_token(token):
            return server._error(400, "INVALID_RUNTIME_MATERIALIZATION_TOKEN")
        body = await server.read_bounded_body(request)
        return await run_in_threadpool(respond, principal, version_id, token, body)

    return [Route("/api/versions/{version_id:str}/analysis", analysis, methods=["POST"])]
