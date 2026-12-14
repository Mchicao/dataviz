
from __future__ import annotations

from dataclasses import dataclass
from datetime import datetime
from typing import Any

from apps.dataviz_service.agent_tools.analysis_agent import (
    AnalysisDecision,
    AnalysisProvider,
    NativeAnalysisAgent,
)
from apps.dataviz_service.agent_tools.dashboard_bridge import DashboardProposalBridge
from apps.dataviz_service.analysis.freshness import ArtifactSourceObservations
from apps.dataviz_service.analysis.repository import ArtifactAnalysisRepository
from apps.dataviz_service.analysis.service import AnalysisService
from apps.dataviz_service.knowledge.documents import EnterpriseKnowledgeService
from apps.dataviz_service.knowledge.postgres_documents import PostgresDocumentRepository
from apps.dataviz_service.knowledge.postgres_registry import PostgresKnowledgeRegistry
from apps.dataviz_service.knowledge.read import KnowledgeReadService
from apps.dataviz_service.knowledge.refresh import (
    PostgresRefreshScheduler,
    RefreshSchedule,
)
from apps.dataviz_service.mcp.adapter import DataVizMCPAdapter
from apps.dataviz_service.runtime.connectors.target_sources import to_registry_dict
from apps.dataviz_service.security.authorization import AuthorizationService
from apps.dataviz_service.security.identity import Principal
from apps.dataviz_service.storage.artifacts import ArtifactService
from apps.dataviz_service.storage.backend import ObjectBackend
from apps.dataviz_service.storage.postgres import PostgresStore
from core.contracts.analysis import analysis_checksum


@dataclass
class IntelligenceServices:
    store: PostgresStore
    authorization: AuthorizationService
    analysis: AnalysisService
    knowledge: KnowledgeReadService
    knowledge_repository: PostgresKnowledgeRegistry
    enterprise: EnterpriseKnowledgeService
    source_observations: ArtifactSourceObservations
    agent: NativeAnalysisAgent | None = None

    def adapter(self, principal: Principal, *, native: bool = False) -> DataVizMCPAdapter:
        return DataVizMCPAdapter(
            principal=principal, store=self.store, authorization=self.authorization,
            knowledge=self.knowledge, knowledge_repository=self.knowledge_repository,
            connector_registry=to_registry_dict, analysis=self.analysis,
            analysis_agent=self.agent, enterprise_knowledge=self.enterprise,
            proposal_origin="native_agent" if native else "external_agent",
        )

    def metric_context(self, principal: Principal, project_id: str,
                       decision: AnalysisDecision) -> dict[str, Any]:
        payload = self.adapter(principal).call("knowledge_get_metric", project_id=project_id,
                                               metric_id=decision.metric_id)
        payload.pop("as_of", None)
        return {"kind": "governed_metric", "metric_id": decision.metric_id,
                "reference": f"metric:{analysis_checksum(payload)}", "payload": payload}

    def validate_metric(self, principal: Principal, project_id: str, result: dict[str, Any]) -> None:
        current = self.metric_context(principal, project_id,
                                     AnalysisDecision(action="knowledge", metric_id=result["metric_id"]))
        if current["reference"] != result["reference"]:
            raise ValueError("La métrica gobernada cambió durante el análisis.")


class RefreshScheduleDirectory:

    def __init__(self, store: PostgresStore, authorization: AuthorizationService) -> None:
        self._store = store
        self._scheduler = PostgresRefreshScheduler(store, authorization)

    def save(self, principal: Principal, *, project_id: str, version_id: str,
             source_id: str, interval_seconds: int, next_due_at: datetime | None = None,
             enabled: bool = True) -> RefreshSchedule:
        return self._scheduler.save(principal, project_id=project_id, version_id=version_id,
                                    source_id=source_id, interval_seconds=interval_seconds,
                                    next_due_at=next_due_at, enabled=enabled)

    def get(self, tenant_id: str, schedule_id: str) -> RefreshSchedule | None:
        return self._scheduler.get(tenant_id, schedule_id)

    def list(self, tenant_id: str, project_id: str) -> tuple[RefreshSchedule, ...]:
        with self._store.transaction(tenant_id) as cursor:
            cursor.execute(
                """SELECT * FROM enterprise_refresh_schedules
                   WHERE tenant_id=%s AND project_id=%s ORDER BY next_due_at,id""",
                (tenant_id, project_id),
            )
            rows = cursor.fetchall()
        return tuple(RefreshSchedule.model_validate(dict(row)) for row in rows)


def build_intelligence(store: PostgresStore, object_store: ObjectBackend,
                       provider: AnalysisProvider | None = None) -> IntelligenceServices:
    authorization = AuthorizationService(store)
    registry = PostgresKnowledgeRegistry(store)
    artifacts = ArtifactService(object_store)
    observations = ArtifactSourceObservations(artifacts)
    services = IntelligenceServices(
        store=store, authorization=authorization,
        analysis=AnalysisService(authorization=authorization, store=store,
                                repository=ArtifactAnalysisRepository(artifacts), source_observer=observations.read),
        knowledge=KnowledgeReadService(authorization=authorization, repository=registry,
                                       project_authority=registry),
        knowledge_repository=registry,
        enterprise=EnterpriseKnowledgeService(authorization=authorization,
                                              repository=PostgresDocumentRepository(store)),
        source_observations=observations,
    )
    if provider is not None:
        services.agent = NativeAnalysisAgent(
            analysis=services.analysis, provider=provider, enterprise_knowledge=services.enterprise,
            context_reader=services.metric_context, context_validator=services.validate_metric,
            dashboard_proposer=DashboardProposalBridge(lambda principal: services.adapter(principal, native=True)),
        )
    return services
