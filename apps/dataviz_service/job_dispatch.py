
from __future__ import annotations

from collections.abc import Mapping
from typing import TYPE_CHECKING, Any

from apps.dataviz_service.contracts import Job, SanitizedServiceError
from apps.dataviz_service.job_worker import JobHandler, JobHandlerResult, _accepts_resume
from apps.dataviz_service.knowledge.refresh import JOB_TYPE_ENTERPRISE_REFRESH
from apps.dataviz_service.migration_job import PowerBIMigrationHandler, TableauMigrationHandler
from apps.dataviz_service.storage.backend import ObjectBackend

if TYPE_CHECKING:
    from core.materialize_powerbi import EmbeddedMDecoder

JOB_TYPE_TABLEAU_IMPORT = "TABLEAU_IMPORT"
JOB_TYPE_TABLEAU_TO_PBIP = "TABLEAU_TO_PBIP"
JOB_TYPE_POWER_BI_IMPORT = "POWER_BI_IMPORT"


class UnsupportedJobTypeError(SanitizedServiceError):

    def __init__(self) -> None:
        super().__init__(
            "The job type is not supported.",
            status_code=422,
            error_code="UNSUPPORTED_JOB_TYPE",
        )


def production_handlers(
    object_store: ObjectBackend,
    *,
    embedded_m_decoder: EmbeddedMDecoder | None = None,
    enterprise_refresh: JobHandler | None = None,
) -> dict[str, JobHandler]:
    handlers: dict[str, JobHandler] = {
        JOB_TYPE_TABLEAU_IMPORT: TableauMigrationHandler(object_store),
        JOB_TYPE_TABLEAU_TO_PBIP: TableauMigrationHandler(object_store),
        JOB_TYPE_POWER_BI_IMPORT: PowerBIMigrationHandler(
            object_store,
            embedded_m_decoder=embedded_m_decoder,
        ),
    }
    if enterprise_refresh is not None:
        handlers[JOB_TYPE_ENTERPRISE_REFRESH] = enterprise_refresh
    return handlers


def make_dispatcher(handlers: Mapping[str, JobHandler]) -> JobHandler:

    def dispatch(
        job: Job,
        input_payload: Mapping[str, Any],
        checkpoint: Any,
        resume: Mapping[str, Any] | None = None,
    ) -> JobHandlerResult:
        handler = handlers.get(job.job_type)
        if handler is None:
            raise UnsupportedJobTypeError()
        if _accepts_resume(handler):
            return handler(job, input_payload, checkpoint, resume)
        return handler(job, input_payload, checkpoint)

    return dispatch
