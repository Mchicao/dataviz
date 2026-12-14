
from __future__ import annotations

import shutil
import tempfile
from collections.abc import Iterator
from dataclasses import dataclass
from pathlib import Path

from core import rust_core_pbi_analyzers as rust_analyzers
from core.compilers.ast_render_plan import SourceASTCompilation, compile_source_ast
from core.compilers.pbip import PBIPAdapter, PBIPProject
from core.contracts.source_ast import SourceAST, SourceNode
from core.importers.tableau import TableauImporter, open_tableau_package


class SourceSecurityPolicyError(ValueError):
    pass


def _walk_source_nodes(node: SourceNode) -> Iterator[SourceNode]:
    yield node
    for child in node.children:
        yield from _walk_source_nodes(child)


def source_security_nodes(source_ast: SourceAST) -> tuple[SourceNode, ...]:
    return rust_analyzers.dispatch(
        "migration_pipeline_security_nodes", lambda: _source_security_nodes_python(source_ast),
        lambda: _source_security_nodes_rust(source_ast),
    )


def _source_security_nodes_python(source_ast: SourceAST) -> tuple[SourceNode, ...]:
    return tuple(
        node
        for node in _walk_source_nodes(source_ast.root)
        if node.origin_tag == "security_role" or bool(node.attributes.get("security_policy"))
    )


def _source_security_nodes_rust(source_ast: SourceAST) -> tuple[SourceNode, ...]:
    nodes = [source_ast.root]
    payload = []
    protected = set()
    for node in nodes:
        first = len(nodes)
        if first + len(node.children) > rust_analyzers.MAX_NODES:
            raise rust_analyzers.RustCorePbiAnalyzersError("Source security node budget exceeded.")
        nodes.extend(node.children)
        role = node.origin_tag == "security_role"
        policy = not role and bool(node.attributes.get("security_policy"))
        if role or policy:
            protected.add(len(payload))
        payload.append({
            "tag": node.origin_tag, "policy": policy,
            "children": list(range(first, len(nodes))),
        })
    indices = rust_analyzers.result_as(
        rust_analyzers.execute("migration_pipeline_security_nodes", {"nodes": payload}), list
    )
    if (
        any(type(index) is not int for index in indices)
        or len(indices) != len(protected) or set(indices) != protected
    ):
        raise rust_analyzers.RustCorePbiAnalyzersError("Invalid source security node selection.")
    return tuple(nodes[index] for index in indices)


def reject_untranslated_source_security(source_ast: SourceAST) -> None:
    if source_security_nodes(source_ast):
        raise SourceSecurityPolicyError(
            "The source contains a security policy that requires manual review before migration."
        )


def reject_untranslated_tableau_security(source_path: str | Path) -> None:
    reject_untranslated_source_security(TableauImporter(source_path).import_ast())


@dataclass(frozen=True)
class MigrationResult:

    source_ast: SourceAST
    compilation: SourceASTCompilation
    pbip_project: PBIPProject
    output_dir: Path


def write_pbip_project(project: PBIPProject, output_dir: str | Path) -> Path:
    destination = Path(output_dir).resolve()
    if destination.exists():
        raise FileExistsError(destination)
    destination.parent.mkdir(parents=True, exist_ok=True)
    staging = Path(tempfile.mkdtemp(prefix=f".{destination.name}.staging-", dir=destination.parent))
    try:
        for artifact in project.files:
            relative_path = Path(artifact.relative_path)
            target = (staging / relative_path).resolve()
            if relative_path.is_absolute() or staging not in target.parents:
                raise ValueError(f"PBIP artifact escapes destination: {artifact.relative_path}")
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_text(artifact.content, encoding="utf-8")
        if destination.exists():
            raise FileExistsError(destination)
        staging.rename(destination)
    except BaseException:
        shutil.rmtree(staging)
        raise
    return destination


def migrate_tableau_to_pbip(
    source_path: str | Path,
    output_dir: str | Path,
    *,
    display_name: str | None = None,
    workspace_root: str | Path | None = None,
) -> MigrationResult:
    from core.materialize_tableau import materialize_tableau_datasets

    with open_tableau_package(source_path) as package:
        source_ast = TableauImporter(source_path, workspace_root=workspace_root).import_package(
            package
        )
        reject_untranslated_source_security(source_ast)
        compilation = compile_source_ast(source_ast)
        datasets = materialize_tableau_datasets(source_ast, package)
        adapter = PBIPAdapter(
            datasets=datasets,
            origin="tableau",
            presentation=compilation.presentation_ir,
            interaction=compilation.interaction_ir,
            display_name=display_name or Path(source_path).stem,
        )
        project = adapter.build_project(compilation.semantic_model)
    destination = write_pbip_project(project, output_dir)
    return MigrationResult(source_ast, compilation, project, destination)

__all__ = [
    "MigrationResult",
    "SourceSecurityPolicyError",
    "migrate_tableau_to_pbip",
    "reject_untranslated_source_security",
    "reject_untranslated_tableau_security",
    "source_security_nodes",
    "write_pbip_project",
]
