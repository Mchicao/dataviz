
from __future__ import annotations

import json
import sqlite3
from contextlib import contextmanager
from datetime import UTC, datetime
from pathlib import Path

import pytest

from apps.dataviz_service.agent_tools.analysis_agent import AnalysisDecision, NativeAnalysisAgent
from apps.dataviz_service.contracts import AccessDeniedError
from apps.dataviz_service.knowledge.documents import (
    EnterpriseDocument,
    EnterpriseKnowledgeService,
    SQLiteDocumentRepository,
)
from apps.dataviz_service.tests.test_analysis_service import analysis_fixture, sum_query
from core.contracts.query_ast import Predicate, QuerySpec, SelectItem
from core.contracts.semantic_ir import DataType, Expression, Metric

CORPUS = json.loads((Path(__file__).parent / "fixtures" / "analysis_corpus_20.json").read_text(encoding="utf-8"))["questions"]


def _query(operation):
    amount = Expression(kind="field_ref", entity="orders", name="amount", data_type=DataType.INTEGER)
    owner = Expression(kind="field_ref", entity="orders", name="owner", data_type=DataType.STRING)
    expression = Expression(kind="measure_ref", name="Importe visible") if operation == "governed" else Expression(
        kind="agg", name="sum" if operation in {"filtered", "grouped"} else operation, children=(amount,))
    select = [SelectItem(expression, alias="result")]
    return QuerySpec(from_datasource="orders", select=[SelectItem(owner, alias="owner"), *select] if operation == "grouped" else select,
                     group_by=[owner] if operation == "grouped" else [],
                     filters=[Predicate(op="gt", expression=amount, values=[10])] if operation == "filtered" else [])


class CorpusProvider:
    name = "fixture:corpus-tool-evaluation"
    def __init__(self, case, repository):
        self.case, self.repository = case, repository

    def decide(self, context):
        observations = context["observations"]
        if self.case["category"] == "insufficient":
            if not observations:
                return AnalysisDecision(action="knowledge", search=self.case["search"])
            return AnalysisDecision(action="answer", answer="Una respuesta sin evidencia no debe escapar.")
        if self.case.get("denial") == "source_revoked":
            if not observations:
                return AnalysisDecision(action="knowledge", search="checkout jira")
            self.repository.revoke_source("tenant", "project", "jira")
            return AnalysisDecision(action="answer", answer="Jira privado", citations=[observations[0]["payload"]["reference"]])
        if not observations:
            return AnalysisDecision(action="query", query=_query(self.case.get("operation", "sum")).to_dict())
        sources = self.case.get("sources", [])
        if len(observations) <= len(sources):
            return AnalysisDecision(action="knowledge", search=f"checkout {sources[len(observations) - 1]}")
        references = [observations[0]["payload"]["evidence"][0]["evidence_id"]]
        references.extend(item["payload"]["reference"] for item in observations[1:])
        return AnalysisDecision(action="answer", answer="Observaciones autorizadas del servicio checkout; no prueban causalidad.", citations=references)


@contextmanager
def corpus_fixture():
    store, auth, principal, service = analysis_fixture()
    store.model.metrics.append(Metric(name="Importe visible", expression=sum_query().select[0].expression, data_type=DataType.INTEGER))
    with sqlite3.connect(":memory:") as connection:
        repository = SQLiteDocumentRepository(connection)
        for source, identity, text in (
            ("jira", "OPS-1", "jira servicio checkout: incidente CPU; responsable operaciones."),
            ("dynatrace", "DT-1", "dynatrace servicio checkout: observación CPU; no demuestra causalidad."),
        ):
            repository.replace_source("tenant", "project", source, [EnterpriseDocument(
                id=identity, source_id=source, title=identity, text=text, source_url=f"https://{source}.example/{identity}",
                observed_at=datetime.now(UTC), readers=(principal.id,),
            )])
        knowledge = EnterpriseKnowledgeService(repository=repository, authorization=auth)
        yield store, principal, service, repository, knowledge


@pytest.mark.parametrize("case", CORPUS, ids=lambda case: case["id"])
def test_twenty_question_tool_and_policy_corpus(case):
    with corpus_fixture() as (store, principal, service, repository, knowledge):
        agent = NativeAnalysisAgent(analysis=service, provider=CorpusProvider(case, repository), enterprise_knowledge=knowledge)
        if case["category"] == "access":
            if case["denial"] == "project_revoked":
                store.revoke_on_execution = True
            with pytest.raises(AccessDeniedError):
                agent.answer(principal, "foreign" if case["denial"] == "foreign_project" else "project", case["question"])
            assert store.executions == (1 if case["denial"] == "project_revoked" else 0)
            return
        result = agent.answer(principal, "project", case["question"])
        if case["category"] == "insufficient":
            assert result["status"] == "insufficient_evidence"
            assert result["citations"] == []
            assert "Una respuesta" not in result["answer"]
            assert result["knowledge"][0]["payload"]["items"] == []
            return
        assert result["status"] == "answered"
        assert result["snapshots"][0]["rows"][0]["result"] == case["expected"]
        assert 900 not in [value for row in result["snapshots"][0]["rows"] for value in row.values()]
        assert len(result["citations"]) == 1 + len(case.get("sources", []))
        for observation, source in zip(result["knowledge"], case.get("sources", []), strict=True):
            assert {item["source_id"] for item in observation["payload"]["items"]} == {source}
            assert "checkout" in observation["payload"]["items"][0]["text"]
