from __future__ import annotations

import asyncio
import json
import os
import sys
import uuid
from datetime import UTC, datetime, timedelta
from pathlib import Path
from typing import Any

import jwt
import psycopg2
import pytest
from cryptography.hazmat.primitives.asymmetric import rsa
from mcp.client import Client
from mcp.client.stdio import StdioServerParameters
from psycopg2 import sql
from psycopg2.extras import Json

from apps.dataviz_service.governance.publication import publication_version_checksum
from apps.dataviz_service.mcp.adapter import MCP_TOOL_NAMES
from apps.dataviz_service.security.authorization import (
    AuthorizationService,
    ResourceScope,
    Role,
    RoleAssignment,
)
from apps.dataviz_service.storage.postgres import PostgresStore
from core.authoring.operations import add_parameter
from core.contracts.interaction_ir import InteractionIR, PageInteractionSpec
from core.contracts.presentation_ir import PagePresentation, PresentationIR
from core.contracts.semantic_ir import MODEL_SCHEMA_VERSION, DataType, Parameter, SemanticModel

S04_HOST = "127.0.0.1"
S04_PORT = 54329
S04_DATABASE = "dataviz_s04"
S04_DSN = f"postgresql://dataviz_s04:s04_local@{S04_HOST}:{S04_PORT}/{S04_DATABASE}"
ISSUER = "https://mcp-e2e.identity.test"
AUDIENCE = "dataviz-api"
PRINCIPAL_ID = "mcp-e2e-agent"


def _create_restricted_login() -> tuple[str, str, str]:
    role = f"mcp_rl_{uuid.uuid4().hex[:12]}"
    password = f"pw_{uuid.uuid4().hex}"
    admin = psycopg2.connect(S04_DSN)
    admin.autocommit = True
    try:
        with admin.cursor() as cursor:
            cursor.execute(
                sql.SQL(
                    "CREATE ROLE {} LOGIN PASSWORD %s "
                    "NOSUPERUSER NOBYPASSRLS NOCREATEROLE NOCREATEDB NOREPLICATION"
                ).format(sql.Identifier(role)),
                (password,),
            )
            cursor.execute(sql.SQL("GRANT USAGE ON SCHEMA public TO {}").format(sql.Identifier(role)))
            cursor.execute(
                sql.SQL(
                    "GRANT SELECT, INSERT, UPDATE, DELETE ON ALL TABLES IN SCHEMA public TO {}"
                ).format(sql.Identifier(role))
            )
            cursor.execute(
                sql.SQL("GRANT USAGE, SELECT ON ALL SEQUENCES IN SCHEMA public TO {}").format(
                    sql.Identifier(role)
                )
            )
    finally:
        admin.close()
    dsn = f"postgresql://{role}:{password}@{S04_HOST}:{S04_PORT}/{S04_DATABASE}"
    return role, password, dsn


def _drop_restricted_login(role: str) -> None:
    admin = psycopg2.connect(S04_DSN)
    admin.autocommit = True
    try:
        with admin.cursor() as cursor:
            cursor.execute(sql.SQL("DROP OWNED BY {}").format(sql.Identifier(role)))
            cursor.execute(sql.SQL("DROP ROLE {}").format(sql.Identifier(role)))
    finally:
        admin.close()


def _seed(admin: PostgresStore, tenant_id: str, project_id: str) -> None:
    doc_id = f"doc-{project_id}"
    semantic = SemanticModel(schema_version=MODEL_SCHEMA_VERSION, name="MCP production stdio")
    presentation = PresentationIR(
        doc_id=doc_id,
        pages=(PagePresentation(page_id="page-1", name="Overview"),),
    )
    interaction = InteractionIR(
        doc_id=doc_id,
        pages=(PageInteractionSpec(page_id="page-1"),),
    )
    checksum = publication_version_checksum(
        semantic.to_dict(), presentation.to_dict(), interaction.to_dict()
    )
    with admin.transaction(tenant_id) as cursor:
        cursor.execute(
            "INSERT INTO tenants(id, name) VALUES (%s,%s) ON CONFLICT (id) DO NOTHING",
            (tenant_id, "MCP production stdio"),
        )
        cursor.execute(
            "INSERT INTO projects(tenant_id,id,name) VALUES (%s,%s,%s)",
            (tenant_id, project_id, "MCP production stdio"),
        )
        cursor.execute(
            """INSERT INTO versions(
                   tenant_id,project_id,id,version_number,checksum,
                   semantic_model,presentation_ir,interaction_ir
               ) VALUES (%s,%s,%s,1,%s,%s,%s,%s)""",
            (
                tenant_id,
                project_id,
                f"{project_id}-v1",
                checksum,
                Json(semantic.to_dict()),
                Json(presentation.to_dict()),
                Json(interaction.to_dict()),
            ),
        )
    AuthorizationService(admin).grant(
        RoleAssignment(
            principal_id=PRINCIPAL_ID,
            tenant_id=tenant_id,
            role=Role.EDITOR,
            scope=ResourceScope.PROJECT,
            resource_id=project_id,
        )
    )


def _oidc_material(tenant_id: str) -> tuple[dict[str, Any], str]:
    private_key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    public_jwk = jwt.algorithms.RSAAlgorithm.to_jwk(private_key.public_key(), as_dict=True)
    public_jwk["kid"] = "mcp-e2e-key"
    now = datetime.now(UTC)
    token = jwt.encode(
        {
            "sub": PRINCIPAL_ID,
            "iss": ISSUER,
            "aud": AUDIENCE,
            "tenant_id": tenant_id,
            "scope": "dataviz:read dataviz:write",
            "iat": now,
            "exp": now + timedelta(minutes=5),
        },
        private_key,
        algorithm="RS256",
        headers={"kid": "mcp-e2e-key"},
    )
    return {ISSUER: {"keys": [public_jwk]}}, token


@pytest.mark.usefixtures("s04_listener")
def test_production_module_stdio_uses_oidc_restricted_rls_and_durable_proposal(tmp_path: Path) -> None:

    run = uuid.uuid4().hex[:10]
    tenant_id = f"t_mcp_stdio_{run}"
    project_id = f"p_mcp_stdio_{run}"
    admin = PostgresStore(S04_DSN, max_connections=4)
    role = ""
    try:
        admin.migrate()
        _seed(admin, tenant_id, project_id)
        role, _, runtime_dsn = _create_restricted_login()
        jwks, token = _oidc_material(tenant_id)

        db_file = tmp_path / "database_url.txt"
        jwks_file = tmp_path / "jwks.json"
        token_file = tmp_path / "oidc_token.txt"
        db_file.write_text(runtime_dsn, encoding="utf-8")
        jwks_file.write_text(json.dumps(jwks), encoding="utf-8")
        token_file.write_text(token, encoding="utf-8")

        env = dict(os.environ)
        for name in (
            "DATAVIZ_DATABASE_URL",
            "DATAVIZ_DATABASE_URL_FILE",
            "DATAVIZ_JWKS_JSON",
            "DATAVIZ_JWKS_JSON_FILE",
            "DATAVIZ_OIDC_AUDIENCES",
            "DATAVIZ_OIDC_AUDIENCES_FILE",
            "DATAVIZ_MCP_OIDC_TOKEN",
            "DATAVIZ_MCP_OIDC_TOKEN_FILE",
        ):
            env.pop(name, None)
        env.update(
            {
                "DATAVIZ_DATABASE_URL_FILE": str(db_file),
                "DATAVIZ_JWKS_JSON_FILE": str(jwks_file),
                "DATAVIZ_OIDC_AUDIENCES": AUDIENCE,
                "DATAVIZ_MCP_OIDC_TOKEN_FILE": str(token_file),
            }
        )
        repo = Path(__file__).resolve().parents[3]

        async def exercise() -> str:
            params = StdioServerParameters(
                command=sys.executable,
                args=["-m", "apps.dataviz_service.mcp"],
                cwd=repo,
                env=env,
            )
            async with Client(params) as client:
                listed = await client.list_tools()
                assert {tool.name for tool in listed.tools} == MCP_TOOL_NAMES

                inspected = await client.call_tool("inspect_project", {"project_id": project_id})
                assert inspected.is_error is False
                assert inspected.structured_content is not None
                assert inspected.structured_content["project_id"] == project_id

                proposed = await client.call_tool(
                    "request_authoring_proposal",
                    {
                        "project_id": project_id,
                        "message": "production stdio proposal",
                        "semantic_ops": [
                            add_parameter(
                                Parameter(name="Region", data_type=DataType.STRING)
                            ).to_dict()
                        ],
                    },
                )
                assert proposed.is_error is False
                assert proposed.structured_content is not None
                assert proposed.structured_content["status"] == "pending"
                assert proposed.structured_content["author"] == PRINCIPAL_ID
                return str(proposed.structured_content["proposal_id"])

        proposal_id = asyncio.run(exercise())
        with admin.transaction(tenant_id) as cursor:
            cursor.execute(
                """SELECT status, author, draft_version_id
                   FROM agent_proposals WHERE tenant_id=%s AND proposal_id=%s""",
                (tenant_id, proposal_id),
            )
            row = cursor.fetchone()
            cursor.execute(
                "SELECT count(*) AS count FROM versions WHERE tenant_id=%s AND project_id=%s",
                (tenant_id, project_id),
            )
            version_count = cursor.fetchone()["count"]
        assert row == {"status": "pending", "author": PRINCIPAL_ID, "draft_version_id": None}
        assert version_count == 1
    finally:
        admin.close()
        if role:
            _drop_restricted_login(role)
