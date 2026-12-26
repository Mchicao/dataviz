use std::cmp::Reverse;
use std::sync::Arc;

use rmcp::model::{Tool, ToolAnnotations};
use serde_json::{Map, Value, json};

use crate::ToolsMode;
use crate::safety::{ToolFailure, contains_sensitive_text};

const DIRECT: [&str; 6] = [
    "inspect_project",
    "analysis_context",
    "analysis_query",
    "preview_operations",
    "request_authoring_proposal",
    "knowledge_search",
];
const AUTHORING: [&str; 2] = ["preview_operations", "request_authoring_proposal"];
const MAX_RESULTS: usize = 3;
const MAX_QUERY_CHARS: usize = 128;

pub(crate) fn compact_tools(all: &[Tool]) -> Vec<Tool> {
    profile_tools(all, ToolsMode::Compact)
}

fn brief_signature(mut tool: Tool) -> Tool {
    let schema = Arc::make_mut(&mut tool.input_schema);
    match tool.name.as_ref() {
        "analysis_context" => {
            if let Some(fields) = schema.get_mut("properties").and_then(Value::as_object_mut) {
                for field in fields.values_mut().filter_map(Value::as_object_mut) {
                    field.remove("description");
                }
            }
            tool.description = Some(
                "Read the semantic schema before planning a query. Omit section for the full model. fields needs entity. Page with next_offset and version_id. See tool_search for constraints."
                    .into(),
            );
        }
        "analysis_query" => {
            schema.remove("oneOf");
            if let Some(fields) = schema.get_mut("properties").and_then(Value::as_object_mut) {
                fields.insert(
                    "query".into(),
                    json!({"type":"object","description":format!("QuerySpec. Example: {}", crate::tasks::batch::QUERY_EXAMPLE)}),
                );
            }
        }
        _ => {}
    }
    tool.output_schema = None;
    tool
}

fn brief_authoring(mut tool: Tool) -> Tool {
    let schema = Arc::make_mut(&mut tool.input_schema);
    if let Some(fields) = schema.get_mut("properties").and_then(Value::as_object_mut) {
        for (key, description) in [
            (
                "semantic_ops",
                "Ops: {kind: add|update|remove, target: entity|filter|metric|parameter|relationship|rls_intent, name, payload?}.",
            ),
            (
                "presentation_ops",
                "Ops: {kind: add|update|remove, target: page|visual, name, page_id?, payload?}; call search_visual_capabilities(intent=...) first and copy its example_operation.",
            ),
            (
                "interaction_ops",
                "Ops: {kind: add|update|remove, target: page|global_filter, name, payload?}.",
            ),
        ] {
            fields.insert(
                key.into(),
                json!({
                    "anyOf": [{"type": "array", "items": {"type": "object"}}, {"type": "null"}],
                    "default": null,
                    "description": description
                }),
            );
        }
    }
    tool
}

pub(crate) fn profile_tools(all: &[Tool], mode: ToolsMode) -> Vec<Tool> {
    let direct: &[&str] = match mode {
        ToolsMode::Compact => &DIRECT,
        ToolsMode::Adaptive => &["analysis_context", "analysis_query"],
        ToolsMode::Code => &[],
        ToolsMode::Full => return all.to_vec(),
    };
    let mut tools: Vec<_> = direct
        .iter()
        .filter_map(|&name| all.iter().find(|tool| tool.name == name).cloned())
        .map(|tool| {
            if mode == ToolsMode::Adaptive {
                brief_signature(tool)
            } else if mode == ToolsMode::Compact && AUTHORING.contains(&tool.name.as_ref()) {
                brief_authoring(tool)
            } else {
                tool
            }
        })
        .collect();
    let mut search = Tool::new(
        "tool_search",
        "Find by name or English/Spanish keywords. Prefer detail=brief; detail=full for constraints. Use action with exact grouped name. For CSV include step names in query (e.g. CSV preview trim rename) for syntax.",
        json!({
            "type": "object",
            "properties": {
                "query": {"type": "string", "minLength": 1, "maxLength": MAX_QUERY_CHARS, "pattern": "\\S"},
                "limit": {"type": "integer", "minimum": 1, "maximum": MAX_RESULTS, "default": MAX_RESULTS},
                "detail":{"type":"string","enum":["index","brief","full"],"default":if mode == ToolsMode::Compact {"full"} else {"brief"}},
                "action":{"type":"string","maxLength":64}
            },
            "required": ["query"],
            "additionalProperties": false
        }).as_object().expect("search schema object").clone(),
    );
    search.annotations = Some(
        ToolAnnotations::new()
            .read_only(true)
            .destructive(false)
            .idempotent(true)
            .open_world(false),
    );
    let mut call = Tool::new(
        "tool_call",
        "Use names and arguments from tool_search. Check target permissions first. Calls can change or delete data.",
        json!({
            "type": "object",
            "properties": {
                "name": {"type": "string", "minLength": 1, "maxLength": 128, "pattern": "^[a-z][a-z0-9_]*$"},
                "arguments": {"type": "object"}
            },
            "required": ["name", "arguments"],
            "additionalProperties": false
        }).as_object().expect("call schema object").clone(),
    );
    call.annotations = Some(
        ToolAnnotations::new()
            .read_only(false)
            .destructive(true)
            .idempotent(false)
            .open_world(false),
    );
    let mut chain = crate::service::chain::tool();
    if matches!(mode, ToolsMode::Adaptive | ToolsMode::Code) {
        chain.description = Some(format!("{} Workspace, refresh and runtime steps return summaries; use a single call for full detail.", chain.description.as_deref().unwrap_or_default()).into());
    }
    if mode == ToolsMode::Code {
        call.description = Some(format!("Prefer steps for reads: batch independent AND dependent reads together. {} For all other actions use name + arguments instead (may write/delete; check tool_search).",chain.description.as_deref().unwrap_or_default()).into());
        let schema = Arc::make_mut(&mut call.input_schema);
        schema.remove("required");
        schema["properties"].as_object_mut().unwrap().extend(
            chain.input_schema["properties"]
                .as_object()
                .unwrap()
                .clone(),
        );
        schema.insert("oneOf".into(),json!([
            {"required":["name","arguments"],"not":{"anyOf":[{"required":["steps"]},{"required":["return"]},{"required":["parallel"]},{"required":["continue_on_error"]}]}},
            {"required":["steps"],"not":{"anyOf":[{"required":["name"]},{"required":["arguments"]}]}}
        ]));
        tools.extend([search, call]);
    } else {
        tools.extend([search, call, chain]);
    }
    tools
}

fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter_map(|word| {
            Some(match word {
                "" | "a" | "the" | "of" | "for" | "de" | "del" | "el" | "la" | "los" | "las"
                | "un" | "una" | "para" => return None,
                "bookmarks" | "marcador" | "marcadores" | "favoritos" => "bookmark",
                "workspaces" | "espacio" | "espacios" | "área" | "áreas" => "workspace",
                "projects" | "proyecto" | "proyectos" => "project",
                "importar" | "importación" => "import",
                "exportar" | "exportación" => "export",
                "comparar" | "comparación" => "compare",
                "indexar" | "reindexar" => "index",
                "programar" => "schedule",
                "roles" | "rol" => "role",
                "miembros" | "miembro" | "members" | "usuario" | "usuarios" | "user" | "users" => {
                    "member"
                }
                "conectar" => "connect",
                "cancelar" => "cancel",
                "ejecutar" => "run",
                "acceso" | "permisos" | "permissions" => "access",
                "versions" | "versiones" | "versión" | "historial" | "history" => "version",
                "semantics" | "semántica" | "semantica" | "semántico" | "semantico" => "semantic",
                "fields" | "campo" | "campos" => "field",
                "visuals" | "visuales" | "visualización" | "visualizaciones" | "gráfico"
                | "gráficos" | "chart" | "charts" => "visual",
                "connectors" | "conector" | "conectores" => "connector",
                "sources" | "fuente" | "fuentes" | "origen" | "orígenes" => "source",
                "actualización" | "actualizacion" | "actualizaciones" | "refresco" => "refresh",
                "schedules" | "programación" | "programacion" | "programaciones" | "programada"
                | "programadas" => "schedule",
                "runs" | "ejecuciones" => "run",
                "jobs" | "tarea" | "tareas" | "trabajo" | "trabajos" => "job",
                "estado" | "state" => "status",
                "ejecución" | "ejecucion" => "runtime",
                "conocimiento" => "knowledge",
                "assets" | "activo" | "activos" => "asset",
                "documents" | "docs" | "documento" | "documentos" => "document",
                "metrics" | "métrica" | "métricas" | "metrica" | "metricas" => "metric",
                "análisis" | "analisis" => "analysis",
                "preguntar" | "pregunta" => "ask",
                "consulta" | "consultar" | "consultas" | "queries" => "query",
                "lotes" | "lote" | "simultáneas" | "simultaneas" => "batch",
                "invitación" | "invitacion" | "invitaciones" | "invitations" => "invitation",
                "conexión" | "conexion" | "conexiones" | "connections" => "connection",
                "vídeos" | "vídeo" | "videos" | "video" | "subtítulos" => "motion",
                "publicar" | "publicación" | "publicacion" | "publicaciones" => "publication",
                "solicitar" | "solicitud" => "request",
                "revisar" => "review",
                "approve" | "approving" | "aprobar" | "aprobación" | "aprobacion" | "authorize"
                | "autorizar" | "confirm" | "confirmar" | "activate" | "activar" | "activación" => {
                    "approval"
                }
                "revertir" | "reversión" | "reversion" => "rollback",
                "transformar" | "preparar" | "filtrar" | "unpivot" | "pivot" => "transform",
                "pasos" | "steps" => "step",
                "receta" => "recipe",
                "reemplazar" | "reimportar" => "reimport",
                "snapshots" | "instantánea" | "instantáneas" => "snapshot",
                "influencer" | "influyentes" | "influenciadores" => "influencers",
                "descomposición" | "descomposicion" => "decomposition",
                "autoría" | "autoria" | "edición" | "edicion" => "authoring",
                "operations" | "operación" | "operaciones" => "operation",
                "proposals" | "propuesta" | "propuestas" | "propose" | "proponer" => "proposal",
                "dashboards" | "tablero" | "tableros" | "panel" => "dashboard",
                "listar" | "lista" => "list",
                "buscar" | "búsqueda" => "search",
                "obtener" | "leer" => "get",
                "crear" | "guardar" | "save" => "create",
                "actualizar" | "editar" => "update",
                "compartir" => "share",
                "eliminar" | "borrar" | "remove" => "delete",
                "validar" => "validate",
                "previsualizar" => "preview",
                "primera" | "primero" => "first",
                "página" | "pagina" | "páginas" | "paginas" | "pages" => "page",
                "informe" | "reporte" => "report",
                "resultado" | "resultados" => "results",
                "filas" | "row" => "rows",
                "efectivos" | "efectivo" => "effective",
                "renombrar" => "rename",
                "columna" | "columnas" | "columns" => "column",
                other => other,
            })
        })
}

fn relevance(tool: &Tool, terms: &[&str]) -> Option<(usize, usize)> {
    let title = tool
        .title
        .as_deref()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let description = tool
        .description
        .as_deref()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let mut hits = 0;
    let mut score = 0;
    for &term in terms {
        let weight = if words(&tool.name).any(|word| word == term) {
            4
        } else if words(&title).any(|word| word == term) {
            2
        } else if words(&description).any(|word| word == term) {
            1
        } else {
            continue;
        };
        hits += 1;
        score += weight;
    }
    (hits > 0).then_some((hits, score))
}

fn describe(
    tool: &Tool,
    detail: &str,
    action: Option<&str>,
    terms: &[&str],
) -> Result<Value, ToolFailure> {
    if detail == "full" {
        let mut definition = json!(tool);
        if let Some(action) = action {
            definition["inputSchema"] = crate::tasks::action_schema(&tool.name, action)?;
        }
        return Ok(definition);
    }
    let hints = tool.annotations.as_ref();
    let mut view = json!({"name":tool.name,"readOnly":hints.and_then(|a| a.read_only_hint)==Some(true),
        "destructive":hints.and_then(|a|a.destructive_hint)!=Some(false)});
    if detail == "index" {
        view["title"] = json!(tool.title);
    } else {
        view["description"] = json!(tool.description);
        if let Some(actions) = crate::tasks::signatures(&tool.name, action, terms)? {
            view["actions"] = actions;
        } else {
            view["inputSchema"] = json!(tool.input_schema);
        }
    }
    Ok(view)
}

pub(crate) fn search(
    all: &[Tool],
    args: &Map<String, Value>,
    mode: ToolsMode,
) -> Result<Value, ToolFailure> {
    if args
        .keys()
        .any(|key| !matches!(key.as_str(), "query" | "limit" | "detail" | "action"))
    {
        return Err(ToolFailure::invalid_argument(
            "Expected query, limit, detail (index, brief or full) or action.",
        ));
    }
    let query = args
        .get("query")
        .and_then(Value::as_str)
        .filter(|text| {
            text.chars().nth(MAX_QUERY_CHARS).is_none()
                && !text.trim().is_empty()
                && !text.contains(char::is_control)
                && !contains_sensitive_text(text)
        })
        .ok_or_else(|| {
            ToolFailure::invalid_argument("Expected a nonblank search query up to 128 characters.")
        })?
        .trim()
        .to_lowercase();
    let limit = match args.get("limit") {
        None => MAX_RESULTS,
        Some(value) => value
            .as_u64()
            .filter(|&limit| limit > 0)
            .ok_or_else(|| ToolFailure::invalid_argument("limit must be an integer from 1 to 3."))?
            .min(MAX_RESULTS as u64) as usize,
    };
    let detail = match args.get("detail") {
        None if mode == ToolsMode::Compact && !args.contains_key("action") => "full",
        None => "brief",
        Some(Value::String(s)) if matches!(s.as_str(), "index" | "brief" | "full") => s,
        _ => {
            return Err(ToolFailure::invalid_argument(
                "detail must be index, brief or full.",
            ));
        }
    };
    let action = match args.get("action") {
        None => None,
        Some(Value::String(s)) if detail != "index" && !s.is_empty() && s.len() <= 64 => {
            Some(s.as_str())
        }
        _ => {
            return Err(ToolFailure::invalid_argument(
                "Use action with brief or full detail and an exact tool name.",
            ));
        }
    };
    let business = all.iter().filter(|tool| {
        !matches!(
            tool.name.as_ref(),
            "tool_search" | "tool_call" | "tool_chain"
        )
    });
    if let Some(tool) = business.clone().find(|tool| tool.name == query.as_str()) {
        return Ok(json!({"tools": [describe(tool,detail,action,&[])?]}));
    }
    if action.is_some() {
        return Err(ToolFailure::invalid_argument(
            "Use an exact tool name with action.",
        ));
    }
    let keywords = query
        .replace("vistas guardadas", "bookmarks")
        .replace("vista guardada", "bookmark")
        .replace("saved views", "bookmarks")
        .replace("saved view", "bookmark")
        .replace("espacios de trabajo", "workspaces")
        .replace("espacio de trabajo", "workspace")
        .replace("áreas de trabajo", "workspaces")
        .replace("área de trabajo", "workspace")
        .replace(" de datos", "");
    let terms: Vec<_> = words(&keywords).collect();
    if terms.is_empty() || matches!(query.as_str(), "tool_search" | "tool_call" | "tool_chain") {
        return Ok(json!({"tools": []}));
    }
    let mut matches: Vec<_> = business
        .filter_map(|tool| relevance(tool, &terms).map(|score| (Reverse(score), tool)))
        .collect();
    matches.sort_unstable_by_key(|&(score, tool)| {
        (
            score,
            DIRECT.contains(&tool.name.as_ref()),
            !tool.name.ends_with("_list"),
            tool.annotations
                .as_ref()
                .and_then(|hints| hints.read_only_hint)
                != Some(true),
            tool.name.matches('_').count(),
            tool.name.as_ref(),
        )
    });
    let best = matches
        .first()
        .map(|(Reverse((hits, _)), _)| *hits)
        .unwrap_or(0);
    let tools: Vec<_> = matches
        .into_iter()
        .take_while(|(Reverse((hits, _)), _)| *hits == best)
        .take(limit)
        .map(|(_, tool)| describe(tool, detail, None, &terms))
        .collect::<Result<_, _>>()?;
    Ok(json!({"tools": tools}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::DataVizMcpService;

    fn lookup(all: &[Tool], args: Value) -> Result<Value, ToolFailure> {
        search(
            all,
            args.as_object().expect("arguments object"),
            ToolsMode::Compact,
        )
    }

    #[test]
    fn compact_catalog_keeps_original_tools_in_fixed_order_and_declares_wrapper_risks() {
        let mut all = DataVizMcpService::tools();
        all.reverse();
        let compact = compact_tools(&all);
        assert_eq!(compact.len(), 9);
        for (tool, name) in compact.iter().zip(DIRECT) {
            let original = all.iter().find(|t| t.name == name).unwrap();
            if AUTHORING.contains(&name) {
                let briefed = brief_authoring(original.clone());
                assert_eq!(tool, &briefed, "{name}");
            } else {
                assert_eq!(tool, original, "{name}");
            }
        }
        let search = &compact[6];
        assert_eq!(search.name, "tool_search");
        assert_eq!(search.input_schema["additionalProperties"], false);
        assert_eq!(search.input_schema["required"], json!(["query"]));
        assert_eq!(
            search.input_schema["properties"]["limit"],
            json!({"type":"integer","minimum":1,"maximum":3,"default":3})
        );
        assert_eq!(
            search.annotations.as_ref().unwrap().read_only_hint,
            Some(true)
        );
        let call = &compact[7];
        assert_eq!(call.name, "tool_call");
        assert_eq!(call.input_schema["additionalProperties"], false);
        assert_eq!(call.input_schema["required"], json!(["name", "arguments"]));
        assert_eq!(
            call.input_schema["properties"]["arguments"]["type"],
            "object"
        );
        let hints = call.annotations.as_ref().unwrap();
        assert_eq!(hints.read_only_hint, Some(false));
        assert_eq!(hints.destructive_hint, Some(true));
        assert_eq!(hints.idempotent_hint, Some(false));
    }

    #[test]
    fn adaptive_catalog_is_bounded_and_search_restores_full_definitions() {
        let all = DataVizMcpService::tools();
        let adaptive = profile_tools(&all, ToolsMode::Adaptive);
        assert!(serde_json::to_vec(&adaptive).unwrap().len() < 6000);
        for name in ["analysis_context", "analysis_query"] {
            let original = all.iter().find(|tool| tool.name == name).unwrap();
            let advertised = adaptive.iter().find(|tool| tool.name == name).unwrap();
            assert_ne!(advertised, original);
            assert_eq!(advertised.annotations, original.annotations);
            assert_eq!(advertised.input_schema["additionalProperties"], false);
            assert_eq!(
                advertised.input_schema["required"],
                original.input_schema["required"]
            );
            let keys = |tool: &Tool| -> Vec<String> {
                tool.input_schema["properties"]
                    .as_object()
                    .unwrap()
                    .keys()
                    .cloned()
                    .collect()
            };
            assert_eq!(keys(advertised), keys(original));
            let args = json!({"query": name, "detail": "full"});
            let found = search(&all, args.as_object().unwrap(), ToolsMode::Adaptive).unwrap();
            assert_eq!(found, json!({"tools": [original]}));
        }
    }

    #[test]
    fn compact_authoring_tools_keep_the_brief_and_search_restores_typed_operations() {
        let all = DataVizMcpService::tools();
        let compact = compact_tools(&all);
        for name in AUTHORING {
            let original = all.iter().find(|tool| tool.name == name).unwrap();
            let advertised = compact.iter().find(|tool| tool.name == name).unwrap();
            assert_ne!(advertised, original);
            let mut restored = advertised.clone();
            let schema = Arc::make_mut(&mut restored.input_schema);
            schema["properties"] = original.input_schema["properties"].clone();
            assert_eq!(restored, *original);
            let typed = &original.input_schema["properties"];
            let brief = &advertised.input_schema["properties"];
            let keys = |properties: &Value| -> Vec<String> {
                properties.as_object().unwrap().keys().cloned().collect()
            };
            assert_eq!(keys(typed), keys(brief));
            for key in ["semantic_ops", "presentation_ops", "interaction_ops"] {
                assert_eq!(
                    brief[key]["anyOf"],
                    json!([{"type": "array", "items": {"type": "object"}}, {"type": "null"}])
                );
                assert_eq!(brief[key]["default"], Value::Null);
                let description = brief[key]["description"].as_str().unwrap();
                let fields = &typed[key]["anyOf"][0]["items"]["properties"];
                for field in ["kind", "target"] {
                    for value in fields[field]["enum"].as_array().unwrap() {
                        assert!(
                            description.contains(value.as_str().unwrap()),
                            "{name} {key} {field}"
                        );
                    }
                }
                if key == "presentation_ops" {
                    assert!(description.contains("search_visual_capabilities(intent=...)"));
                    assert!(description.contains("page_id?"));
                    assert_eq!(fields["page_id"], json!({"type": ["string", "null"]}));
                }
                let found = lookup(&all, json!({"query": name, "detail": "full"})).unwrap();
                assert_eq!(found, json!({"tools": [original]}));
            }
        }
    }

    #[test]
    fn exact_lookup_round_trips_every_definition_and_excludes_wrappers() {
        let mut all = DataVizMcpService::tools();
        for tool in &all {
            assert_eq!(
                lookup(&all, json!({"query": tool.name})).unwrap(),
                json!({"tools":[tool]})
            );
        }
        all.extend(compact_tools(&all).into_iter().skip(6));
        for query in ["tool_search", "tool_call", "tool_chain", "unknown_xyz"] {
            assert_eq!(
                lookup(&all, json!({"query": query})).unwrap(),
                json!({"tools":[]})
            );
        }
    }

    #[test]
    fn keyword_search_is_bounded_and_independent_of_catalog_order() {
        let mut all = DataVizMcpService::tools();
        let result = lookup(&all, json!({"query":"bookmarks"})).unwrap();
        assert_eq!(result["tools"].as_array().unwrap().len(), 1);
        assert_eq!(result["tools"][0]["name"], "manage_bookmarks");
        assert_eq!(
            lookup(&all, json!({"query":"analysis"})).unwrap()["tools"]
                .as_array()
                .unwrap()
                .len(),
            3
        );
        all.reverse();
        assert_eq!(lookup(&all, json!({"query":"Marcadores"})).unwrap(), result);
        for (query, expected) in [
            ("compartir marcador", "manage_bookmarks"),
            ("editar vista guardada", "manage_bookmarks"),
            ("list saved views", "manage_bookmarks"),
            ("crear un tablero", "analysis_propose_dashboard"),
            ("delete bookmark", "manage_bookmarks"),
            ("espacios de trabajo", "workspace_explorer"),
            ("actualización programada", "refresh_monitor"),
            ("métricas", "knowledge_assets"),
            ("crear proyecto", "manage_projects"),
            ("importar tableau", "import_dashboard"),
            ("exportar tablero", "export_dashboard"),
            ("comparar versiones", "versions"),
            ("indexar documento", "manage_knowledge"),
            ("fuentes de datos", "tabular_sources_list"),
            ("descomposición", "analysis_decomposition"),
            ("primera página del informe", "runtime_state_get"),
            ("CSV preview rename column", "manage_data_sources"),
            ("migrated database", "migrated_connections"),
            ("conexiones", "inspect_connections"),
            ("permissions effective role", "inspect_permissions"),
            ("import job status", "job_status_get"),
            ("change member role", "manage_members"),
            ("cambiar rol de usuario", "manage_members"),
            ("sources dataset rows count", "tabular_sources_list"),
            ("aprobar publicación", "manage_publication"),
            ("activate publication", "manage_publication"),
        ] {
            let found = lookup(&all, json!({"query":query,"limit":1})).unwrap();
            assert_eq!(found["tools"].as_array().unwrap().len(), 1, "{query}");
            assert_eq!(found["tools"][0]["name"], expected, "{query}");
        }
    }

    #[test]
    fn malformed_queries_and_limits_fail_closed() {
        assert!(lookup(&[], json!({"query":"version","limit":50})).is_ok());
        for args in [
            json!({}),
            json!({"query":null}),
            json!({"query":"   "}),
            json!({"query":"a\nb"}),
            json!({"query":"x".repeat(129)}),
            json!({"query":"bookmarks","extra":true}),
        ] {
            assert_eq!(lookup(&[], args).unwrap_err().code, "MCP_INVALID_ARGUMENT");
        }
        for limit in [json!(0), json!(-1), json!(1.5), json!("2"), Value::Null] {
            assert_eq!(
                lookup(&[], json!({"query":"version","limit":limit}))
                    .unwrap_err()
                    .code,
                "MCP_INVALID_ARGUMENT"
            );
        }
    }
}
