
from __future__ import annotations

import asyncio
import logging
from collections.abc import Callable
from contextvars import ContextVar
from pathlib import Path
from typing import Any
from uuid import uuid4

from starlette.concurrency import run_in_threadpool
from starlette.requests import Request
from starlette.responses import FileResponse, JSONResponse, Response
from starlette.routing import Route

from apps.dataviz_service.analysis.service import AnalysisService
from apps.dataviz_service.contracts import AccessDeniedError, ResourceNotFoundError, Scope
from apps.dataviz_service.motion.compiler import snapshot_hash
from apps.dataviz_service.motion.worker import MotionUnavailable, MotionWorker
from apps.dataviz_service.security.authorization import AuthorizationService
from apps.dataviz_service.security.identity import JWTVerifier, Principal
from core.contracts.analysis import AnalysisSnapshot
from core.contracts.motion import MotionBinding, MotionScene, MotionSpec
from core.contracts.permissions import Permission

logger = logging.getLogger(__name__)
_caller: ContextVar[Principal | None] = ContextVar("dataviz_motion_caller", default=None)
_approval: ContextVar[str | None] = ContextVar("dataviz_motion_approval", default=None)


def build_motion_worker(analysis: AnalysisService, *, root: Path, font_file: Path,
                        font_family: str, cargo_lock: Path, **kwargs: Any) -> MotionWorker:
    def authorize(snapshot: AnalysisSnapshot) -> bool:
        principal = _caller.get()
        if principal is None:
            return False
        try:
            analysis.validate_snapshot(principal, snapshot)
            stored = analysis.get_snapshot(principal, snapshot.project_id, snapshot.snapshot_id)
            return snapshot_hash(stored) == snapshot_hash(snapshot)
        except (AccessDeniedError, ResourceNotFoundError, ValueError):
            return False

    return MotionWorker(root, authorize=authorize, approve_render=lambda job_id: _approval.get() == job_id,
                        font_file=font_file, font_family=font_family, cargo_lock=cargo_lock, **kwargs)


class MotionAPI:
    def __init__(self, analysis: AnalysisService, worker: MotionWorker | None, verifier: JWTVerifier,
                 authorization: AuthorizationService, *,
                 consume_api_request: Callable[[str], None] | None = None) -> None:
        self.analysis, self.worker, self.verifier = analysis, worker, verifier
        self.authorization = authorization
        self.consume_api_request = consume_api_request
        self.tasks: dict[str, asyncio.Task[None]] = {}
        self.slots = asyncio.Semaphore(2)

    async def _identity(self, request: Request) -> Principal:
        from apps.dataviz_service.server import _authenticate
        principal = _authenticate(request, self.verifier)
        if self.consume_api_request is not None:
            await run_in_threadpool(self.consume_api_request, principal.tenant_id)
        await run_in_threadpool(self.analysis.authorize, principal, request.path_params["project_id"])
        return principal

    def _job(self, principal: Principal, project_id: str, job_id: str) -> dict[str, object]:
        snapshot = self.worker.get_snapshot(job_id)
        if snapshot.project_id != project_id or snapshot.tenant_id != principal.tenant_id:
            raise AccessDeniedError()
        metadata = self.worker.metadata(job_id)
        if metadata.get("principal_id") != principal.id:
            raise AccessDeniedError()
        self.analysis.get_snapshot(principal, project_id, snapshot.snapshot_id)
        if metadata.get("status") == "completed" and metadata.get("render_verified"):
            metadata["output_url"] = f"/api/projects/{project_id}/motion/{job_id}/video"
        return metadata

    async def _execute(self, job_id: str) -> None:
        try:
            async with self.slots:
                await asyncio.to_thread(self.worker.execute, job_id, render=True)
        except Exception as error:
            logger.info("motion_execution_stopped",
                        extra={"job_id": job_id, "error": type(error).__name__})
        finally:
            self.tasks.pop(job_id, None)
            await run_in_threadpool(self.worker.release_claim, job_id)

    async def handle(self, request: Request) -> Response:
        from apps.dataviz_service.server import read_json_body
        principal = await self._identity(request)
        if self.worker is None:
            return JSONResponse({"error": "MOTION_UNAVAILABLE"}, status_code=503)
        project_id = request.path_params["project_id"]
        binding = _caller.set(principal)
        try:
            if request.method == "POST" and not principal.scopes & {Scope.WRITE, Scope.ADMIN}:
                raise AccessDeniedError()
            job_id = request.path_params.get("job_id")
            action = request.path_params.get("action", "draft" if request.url.path.endswith("/draft")
                                            else "prepare" if job_id is None else "status")
            if request.method == "POST":
                resource = await run_in_threadpool(self.analysis.authorize, principal, project_id)
                await run_in_threadpool(self.authorization.authorize, principal, Permission.AUTHOR, resource)
            body = await read_json_body(request) if request.method == "POST" else {}
            if not isinstance(body, dict):
                raise ValueError("Solicitud inválida")
            if action in {"draft", "prepare"}:
                allowed = {"snapshot_id"} if action == "draft" else {"snapshot_id", "spec"}
                if body.keys() != allowed:
                    raise ValueError("Solicitud inválida")
                snapshot = await run_in_threadpool(self.analysis.get_snapshot, principal, project_id, body["snapshot_id"])
                if action == "draft":
                    scenes = []
                    for row_index, row in enumerate(snapshot.rows):
                        for column, value in row.items():
                            if isinstance(value, (int, float)) and not isinstance(value, bool):
                                scenes.append(MotionScene(scene_id=f"scene_{len(scenes)}", title=column[:80],
                                    binding=MotionBinding(row=row_index, column=column,
                                                          evidence_id=snapshot.evidence[0].evidence_id)))
                            if len(scenes) == 15:
                                break
                        if len(scenes) == 15:
                            break
                    if not scenes:
                        raise ValueError("El análisis no contiene celdas numéricas para Motion")
                    spec = MotionSpec(motion_id=f"motion_{uuid4().hex}", snapshot_id=snapshot.snapshot_id,
                                      snapshot_hash=snapshot_hash(snapshot), title="Análisis DataVIZ", scenes=tuple(scenes))
                    return JSONResponse({"spec": spec.model_dump(mode="json")}, headers={"Cache-Control": "private, no-store"})
                prepared = await run_in_threadpool(self.worker.prepare, MotionSpec.model_validate(body["spec"]),
                                                  snapshot, principal_id=principal.id)
                metadata = await run_in_threadpool(self._job, principal, project_id, prepared.job_id)
            else:
                metadata = await run_in_threadpool(self._job, principal, project_id, job_id)
                if action == "video":
                    output = await run_in_threadpool(self.worker.get_output, job_id)
                    return FileResponse(output, media_type="video/mp4", filename="dataviz.mp4",
                                        headers={"Cache-Control": "private, no-store"})
                if action == "captions":
                    captions = await run_in_threadpool(self.worker.get_captions, job_id)
                    return Response(captions.read_text(encoding="utf-8"), media_type="text/vtt",
                                    headers={"Cache-Control": "private, no-store"})
                if request.method == "POST":
                    if body.keys() != {"spec_hash"} or body["spec_hash"] != metadata["spec_hash"]:
                        raise ValueError("La aprobación no corresponde al video preparado")
                    if action == "render":
                        if metadata["status"] != "prepared" or job_id in self.tasks:
                            raise ValueError("El trabajo ya se ejecutó; use retry")
                        await run_in_threadpool(self.worker.claim, job_id)
                        approval = _approval.set(job_id)
                        try:
                            self.tasks[job_id] = asyncio.create_task(self._execute(job_id))
                        except Exception:
                            await run_in_threadpool(self.worker.release_claim, job_id)
                            raise
                        finally:
                            _approval.reset(approval)
                        metadata = await run_in_threadpool(self._job, principal, project_id, job_id)
                    elif action == "cancel":
                        await run_in_threadpool(self.worker.cancel, job_id)
                        metadata = await run_in_threadpool(self._job, principal, project_id, job_id)
                    elif action == "retry":
                        prepared = await run_in_threadpool(self.worker.retry, job_id)
                        metadata = await run_in_threadpool(self._job, principal, project_id, prepared.job_id)
                    else:
                        raise ValueError("Acción desconocida")
            return JSONResponse(metadata, headers={"Cache-Control": "private, no-store"})
        except (ValueError, KeyError, TypeError):
            return JSONResponse({"error": "INVALID_MOTION_REQUEST"}, status_code=400)
        except PermissionError:
            raise AccessDeniedError() from None
        except (MotionUnavailable, OSError):
            return JSONResponse({"error": "MOTION_DEPENDENCY_UNAVAILABLE"}, status_code=503)
        finally:
            _caller.reset(binding)

    def routes(self) -> list[Route]:
        base = "/api/projects/{project_id:str}/motion"
        return [Route(base + "/draft", self.handle, methods=["POST"], name="motion_draft"),
                Route(base, self.handle, methods=["POST"]),
                Route(base + "/{job_id:str}", self.handle, methods=["GET"]),
                Route(base + "/{job_id:str}/{action:str}", self.handle, methods=["POST", "GET"])]
