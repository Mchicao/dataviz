use std::collections::HashSet;
use std::sync::Arc;

use async_trait::async_trait;
use dataviz_pycompat::{casefold, strip};
use dataviz_service_core::ServiceResult;
use dataviz_service_migration::{
    errors::migration_input_error,
    ports::{SourceAstCompilation, SourceAstCompiler},
    source_ast::SourceAst,
};
use serde_json::Value;

pub struct PageSelectingCompiler {
    inner: Arc<dyn SourceAstCompiler>,
    pages: Vec<String>,
}

impl PageSelectingCompiler {
    pub fn new(inner: Arc<dyn SourceAstCompiler>, pages: &[String]) -> ServiceResult<Self> {
        requested_keys(pages)?;
        Ok(Self {
            inner,
            pages: pages.to_vec(),
        })
    }
}

#[async_trait]
impl SourceAstCompiler for PageSelectingCompiler {
    async fn compile_source_ast(
        &self,
        source_ast: &SourceAst,
    ) -> ServiceResult<SourceAstCompilation> {
        let mut compilation = self.inner.compile_source_ast(source_ast).await?;
        filter_compilation(&mut compilation, &self.pages)?;
        Ok(compilation)
    }
}

pub fn filter_compilation(
    compilation: &mut SourceAstCompilation,
    pages: &[String],
) -> ServiceResult<()> {
    let keys = requested_keys(pages)?;
    let selection = Selection::resolve(compilation, &keys, pages)?;
    if let Some(presentation_pages) = array_mut(&mut compilation.presentation_ir, "pages") {
        presentation_pages.retain(|page| page_matches(page, &keys));
    }
    selection.filter_interaction_ir(&mut compilation.interaction_ir);
    selection.filter_render_plan(&mut compilation.render_plan);
    selection.filter_semantic_model(&mut compilation.semantic_model);
    Ok(())
}

fn page_key(name: &str) -> String {
    strip(&casefold(name)).to_owned()
}

fn requested_keys(pages: &[String]) -> ServiceResult<Vec<String>> {
    if pages.is_empty() {
        return Err(migration_input_error(
            "PAGES",
            "Page selection requires at least one page name.",
        ));
    }
    let mut keys: Vec<String> = Vec::with_capacity(pages.len());
    for page in pages {
        let key = page_key(page);
        if key.is_empty() {
            return Err(migration_input_error(
                "PAGES",
                "Page names must not be blank.",
            ));
        }
        if !keys.contains(&key) {
            keys.push(key);
        }
    }
    Ok(keys)
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or("")
}

fn items<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    value
        .get(key)
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

fn array_mut<'a>(value: &'a mut Value, key: &str) -> Option<&'a mut Vec<Value>> {
    value.get_mut(key).and_then(Value::as_array_mut)
}

fn page_matches(page: &Value, keys: &[String]) -> bool {
    let name = text(page, "name");
    let story = name.rsplit_once("::point_").map(|(story, _)| story);
    [Some(name), Some(text(page, "display_name")), story]
        .into_iter()
        .flatten()
        .any(|name| keys.contains(&page_key(name)))
}

struct Selection {
    pages: HashSet<String>,
    visuals: HashSet<String>,
}

impl Selection {
    fn resolve(
        compilation: &SourceAstCompilation,
        keys: &[String],
        requested: &[String],
    ) -> ServiceResult<Self> {
        let all_pages = items(&compilation.presentation_ir, "pages");
        let matched: Vec<&Value> = all_pages
            .iter()
            .filter(|page| page_matches(page, keys))
            .collect();
        if matched.is_empty() {
            let wanted: Vec<&str> = requested.iter().map(|name| strip(name)).collect();
            let available: Vec<&str> = all_pages.iter().map(|page| text(page, "name")).collect();
            return Err(migration_input_error(
                "PAGES",
                format!(
                    "None of the requested pages exist in the workbook: {}. Available pages: {}.",
                    wanted.join(", "),
                    if available.is_empty() {
                        "(none)".to_owned()
                    } else {
                        available.join(", ")
                    }
                ),
            ));
        }
        let pages: HashSet<String> = matched
            .iter()
            .map(|page| text(page, "page_id").to_owned())
            .collect();
        let mut visuals: HashSet<String> = matched
            .iter()
            .flat_map(|page| items(page, "visuals"))
            .map(|visual| text(visual, "visual_id").to_owned())
            .collect();
        visuals.extend(
            items(&compilation.render_plan, "visuals")
                .iter()
                .filter(|visual| pages.contains(text(visual, "page")))
                .map(|visual| text(visual, "name").to_owned()),
        );
        Ok(Self { pages, visuals })
    }

    fn has_visual(&self, id: &str) -> bool {
        self.visuals.contains(id)
    }

    fn page_is_dangling(&self, value: &Value, key: &str) -> bool {
        value
            .get(key)
            .and_then(Value::as_str)
            .is_some_and(|page| !page.is_empty() && !self.pages.contains(page))
    }

    fn retain_targets(&self, rule: &mut Value) -> bool {
        let Some(targets) = array_mut(rule, "target_visual_ids") else {
            return true;
        };
        if targets.is_empty() {
            return true;
        }
        targets.retain(|target| target.as_str().is_some_and(|id| self.has_visual(id)));
        !targets.is_empty()
    }

    fn filter_interaction_ir(&self, interaction: &mut Value) {
        if let Some(filters) = array_mut(interaction, "global_filters") {
            filters.retain_mut(|filter| self.retain_targets(filter));
        }
        let Some(pages) = array_mut(interaction, "pages") else {
            return;
        };
        pages.retain(|page| self.pages.contains(text(page, "page_id")));
        for page in pages {
            self.filter_interaction_page(page);
        }
    }

    fn filter_interaction_page(&self, page: &mut Value) {
        if let Some(selections) = array_mut(page, "selections") {
            selections.retain(|selection| self.has_visual(text(selection, "source_visual_id")));
        }
        if let Some(filters) = array_mut(page, "filters") {
            filters.retain_mut(|filter| self.retain_targets(filter));
        }
        if let Some(rules) = array_mut(page, "cross_filters") {
            rules.retain_mut(|rule| {
                self.has_visual(text(rule, "source_visual_id")) && self.retain_targets(rule)
            });
        }
        if let Some(drills) = array_mut(page, "drills") {
            drills.retain(|drill| self.has_visual(text(drill, "target_visual_id")));
            for drill in drills {
                if self.page_is_dangling(drill, "drill_through_page_id") {
                    drill["drill_through_page_id"] = Value::Null;
                }
            }
        }
        if let Some(tooltips) = array_mut(page, "tooltips") {
            tooltips.retain(|tooltip| self.has_visual(text(tooltip, "source_visual_id")));
            for tooltip in tooltips {
                if self.page_is_dangling(tooltip, "target_page_id") {
                    tooltip["target_page_id"] = Value::Null;
                }
            }
        }
        if let Some(navigations) = array_mut(page, "navigations") {
            navigations.retain(|navigation| {
                let trigger = text(navigation, "trigger_source_id");
                (trigger.is_empty() || self.has_visual(trigger))
                    && (navigation["kind"] == "bookmark"
                        || !self.page_is_dangling(navigation, "target_page_id"))
            });
        }
    }

    fn filter_render_plan(&self, plan: &mut Value) {
        if let Some(visuals) = array_mut(plan, "visuals") {
            visuals.retain(|visual| self.has_visual(text(visual, "name")));
        }
        if let Some(interactions) = array_mut(plan, "interactions") {
            interactions.retain(|interaction| {
                let target = text(interaction, "target");
                self.has_visual(text(interaction, "source"))
                    && (self.has_visual(target) || self.pages.contains(target))
            });
        }
        if let Some(contracts) = plan
            .get_mut("metadata")
            .and_then(|metadata| array_mut(metadata, "navigation_contracts"))
        {
            contracts.retain(|contract| self.pages.contains(text(contract, "page_id")));
        }
    }

    fn filter_semantic_model(&self, model: &mut Value) {
        let Some(filters) = array_mut(model, "filters") else {
            return;
        };
        filters.retain_mut(|filter| {
            let Some(scopes) = array_mut(filter, "applies_to") else {
                return true;
            };
            if scopes.is_empty() {
                return true;
            }
            scopes.retain(|scope| match scope.as_str() {
                Some(entry) => entry
                    .strip_prefix("visual:")
                    .is_none_or(|id| self.has_visual(id)),
                None => true,
            });
            !scopes.is_empty()
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dataviz_service_core::ServiceError;
    use dataviz_service_migration::source_ast::SourceNode;
    use serde_json::{Map, json};

    fn visual(page: &str, name: &str) -> Value {
        json!({"name": name, "page": page, "kind": "bar", "query": null})
    }

    fn sample() -> SourceAstCompilation {
        SourceAstCompilation {
            semantic_model: json!({
                "entities": [{"name": "Sales", "fields": [{"name": "Region"}]}],
                "metrics": [{"name": "Total"}],
                "provenance": {"origin": "tableau"},
                "security": {"rules": [{"name": "rls"}]},
                "filters": [
                    {"name": "Main::Overview::filter_0", "applies_to": ["visual:Main::Overview"]},
                    {"name": "Detail::filter_0", "applies_to": ["visual:Detail"]},
                    {"name": "mixed", "applies_to": ["visual:Detail", "visual:Main::Overview"]},
                    {"name": "global", "applies_to": []},
                    {"name": "entity", "applies_to": ["entity:Sales"]},
                ],
            }),
            capability_report: json!({"capabilities": []}),
            presentation_ir: json!({
                "doc_id": "Book",
                "pages": [
                    {"page_id": "Main", "name": "Main", "display_name": "Main",
                     "visuals": [{"visual_id": "Main::Overview"}, {"visual_id": "Main::slicer"}]},
                    {"page_id": "Résumé", "name": "Résumé", "display_name": "Résumé",
                     "visuals": [{"visual_id": "Résumé"}]},
                    {"page_id": "Straße", "name": "Straße", "display_name": "Straße",
                     "visuals": [{"visual_id": "Straße"}]},
                    {"page_id": "Detail", "name": "Detail", "display_name": "Detail",
                     "visuals": [{"visual_id": "Detail"}]},
                ],
            }),
            interaction_ir: json!({
                "doc_id": "Book",
                "global_filters": [
                    {"filter_id": "everywhere", "target_visual_ids": []},
                    {"filter_id": "detail-only", "target_visual_ids": ["Detail"]},
                    {"filter_id": "split", "target_visual_ids": ["Detail", "Main::Overview"]},
                ],
                "pages": [
                    {
                        "page_id": "Main",
                        "selections": [
                            {"selection_id": "keep", "source_visual_id": "Main::Overview"},
                            {"selection_id": "drop", "source_visual_id": "Detail"},
                        ],
                        "filters": [
                            {"filter_id": "page", "scope": "page", "target_visual_ids": []},
                            {"filter_id": "slicer", "scope": "page",
                             "target_visual_ids": ["Main::Overview", "Detail"]},
                            {"filter_id": "remote", "scope": "page", "target_visual_ids": ["Detail"]},
                        ],
                        "cross_filters": [
                            {"rule_id": "local", "source_visual_id": "Main::Overview",
                             "target_visual_ids": ["Main::slicer", "Detail"]},
                            {"rule_id": "outbound", "source_visual_id": "Main::Overview",
                             "target_visual_ids": ["Detail"]},
                            {"rule_id": "inbound", "source_visual_id": "Detail",
                             "target_visual_ids": ["Main::Overview"]},
                        ],
                        "drills": [
                            {"drill_id": "d1", "target_visual_id": "Main::Overview",
                             "drill_through_page_id": "Detail"},
                            {"drill_id": "d2", "target_visual_id": "Main::Overview",
                             "drill_through_page_id": "Main"},
                            {"drill_id": "d3", "target_visual_id": "Detail",
                             "drill_through_page_id": null},
                        ],
                        "tooltips": [
                            {"tooltip_id": "t1", "source_visual_id": "Main::Overview",
                             "target_page_id": "Detail"},
                            {"tooltip_id": "t2", "source_visual_id": "Detail", "target_page_id": null},
                        ],
                        "navigations": [
                            {"action_id": "n1", "trigger_source_id": "Main::Overview",
                             "target_page_id": "Detail"},
                            {"action_id": "n2", "trigger_source_id": "Main::Overview",
                             "target_page_id": "Main"},
                            {"action_id": "n3", "trigger_source_id": "Main::Overview",
                             "target_page_id": null, "target_url": "example.test"},
                            {"action_id":"saved", "kind":"bookmark", "trigger_source_id":"Main::Overview", "target_page_id":"Detail"},
                        ],
                    },
                    {"page_id": "Résumé", "selections": [], "filters": [], "cross_filters": [],
                     "drills": [], "tooltips": [], "navigations": []},
                    {"page_id": "Straße", "selections": [], "filters": [], "cross_filters": [],
                     "drills": [], "tooltips": [], "navigations": []},
                    {"page_id": "Detail", "selections": [], "filters": [], "cross_filters": [],
                     "drills": [], "tooltips": [], "navigations": []},
                ],
            }),
            render_plan: json!({
                "visuals": [
                    visual("Main", "Main::Overview"),
                    visual("Main", "Main::slicer"),
                    visual("Résumé", "Résumé"),
                    visual("Straße", "Straße"),
                    visual("Detail", "Detail"),
                ],
                "interactions": [
                    {"name": "a", "source": "Main::slicer", "target": "Main::Overview", "kind": "filter"},
                    {"name": "b", "source": "Main::slicer", "target": "Detail", "kind": "filter"},
                    {"name": "c", "source": "Detail", "target": "Main::Overview", "kind": "highlight"},
                    {"name": "d", "source": "Main::Overview", "target": "Main", "kind": "page_navigation"},
                    {"name": "e", "source": "Main::Overview", "target": "Detail", "kind": "page_navigation"},
                ],
                "metadata": {
                    "navigation_contracts": [
                        {"navigation_id": "nav-main", "page_id": "Main"},
                        {"navigation_id": "nav-detail", "page_id": "Detail"},
                    ],
                    "source_counts": {"dashboards": 1},
                },
            }),
        }
    }

    fn pages(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    fn ids(values: &Value, key: &str) -> Vec<String> {
        values
            .as_array()
            .unwrap()
            .iter()
            .map(|item| text(item, key).to_owned())
            .collect()
    }

    fn filtered(names: &[&str]) -> SourceAstCompilation {
        let mut compilation = sample();
        filter_compilation(&mut compilation, &pages(names)).unwrap();
        compilation
    }

    fn rejected(names: &[&str]) -> ServiceError {
        let mut compilation = sample();
        let before = compilation.presentation_ir.clone();
        let error = filter_compilation(&mut compilation, &pages(names)).unwrap_err();
        assert_eq!(compilation.presentation_ir, before);
        assert_eq!(error.code, "MIGRATION_INPUT_PAGES");
        error
    }

    #[test]
    fn retains_selected_pages_in_source_order_without_duplicates() {
        let result = filtered(&["Detail", "main", "DETAIL", " Main "]);
        assert_eq!(
            ids(&result.presentation_ir["pages"], "page_id"),
            ["Main", "Detail"]
        );
        assert_eq!(
            ids(&result.interaction_ir["pages"], "page_id"),
            ["Main", "Detail"]
        );
        assert_eq!(
            ids(&result.render_plan["visuals"], "name"),
            ["Main::Overview", "Main::slicer", "Detail"]
        );
    }

    #[test]
    fn matches_with_unicode_case_folding_and_whitespace_trimming() {
        let result = filtered(&["  STRASSE\u{3000}", "\tRÉSUMÉ\n"]);
        assert_eq!(
            ids(&result.presentation_ir["pages"], "page_id"),
            ["Résumé", "Straße"]
        );
        assert_eq!(
            ids(&result.render_plan["visuals"], "name"),
            ["Résumé", "Straße"]
        );
    }

    #[test]
    fn a_story_name_selects_every_point_and_a_caption_only_its_own() {
        let selected = |names: &[&str]| {
            let mut compilation = sample();
            let all = compilation.presentation_ir["pages"].as_array_mut().unwrap();
            for (page, caption) in [("Tale::point_1", "Start"), ("Tale::point_2", "End")] {
                all.push(json!({
                    "page_id": page, "name": page, "display_name": caption, "visuals": [],
                }));
            }
            filter_compilation(&mut compilation, &pages(names)).unwrap();
            ids(&compilation.presentation_ir["pages"], "page_id")
        };
        assert_eq!(selected(&["tale"]), ["Tale::point_1", "Tale::point_2"]);
        assert_eq!(selected(&["End"]), ["Tale::point_2"]);
    }

    #[test]
    fn drops_dangling_cross_page_interaction_references() {
        let result = filtered(&["Main"]);
        let page = &result.interaction_ir["pages"][0];
        assert_eq!(ids(&page["selections"], "selection_id"), ["keep"]);
        assert_eq!(ids(&page["filters"], "filter_id"), ["page", "slicer"]);
        assert_eq!(
            page["filters"][1]["target_visual_ids"],
            json!(["Main::Overview"])
        );
        assert_eq!(ids(&page["cross_filters"], "rule_id"), ["local"]);
        assert_eq!(
            page["cross_filters"][0]["target_visual_ids"],
            json!(["Main::slicer"])
        );
        assert_eq!(ids(&page["drills"], "drill_id"), ["d1", "d2"]);
        assert_eq!(page["drills"][0]["drill_through_page_id"], Value::Null);
        assert_eq!(page["drills"][1]["drill_through_page_id"], "Main");
        assert_eq!(ids(&page["tooltips"], "tooltip_id"), ["t1"]);
        assert_eq!(page["tooltips"][0]["target_page_id"], Value::Null);
        assert_eq!(
            ids(&page["navigations"], "action_id"),
            ["n2", "n3", "saved"]
        );
        assert_eq!(page["navigations"][2]["target_page_id"], "Detail");
        assert_eq!(ids(&result.render_plan["interactions"], "name"), ["a", "d"]);
        assert_eq!(
            ids(
                &result.render_plan["metadata"]["navigation_contracts"],
                "navigation_id"
            ),
            ["nav-main"]
        );
        assert_eq!(
            result.render_plan["metadata"]["source_counts"]["dashboards"],
            1
        );
    }

    #[test]
    fn preserves_global_filters_and_semantic_model_outside_selected_visuals() {
        let original = sample();
        let result = filtered(&["Main"]);
        assert_eq!(
            ids(&result.interaction_ir["global_filters"], "filter_id"),
            ["everywhere", "split"]
        );
        assert_eq!(
            result.interaction_ir["global_filters"][1]["target_visual_ids"],
            json!(["Main::Overview"])
        );
        let model = &result.semantic_model;
        assert_eq!(
            ids(&model["filters"], "name"),
            ["Main::Overview::filter_0", "mixed", "global", "entity"]
        );
        assert_eq!(
            model["filters"][1]["applies_to"],
            json!(["visual:Main::Overview"])
        );
        assert_eq!(model["filters"][2]["applies_to"], json!([]));
        assert_eq!(model["filters"][3]["applies_to"], json!(["entity:Sales"]));
        for key in ["entities", "metrics", "provenance", "security"] {
            assert_eq!(model[key], original.semantic_model[key]);
        }
        assert_eq!(result.capability_report, original.capability_report);
        assert_eq!(result.presentation_ir["doc_id"], "Book");
        assert_eq!(result.interaction_ir["doc_id"], "Book");
    }

    #[test]
    fn rejects_empty_blank_and_wholly_unmatched_selections() {
        assert!(rejected(&[]).message.contains("at least one"));
        assert!(rejected(&["Main", "   "]).message.contains("blank"));
        assert!(rejected(&["\u{3000}"]).message.contains("blank"));
        let missing = rejected(&["Missing", " Absent "]);
        assert!(
            missing.message.contains("Missing, Absent"),
            "{}",
            missing.message
        );
        assert!(missing.message.contains("Main, Résumé, Straße, Detail"));
    }

    #[test]
    fn tolerates_partially_unmatched_selection_like_python() {
        let result = filtered(&["Missing", "Detail"]);
        assert_eq!(ids(&result.presentation_ir["pages"], "page_id"), ["Detail"]);
        assert_eq!(ids(&result.render_plan["visuals"], "name"), ["Detail"]);
    }

    #[test]
    fn rejects_compilation_without_pages() {
        let mut compilation = sample();
        compilation.presentation_ir = json!({"doc_id": "Book"});
        let error = filter_compilation(&mut compilation, &pages(&["Main"])).unwrap_err();
        assert!(error.message.contains("(none)"));
    }

    struct Fixed;

    #[async_trait]
    impl SourceAstCompiler for Fixed {
        async fn compile_source_ast(&self, _: &SourceAst) -> ServiceResult<SourceAstCompilation> {
            Ok(sample())
        }
    }

    fn ast() -> SourceAst {
        SourceAst {
            origin_kind: "tableau".to_owned(),
            root: SourceNode::power_bi("root".to_owned(), "workbook", "workbook", "Book"),
            provenance: None,
            metadata: Map::new(),
        }
    }

    #[tokio::test]
    async fn decorator_filters_inner_compilation_and_validates_upfront() {
        let compiler = PageSelectingCompiler::new(Arc::new(Fixed), &pages(&["detail"])).unwrap();
        let result = compiler.compile_source_ast(&ast()).await.unwrap();
        assert_eq!(ids(&result.presentation_ir["pages"], "page_id"), ["Detail"]);
        assert!(PageSelectingCompiler::new(Arc::new(Fixed), &[]).is_err());
        assert!(PageSelectingCompiler::new(Arc::new(Fixed), &pages(&[""])).is_err());
        let unmatched = PageSelectingCompiler::new(Arc::new(Fixed), &pages(&["nope"])).unwrap();
        assert!(unmatched.compile_source_ast(&ast()).await.is_err());
    }
}
