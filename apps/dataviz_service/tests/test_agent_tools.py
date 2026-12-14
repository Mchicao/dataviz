
from __future__ import annotations

import pytest

from apps.dataviz_service.agent_tools import (
    ALLOWED_TOOLS,
    AgentToolkit,
    ToolError,
)
from core.authoring import (
    Document,
    init_document,
)
from core.contracts.semantic_ir import (
    MODEL_SCHEMA_VERSION,
    DataType,
    Entity,
    Expression,
    Field,
    Metric,
    Parameter,
    SemanticModel,
)


def _sales_entity() -> Entity:
    return Entity(
        name="Sales",
        fields=[
            Field(name="Amount", data_type=DataType.DECIMAL),
            Field(name="Region", data_type=DataType.STRING),
            Field(name="OrderDate", data_type=DataType.DATE),
        ],
    )


def _metric(name: str) -> Metric:
    return Metric(
        name=name,
        expression=Expression(
            kind="agg",
            name="sum",
            children=(Expression(kind="field_ref", name="Amount", entity="Sales"),),
        ),
        data_type=DataType.DECIMAL,
        format_string="#,##0.00",
    )


def _total_metric() -> Metric:
    return _metric("Total Amount")


def _sample_model(*, metrics: list[Metric] | None = None) -> SemanticModel:
    return SemanticModel(
        schema_version=MODEL_SCHEMA_VERSION,
        name="Agent Test Model",
        description="neutral model for agent-tool tests",
        entities=[_sales_entity()],
        metrics=metrics if metrics is not None else [_total_metric()],
        parameters=[Parameter(name="TaxRate", data_type=DataType.DECIMAL, default_value=0.2)],
    )


@pytest.fixture()
def sample_doc() -> Document:
    return init_document(_sample_model(), doc_id="doc-1", message="seed")


@pytest.fixture()
def toolkit(sample_doc: Document) -> AgentToolkit:
    return AgentToolkit(document=sample_doc, tenant_id="tenant-a")


class TestAllowlistSurface:
    def test_constructed_only_from_document(self) -> None:
        with pytest.raises(TypeError):
            AgentToolkit(document="not a document", tenant_id="tenant-a")

    def test_allowed_tools_is_closed_frozenset(self) -> None:
        assert isinstance(ALLOWED_TOOLS, frozenset)
        assert ALLOWED_TOOLS == frozenset(
            {
                "inspect_model",
                "inspect_element",
                "list_versions",
                "preview_operations",
                "validate_operations",
                "propose_operations",
            }
        )

    def test_every_public_method_is_in_allowlist(self) -> None:
        public = {
            name
            for name, member in vars(AgentToolkit).items()
            if not name.startswith("_") and callable(member)
        }
        assert public == ALLOWED_TOOLS | {"call"}

    @pytest.mark.parametrize(
        "bad_name",
        [
            "publish",
            "apply_ops",
            "apply",
            "approve_proposal",
            "commit",
            "__class__",
            "__init__",
            "__dict__",
            "_validate_ops",
            "document",
            "",
            "INSPECT_MODEL",
        ],
    )
    def test_call_rejects_non_allowlisted_names(self, toolkit: AgentToolkit, bad_name: str) -> None:
        with pytest.raises(ToolError) as exc:
            toolkit.call(bad_name)
        assert exc.value.error_code == "TOOL_NOT_ALLOWED"

    def test_call_rejects_unhashable_name(self, toolkit: AgentToolkit) -> None:
        with pytest.raises(ToolError) as exc:
            toolkit.call([])
        assert exc.value.error_code == "TOOL_NOT_ALLOWED"

    def test_call_dispatches_to_named_tool(self, toolkit: AgentToolkit) -> None:
        result = toolkit.call("inspect_model")
        assert result["doc_id"] == "doc-1"
