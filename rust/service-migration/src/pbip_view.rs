use std::collections::{BTreeSet, HashMap};

use serde_json::{Value, json};

use crate::ir_compiler::{items, text};
use crate::notices::{MAX_LISTED_NAMES, listed};
use crate::ports::PbipNote;
use crate::powerbi_runtime::warning;
use crate::tableau_titles::FieldTitles;

const CHANGES: [(&str, &str); 35] = [
    ("missing_field", "fields without data on {} visuals"),
    ("aggregation", "the aggregation of a field on {} visuals"),
    ("color", "colors by a parameter on {} visuals"),
    ("measure_color", "colors by a measure on {} visuals"),
    ("cell_text", "the text color of shaded cells on {} visuals"),
    ("formatting", "conditional formatting on {} visuals"),
    ("analytics_line", "analytics lines on {} visuals"),
    ("axis_direction", "reversed axes on {} visuals"),
    ("line_type", "step lines on {} visuals"),
    ("axis_start", "value axes that start at zero on {} visuals"),
    ("labels", "data labels on {} visuals"),
    (
        "missing_values",
        "how missing values are displayed on {} visuals",
    ),
    ("month_names", "month names on {} visuals"),
    (
        "axis_format",
        "the number format of the value axis on {} visuals",
    ),
    ("row_values", "values printed beside the rows of {} visuals"),
    ("row_order", "the order of the rows of {} visuals"),
    ("label", "data labels of another field on {} visuals"),
    ("visual", "the original type of {} visuals"),
    (
        "unreadable",
        "data for {} visuals replaced with explanatory notes",
    ),
    (
        "hidden_sort",
        "the order of {} visuals sorted by a field they do not show",
    ),
    ("inline_text", "calculated values in the text of {} visuals"),
    ("forecast", "forecasts on {} visuals"),
    ("filter", "{} filters"),
    (
        "formula_blank",
        "part of the formula of {} calculated fields, left blank",
    ),
    (
        "formula_approximate",
        "the exact formula of {} calculated fields, so totals can differ",
    ),
    (
        "relationship",
        "all or part of {} relationships, so totals can differ",
    ),
    ("interaction_cross_filter", "filter actions of {} visuals"),
    ("interaction_slicer", "the filter of {} slicers"),
    ("interaction_drill", "drill actions on {} pages"),
    (
        "interaction_navigation",
        "buttons that open another page on {} pages",
    ),
    (
        "interaction_bookmark",
        "buttons that apply a bookmark on {} pages",
    ),
    (
        "interaction_slicer_button",
        "buttons that clear or apply slicers on {} pages",
    ),
    ("interaction_selection", "selection actions on {} pages"),
    ("interaction_tooltip", "tooltip actions on {} pages"),
    (
        "value_action",
        "actions that change a parameter or a set on {} visuals",
    ),
];

fn shown_names(presentation: &Value) -> HashMap<&str, &str> {
    let mut names = HashMap::new();
    let mut add = |id, title| {
        if !str::is_empty(title) {
            names.insert(id, title);
        }
    };
    for page in items(presentation, "pages") {
        add(text(page, "page_id"), text(page, "display_name"));
        for visual in items(page, "visuals") {
            add(text(visual, "visual_id"), text(visual, "title"));
        }
    }
    names
}

fn selected<'a>(query: &'a Value, expression: &Value) -> Option<&'a Value> {
    items(query, "select").iter().find(|item| {
        item["expression"] == *expression && !text(item, "alias").starts_with("__sort_")
    })
}

fn hidden_sorts(query: &Value, shown: usize) -> Option<Vec<Value>> {
    let sorts = items(query, "sort_by");
    let is_hidden = |sort: &&Value| selected(query, &sort["expression"]).is_none();
    let count = sorts.iter().filter(is_hidden).count();
    let mut next: Vec<Value> = sorts[shown..]
        .iter()
        .take_while(is_hidden)
        .cloned()
        .collect();
    if next.len() < count {
        next.clear();
    }
    (count > 0).then_some(next)
}

pub(crate) fn export_warning(kind: &str, count: usize, labels: &[&str], message: String) -> Value {
    let mut notice = warning("TABLEAU_FEATURE_NOT_MIGRATED", message);
    let shown = labels.len().min(MAX_LISTED_NAMES);
    notice["params"] = json!({"kind": kind, "count": count, "names": &labels[..shown], "more": labels.len() - shown});
    notice
}

pub(crate) fn notices(
    notes: &[PbipNote],
    titles: &FieldTitles,
    presentation: &Value,
    render_plan: &Value,
) -> Vec<Value> {
    let forecasts = items(render_plan, "visuals")
        .iter()
        .filter(|visual| visual["forecast"].is_object())
        .map(|visual| ("forecast", text(visual, "name")));
    let actions = items(render_plan, "interactions")
        .iter()
        .filter(|action| matches!(text(action, "kind"), "set_parameter" | "set_members"))
        .map(|action| ("value_action", text(action, "source")));
    let unreadable = items(presentation, "pages")
        .iter()
        .flat_map(|page| items(page, "visuals"))
        .filter(|visual| !visual["properties"]["query_unavailable_reason"].is_null())
        .map(|visual| ("unreadable", text(visual, "visual_id")));
    let found: BTreeSet<(&str, &str)> = notes
        .iter()
        .map(|note| (note.category.as_str(), note.source.as_str()))
        .chain(unreadable)
        .chain(forecasts)
        .chain(actions)
        .collect();
    let names = shown_names(presentation);
    CHANGES
        .iter()
        .filter_map(|(category, change)| {
            let sources: Vec<&str> = found
                .iter()
                .filter(|(kind, _)| kind == category)
                .map(|(_, source)| *source)
                .collect();
            if sources.is_empty() {
                return None;
            }
            let shown: BTreeSet<String> = sources
                .iter()
                .map(|source| {
                    if category.starts_with("formula_") {
                        return titles.field(source);
                    }
                    let owner = source
                        .rsplit_once("::filter_")
                        .map_or(*source, |(owner, _)| owner);
                    names.get(owner).copied().unwrap_or(owner).to_owned()
                })
                .collect();
            let shown: Vec<&str> = shown.iter().map(String::as_str).collect();
            Some(export_warning(
                category,
                sources.len(),
                &shown,
                format!(
                    "Not exported to Power BI: {} ({}).",
                    change.replace("{}", &sources.len().to_string()),
                    listed(&shown)
                ),
            ))
        })
        .collect()
}

fn role<'a>(visual: &str, binding: &'a Value) -> &'a str {
    text(binding, "binding_id")
        .strip_prefix(visual)
        .and_then(|rest| rest.strip_prefix("::"))
        .and_then(|rest| rest.rsplit_once('_'))
        .map_or("", |(role, _)| role)
}

fn positions(visual: &Value, roles: &[&str], references: &[&str]) -> Vec<usize> {
    if !matches!(text(visual, "intent"), "table" | "custom_visual") || references.contains(&"") {
        return Vec::new();
    }
    let mut shown = roles.to_vec();
    shown.sort_by_key(|role| (role.len(), *role));
    roles
        .iter()
        .map(|role| shown.iter().take_while(|other| *other != role).count())
        .collect()
}

fn shown_format<'a>(plan: &'a Value, reference: &str, binding: &Value) -> &'a Value {
    match plan["role_formats"].get(reference) {
        Some(format) => format,
        None if reference.starts_with("measure:") || !binding["aggregation"].is_null() => {
            &plan["format_string"]
        }
        None => &Value::Null,
    }
}

fn sort_orders<'a>(
    query: &'a Value,
    references: &[&str],
    declared: &[bool],
) -> Vec<Option<&'a str>> {
    let mut orders = vec![None; references.len()];
    let mut next = 0;
    for sort in items(query, "sort_by") {
        let shown = selected(query, &sort["expression"]).map(|item| text(item, "alias"));
        let found = (next..references.len()).find(|index| match shown {
            Some(alias) => references[*index]
                .split_once(':')
                .is_some_and(|(_, name)| name == alias),
            None => declared[*index],
        });
        let Some(index) = found else { break };
        orders[index] = Some(text(sort, "direction"));
        next = index + 1;
    }
    orders
}

pub fn exported(presentation: &Value, render_plan: &Value) -> Value {
    let plans: HashMap<&str, &Value> = items(render_plan, "visuals")
        .iter()
        .map(|plan| (text(plan, "name"), plan))
        .collect();
    let mut out = presentation.clone();
    let pages = out.get_mut("pages").and_then(Value::as_array_mut);
    let visuals = pages
        .into_iter()
        .flatten()
        .filter_map(|page| page.get_mut("visuals").and_then(Value::as_array_mut))
        .flatten();
    for visual in visuals {
        let id = text(visual, "visual_id").to_owned();
        let Some(plan) = plans.get(id.as_str()) else {
            continue;
        };
        let roles: Vec<&str> = items(visual, "bindings")
            .iter()
            .map(|binding| role(&id, binding))
            .collect();
        let references: Vec<&str> = roles
            .iter()
            .map(|role| text(&plan["data_roles"], role))
            .collect();
        let positions = positions(visual, &roles, &references);
        let sorts = &visual["properties"]["sort_by_columns"];
        let declared: Vec<bool> = items(visual, "bindings")
            .iter()
            .map(|binding| sorts[text(binding, "binding_id")].is_string())
            .collect();
        let orders = sort_orders(&plan["query"], &references, &declared);
        let hidden = hidden_sorts(&plan["query"], orders.iter().flatten().count())
            .filter(|_| !sorts.is_object());
        let bindings = visual.get_mut("bindings").and_then(Value::as_array_mut);
        let mut positions = positions.into_iter();
        let shown = references.iter().zip(orders);
        for (binding, (reference, order)) in bindings.into_iter().flatten().zip(shown) {
            if reference.is_empty() {
                continue;
            }
            binding["sort_order"] = json!(order);
            binding["format_string"] = shown_format(plan, reference, binding).clone();
            if let Some(position) = positions.next() {
                binding["position"] = json!(position);
            }
        }
        if plan["query"]["sort_by"].is_array() {
            visual["properties"]["query_sort"] = plan["query"]["sort_by"].clone();
        }
        if let Some(hidden) = hidden {
            visual["properties"]["hidden_sorts"] = json!(hidden);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source_ast::SourceAst;

    fn field(name: &str) -> Value {
        json!({"kind": "field_ref", "name": name})
    }

    #[test]
    fn exported_fields_keep_the_order_of_the_viewer() {
        let measure = json!({"kind": "measure_ref", "name": "Sales"});
        let orders = |sorts: &[(&Value, &str)]| {
            let sort_by: Vec<Value> = sorts
                .iter()
                .map(|(expression, direction)| {
                    json!({"expression": expression, "direction": direction})
                })
                .collect();
            let plan = json!({"visuals": [{
                "name": "Page::Sheet",
                "data_roles": {"y_axis": "field:Region", "y_axis_2": "field:City", "x_axis": "measure:Sales"},
                "query": {
                    "select": [
                        {"alias": "Region", "expression": field("Region")},
                        {"alias": "City", "expression": field("City")},
                        {"alias": "Sales", "expression": measure},
                    ],
                    "sort_by": sort_by,
                },
            }]});
            let binding = |role: &str, index: usize| json!({"binding_id": format!("Page::Sheet::{role}_{index}"), "sort_order": "asc"});
            let presentation = json!({"pages": [{"visuals": [
                {"visual_id": "Page::Sheet", "bindings": [binding("y_axis", 0), binding("y_axis_2", 1), binding("x_axis", 2)]},
                {"visual_id": "Page::Text"},
            ]}]});
            let view = exported(&presentation, &plan);
            assert_eq!(
                view["pages"][0]["visuals"][1],
                json!({"visual_id": "Page::Text"})
            );
            assert_eq!(
                view["pages"][0]["visuals"][0]["properties"]["query_sort"],
                plan["visuals"][0]["query"]["sort_by"]
            );
            items(&view["pages"][0]["visuals"][0], "bindings")
                .iter()
                .map(|binding| binding["sort_order"].clone())
                .collect::<Value>()
        };
        let (region, city) = (field("Region"), field("City"));
        assert_eq!(
            orders(&[(&region, "asc"), (&city, "desc")]),
            json!(["asc", "desc", null])
        );
        assert_eq!(
            orders(&[(&measure, "desc"), (&region, "asc")]),
            json!([null, null, "desc"])
        );
        assert_eq!(
            orders(&[(&field("Hidden"), "asc"), (&region, "asc")]),
            json!([null, null, null])
        );
        assert_eq!(orders(&[]), json!([null, null, null]));
    }

    #[test]
    fn exported_tables_keep_the_column_order_of_the_viewer() {
        let positions = |intent: &str, known: Value| {
            let roles = ["value", "row", "row_10", "row_2", "label", "color"];
            let bindings: Vec<Value> = roles
                .iter()
                .enumerate()
                .map(|(index, role)| json!({"binding_id": format!("v::{role}_{index}")}))
                .collect();
            let presentation = json!({"pages": [{"visuals": [
                {"visual_id": "v", "intent": intent, "bindings": bindings},
            ]}]});
            let view = exported(
                &presentation,
                &json!({"visuals": [{"name": "v", "data_roles": known}]}),
            );
            items(&view["pages"][0]["visuals"][0], "bindings")
                .iter()
                .map(|binding| binding["position"].clone())
                .collect::<Value>()
        };
        let known = json!({
            "value": "measure:Sales", "row": "field:Region", "row_10": "field:City",
            "row_2": "field:State", "label": "measure:Profit", "color": "measure:Profit",
        });
        for intent in ["table", "custom_visual"] {
            assert_eq!(positions(intent, known.clone()), json!([4, 0, 5, 3, 2, 1]));
        }
        let unplaced = json!([null, null, null, null, null, null]);
        assert_eq!(positions("bar", known), unplaced);
        assert_eq!(
            positions("table", json!({"value": "measure:Sales"})),
            unplaced
        );
    }

    #[test]
    fn a_declared_hidden_sort_reaches_the_exporter() {
        let (month, region) = (field("Month"), field("Region"));
        let plan = json!({"visuals": [{
            "name": "v",
            "data_roles": {"row": "field:Month", "row_2": "field:Region"},
            "query": {
                "select": [
                    {"alias": "Month", "expression": month},
                    {"alias": "Region", "expression": region},
                    {"alias": "__sort_0", "expression": field("Number")},
                ],
                "sort_by": [
                    {"expression": field("Number"), "direction": "desc"},
                    {"expression": region, "direction": "asc"},
                ],
            },
        }]});
        let shown = |sorts: Value| {
            json!({"pages": [{"visuals": [{
                "visual_id": "v",
                "properties": {"sort_by_columns": sorts},
                "bindings": [
                    {"binding_id": "v::row_0", "sort_order": "asc"},
                    {"binding_id": "v::row_2_1", "sort_order": "asc"},
                ],
            }]}]})
        };
        let orders = |presentation: &Value| {
            items(
                &exported(presentation, &plan)["pages"][0]["visuals"][0],
                "bindings",
            )
            .iter()
            .map(|binding| binding["sort_order"].clone())
            .collect::<Value>()
        };
        let hidden = |presentation: &Value| {
            exported(presentation, &plan)["pages"][0]["visuals"][0]["properties"]["hidden_sorts"]
                .clone()
        };
        let declared = shown(json!({"v::row_0": "T.Number"}));
        assert_eq!(orders(&declared), json!(["desc", "asc"]));
        assert!(hidden(&declared).is_null());
        let silent = shown(Value::Null);
        assert_eq!(orders(&silent), json!([null, null]));
        assert_eq!(
            hidden(&silent),
            json!([plan["visuals"][0]["query"]["sort_by"][0]])
        );
    }

    #[test]
    fn hidden_sorts_are_exported_only_right_after_the_shown_ones() {
        let by = |name: &str| json!({"expression": field(name), "direction": "asc"});
        let query = |names: &[&str]| {
            let sorts: Vec<Value> = names.iter().map(|name| by(name)).collect();
            json!({"select": [
                {"alias": "Region", "expression": field("Region")},
                {"alias": "City", "expression": field("City")},
            ], "sort_by": sorts})
        };
        assert_eq!(hidden_sorts(&query(&["Region", "City"]), 2), None);
        let kept = Some(vec![by("Profit"), by("Sales")]);
        assert_eq!(hidden_sorts(&query(&["Profit", "Sales", "City"]), 0), kept);
        let after = query(&["Region", "Profit", "Sales", "City"]);
        assert_eq!(hidden_sorts(&after, 1), kept);
        let apart = query(&["Region", "Profit", "City", "Sales"]);
        assert_eq!(hidden_sorts(&apart, 1), Some(Vec::new()));
    }

    #[test]
    fn the_user_is_told_what_the_exported_report_changes() {
        let note = |category: &str, source: &str| PbipNote {
            category: category.into(),
            source: source.into(),
        };
        let presentation = json!({"pages": [{"page_id": "p1", "display_name": "Overview", "visuals": [
            {"visual_id": "p1::a", "title": "Sales", "properties": {"query_unavailable_reason": "unsupported filter"}},
            {"visual_id": "p1::b", "title": ""},
        ]}]});
        let plan = json!({
            "visuals": [{"name": "p1::a", "forecast": {"horizon": 3}}, {
                "name": "p1::b",
                "forecast": null,
            }],
            "interactions": [
                {"kind": "set_parameter", "source": "p1::a"},
                {"kind": "set_members", "source": "p1::a"},
                {"kind": "filter", "source": "p1::b"},
            ],
        });
        let notes = [
            note("hidden_sort", "p1::b"),
            note("color", "p1::b"),
            note("color", "p1::a"),
            note("color", "p1::a"),
            note("filter", "p1::a::filter_0"),
            note("filter", "p1::a::filter_1"),
            note("interaction_drill", "p1"),
            note("measure_color", "p1::a"),
            note("cell_text", "p1::a"),
            note("formula_blank", "Calculation_1"),
            note("formula_approximate", "sales.Running"),
            note("interaction_cross_filter", "p1::a"),
            note("interaction_slicer", "p1::b"),
            note("pbip_entry", "report"),
            note("binding", "p1::a"),
            note("missing_field", "p1::b"),
            note("relationship", "Orders - People"),
            note("tmdl_relationship", "m"),
            note("interaction_bookmark", "p1"),
            note("interaction_slicer_button", "p1"),
            note("interaction_selection", "p1"),
            note("interaction_tooltip", "p1"),
        ];
        let node = |kind: &str, name: &str, caption: &str, children: Value| {
            json!({"node_id": name, "kind": kind, "origin_kind": "tableau", "origin_tag": kind, "name": name,
                "attributes": {"caption": caption}, "raw_payload": null, "children": children})
        };
        let calculation = node("calculation", "[Calculation_1]", "Per customer", json!([]));
        let datasource = node("datasource", "sales", "", json!([calculation]));
        let source_ast = SourceAst::from_value(json!({
            "schema_version": "2.0.0", "origin_kind": "tableau", "provenance": null, "metadata": {},
            "root": node("document", "book", "", json!([datasource])),
        }))
        .unwrap();
        let titles = FieldTitles::read(&source_ast);
        let told = notices(&notes, &titles, &presentation, &plan);
        let told: Vec<&str> = told.iter().map(|notice| text(notice, "message")).collect();
        assert_eq!(
            told,
            [
                "Not exported to Power BI: fields without data on 1 visuals (p1::b).",
                "Not exported to Power BI: colors by a parameter on 2 visuals (Sales, p1::b).",
                "Not exported to Power BI: colors by a measure on 1 visuals (Sales).",
                "Not exported to Power BI: the text color of shaded cells on 1 visuals (Sales).",
                "Not exported to Power BI: data for 1 visuals replaced with explanatory notes (Sales).",
                "Not exported to Power BI: the order of 1 visuals sorted by a field they do not show (p1::b).",
                "Not exported to Power BI: forecasts on 1 visuals (Sales).",
                "Not exported to Power BI: 2 filters (Sales).",
                "Not exported to Power BI: part of the formula of 1 calculated fields, left blank (Per customer).",
                "Not exported to Power BI: the exact formula of 1 calculated fields, so totals can differ (Running).",
                "Not exported to Power BI: all or part of 1 relationships, so totals can differ (Orders - People).",
                "Not exported to Power BI: filter actions of 1 visuals (Sales).",
                "Not exported to Power BI: the filter of 1 slicers (p1::b).",
                "Not exported to Power BI: drill actions on 1 pages (Overview).",
                "Not exported to Power BI: buttons that apply a bookmark on 1 pages (Overview).",
                "Not exported to Power BI: buttons that clear or apply slicers on 1 pages (Overview).",
                "Not exported to Power BI: selection actions on 1 pages (Overview).",
                "Not exported to Power BI: tooltip actions on 1 pages (Overview).",
                "Not exported to Power BI: actions that change a parameter or a set on 1 visuals (Sales).",
            ]
        );
        assert!(notices(&[], &titles, &json!({}), &json!({})).is_empty());
    }

    #[test]
    fn fields_added_in_the_editor_keep_their_own_order_and_format() {
        let binding = json!({"binding_id": "b1", "sort_order": "desc", "format_string": "0%"});
        let presentation =
            json!({"pages": [{"visuals": [{"visual_id": "v", "bindings": [binding]}]}]});
        let plan = json!({"visuals": [{"name": "v", "data_roles": {"value": "measure:Sales"},
            "query": {}, "format_string": "#,##0"}]});
        assert_eq!(exported(&presentation, &plan), presentation);
    }

    #[test]
    fn exported_values_keep_the_format_of_the_viewer() {
        let formats = |visual: Value| {
            let mut visual = visual;
            visual["name"] = json!("v");
            visual["data_roles"] = json!({
                "y_axis": "field:Region", "x_axis": "measure:Sales", "x_axis_2": "field:Orders", "label": "measure:Share",
            });
            let binding = |id: &str, aggregation: Value| json!({"binding_id": id, "aggregation": aggregation});
            let presentation = json!({"pages": [{"visuals": [{"visual_id": "v", "bindings": [
                binding("v::y_axis_0", Value::Null),
                binding("v::x_axis_1", Value::Null),
                binding("v::x_axis_2_2", json!("count")),
                binding("v::label_3", Value::Null),
            ]}]}]});
            let view = exported(&presentation, &json!({"visuals": [visual]}));
            items(&view["pages"][0]["visuals"][0], "bindings")
                .iter()
                .map(|binding| binding["format_string"].clone())
                .collect::<Value>()
        };
        assert_eq!(
            formats(json!({"format_string": "#,##0"})),
            json!([null, "#,##0", "#,##0", "#,##0"])
        );
        assert_eq!(
            formats(json!({"role_formats": {"measure:Sales": "$0", "measure:Share": "0.0%"}})),
            json!([null, "$0", null, "0.0%"])
        );
    }
}
