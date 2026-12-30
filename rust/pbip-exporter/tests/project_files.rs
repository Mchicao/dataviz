use pbip_exporter::model::PROTOCOL;
use pbip_exporter::process_request;
use serde_json::{Value, json};
use std::collections::HashSet;

const TABLES: &str = "m.SemanticModel/definition/tables/";

fn project(model: Value, datasets: Value, presentation: Value) -> Value {
    let request = json!({
        "protocol": PROTOCOL,
        "operation": "build_project",
        "model": model,
        "datasets": datasets,
        "presentation": presentation,
    });
    let output = process_request(&serde_json::to_vec(&request).unwrap()).unwrap();
    output["project"].clone()
}

fn files(model: Value, datasets: Value, presentation: Value) -> Vec<(String, String)> {
    project(model, datasets, presentation)["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|file| {
            (
                file["relative_path"].as_str().unwrap().to_owned(),
                file["content"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

#[test]
fn download_paths_are_portable_and_ignore_source_metadata() {
    let written = files(
        json!({"schema_version":"2.0.0","name":"../CoN", "entities":[{"name":"LPT1","fields":[{"name":"n","data_type":"integer"}],"connection_string":"synthetic-source-marker"}]}),
        json!({"LPT1":{"name":"LPT1","columns":["n"],"rows":[[1]]}}),
        json!({"schema_version":"1.0.0","doc_id":"synthetic-doc-marker","pages":[{"page_id":"synthetic-page-marker","name":"Sales"}]}),
    );
    assert!(written.iter().any(|(path, _)| path == "CoN_.pbip"));
    assert!(
        written
            .iter()
            .any(|(path, _)| path == "CoN_.SemanticModel/definition/tables/LPT1_.tmdl")
    );
    for (path, content) in written {
        assert!(path.starts_with("CoN_.") && !path.contains(".."));
        assert!(!content.contains("synthetic-"));
        if path.ends_with("definition.pbir") {
            assert!(content.contains("../CoN_.SemanticModel"));
        }
    }
}

#[test]
fn hidden_pages_stay_hidden_and_keep_their_place() {
    let exported = |pages: Value| {
        let written = files(
            json!({"schema_version": "2.0.0", "name": "m"}),
            json!({}),
            json!({"schema_version": "1.0.0", "doc_id": "d", "pages": pages}),
        );
        let read = |path: &str| -> Value {
            let path = format!("m.Report/definition/pages/{path}");
            let (_, content) = written.iter().find(|(name, _)| *name == path).unwrap();
            serde_json::from_str(content).unwrap()
        };
        let list = read("pages.json");
        let order = list["pageOrder"].as_array().unwrap().iter();
        let pages = order.map(|id| {
            let page = read(&format!("{}/page.json", id.as_str().unwrap()));
            let is_active = *id == list["activePageName"];
            json!([page["displayName"], page.get("visibility"), is_active])
        });
        Value::from(pages.collect::<Vec<_>>())
    };
    let page = |name: &str, is_hidden: bool| json!({"page_id": name, "name": name, "is_hidden": is_hidden});
    assert_eq!(
        exported(json!([
            page("Notes", true),
            page("Sales", false),
            page("Costs", false)
        ])),
        json!([
            ["Notes", "HiddenInViewMode", false],
            ["Sales", null, true],
            ["Costs", null, false],
        ])
    );
    assert_eq!(
        exported(json!([page("Notes", true)])),
        json!([["Notes", "HiddenInViewMode", true]])
    );
}

fn text(name: &str) -> Value {
    json!({"kind": "field_ref", "name": name, "entity": "T", "data_type": "string"})
}

fn literal(value: Value) -> Value {
    json!({"kind": "literal", "value": value})
}

fn call(name: &str, children: Value) -> Value {
    json!({"kind": "func", "name": name, "children": children})
}

fn binary(op: &str, left: Value, right: Value) -> Value {
    json!({"kind": "binary", "op": op, "children": [left, right]})
}

fn part(start: Value, length: Value) -> Value {
    call("substring", json!([text("s"), start, length]))
}

fn tail(length: i64) -> Value {
    let size = call("length", json!([text("s")]));
    part(
        binary("sub", size, literal(json!(length))),
        literal(json!(length)),
    )
}

fn assert_columns(cases: &[(&str, Value, &str)]) {
    let mut fields = vec![
        json!({"name": "s", "data_type": "string"}),
        json!({"name": "p", "data_type": "string"}),
    ];
    for (name, source, _) in cases {
        fields.push(json!({"name": name, "data_type": "string", "expression": source}));
    }
    let written = files(
        json!({
            "schema_version": "2.0.0",
            "name": "m",
            "entities": [{"name": "T", "fields": fields}],
        }),
        json!({"T": {"name": "T", "columns": ["s", "p"], "rows": [["abcdef", "a*"]]}}),
        Value::Null,
    );
    let path = format!("{TABLES}T.tmdl");
    let (_, table) = written.iter().find(|(name, _)| *name == path).unwrap();
    for (name, _, expected) in cases {
        let declaration = format!("\tcolumn '{name}' = {expected}");
        assert!(
            table.lines().any(|line| line == declaration),
            "missing {declaration:?} in\n{table}"
        );
    }
}

#[test]
fn table_tmdl_reads_text_from_one_based_positions() {
    let number = |value: i64| literal(json!(value));
    assert_columns(&[
        ("Mid", part(number(1), number(4)), "MID('T'[s], 2, 4)"),
        (
            "MidRest",
            part(number(2), number(1 << 30)),
            "MID('T'[s], 3, 1073741824)",
        ),
        ("Left", part(number(0), number(3)), "MID('T'[s], 1, 3)"),
        (
            "StartsWith",
            binary("eq", part(number(0), number(2)), literal(json!("ab"))),
            "EXACT(MID('T'[s], 1, 2), \"ab\")",
        ),
        ("Right", tail(3), "RIGHT('T'[s], 3)"),
        ("RightPastTheText", tail(40), "RIGHT('T'[s], 40)"),
        (
            "EndsWith",
            binary("eq", tail(2), literal(json!("ef"))),
            "EXACT(RIGHT('T'[s], 2), \"ef\")",
        ),
        (
            "Computed",
            part(call("length", json!([text("p")])), number(2)),
            "MID('T'[s], MAX(LEN('T'[p]), 0) + 1, MAX(2 + MIN(LEN('T'[p]), 0), 0))",
        ),
    ]);
}

#[test]
fn table_tmdl_searches_text_literally_and_by_case() {
    let search = |pattern: Value| call("contains", json!([text("s"), pattern]));
    assert_columns(&[
        (
            "Case",
            search(literal(json!("Bos"))),
            "CONTAINSSTRINGEXACT('T'[s], \"Bos\")",
        ),
        (
            "Star",
            search(literal(json!("*"))),
            "CONTAINSSTRINGEXACT('T'[s], \"*\")",
        ),
        (
            "Question",
            search(literal(json!("a?~"))),
            "CONTAINSSTRINGEXACT('T'[s], \"a?~\")",
        ),
        (
            "Empty",
            search(literal(json!(""))),
            "IF(ISBLANK('T'[s]) || ISBLANK(\"\"), FALSE(), LEN(\"\") = 0 || CONTAINSSTRINGEXACT('T'[s], \"\"))",
        ),
        (
            "Missing",
            search(literal(Value::Null)),
            "IF(ISBLANK('T'[s]) || ISBLANK(BLANK()), FALSE(), LEN(BLANK()) = 0 || CONTAINSSTRINGEXACT('T'[s], BLANK()))",
        ),
        (
            "Column",
            search(text("p")),
            "IF(ISBLANK('T'[s]) || ISBLANK('T'[p]), FALSE(), LEN('T'[p]) = 0 || CONTAINSSTRINGEXACT('T'[s], 'T'[p]))",
        ),
    ]);
}

#[test]
fn tables_with_colliding_file_names_keep_their_own_files() {
    let expected = [
        ("Orders (1)", "Orders_1"),
        ("orders 1", "orders_1_3"),
        ("Orders-1", "Orders_1_4"),
        ("ORDERS_1_2", "ORDERS_1_2"),
        ("\u{e9}\u{e9}", "bi_bridge_project"),
        ("\u{65e5}\u{672c}", "bi_bridge_project_2"),
        ("Plain", "Plain"),
    ];
    let mut entities = Vec::new();
    let mut datasets = serde_json::Map::new();
    for (name, _) in expected {
        entities.push(json!({"name": name, "fields": [{"name": "n", "data_type": "integer"}]}));
        datasets.insert(
            name.to_owned(),
            json!({"name": name, "columns": ["n"], "rows": [[1]]}),
        );
    }
    let written = files(
        json!({"schema_version": "2.0.0", "name": "m", "entities": entities}),
        Value::Object(datasets),
        Value::Null,
    );
    let tables: Vec<(String, String)> = written
        .iter()
        .filter_map(|(path, content)| {
            let stem = path.strip_prefix(TABLES)?.strip_suffix(".tmdl")?;
            Some((content.lines().next()?.to_owned(), stem.to_owned()))
        })
        .collect();
    let wanted: Vec<(String, String)> = expected
        .iter()
        .map(|(name, stem)| (format!("table '{name}'"), (*stem).to_owned()))
        .collect();
    assert_eq!(tables, wanted);
    let folded: HashSet<String> = written
        .iter()
        .map(|(path, _)| path.to_lowercase())
        .collect();
    assert_eq!(folded.len(), written.len());
}

#[test]
fn a_table_declared_twice_is_still_refused() {
    let request = json!({
        "protocol": PROTOCOL,
        "operation": "build_project",
        "model": {
            "schema_version": "2.0.0",
            "name": "m",
            "entities": [
                {"name": "_Parameter_P", "fields": [{"name": "n", "data_type": "integer"}]}
            ],
            "parameters": [{"name": "P", "data_type": "string", "default_value": "x"}],
        },
        "datasets": {
            "_Parameter_P": {"name": "_Parameter_P", "columns": ["n"], "rows": [[1]]}
        },
    });
    let refused = process_request(&serde_json::to_vec(&request).unwrap()).unwrap_err();
    assert!(
        refused.message.contains("rutas PBIPFile duplicadas"),
        "{}",
        refused.message
    );
}

#[test]
fn scalar_parameter_slicer_starts_at_its_current_value() {
    let written = files(
        json!({"schema_version":"2.0.0","name":"m","entities":[{"name":"T","fields":[{"name":"n","data_type":"integer"}]}],
            "parameters":[{"name":"Choice","data_type":"integer","default_value":2,"allowed_values":[1,2]}]}),
        json!({"T":{"name":"T","columns":["n"],"rows":[[1]]}}),
        json!({"schema_version":"1.0.0","pages":[{"page_id":"p","name":"Page","visuals":[{
            "visual_id":"v","intent":"slicer_filter","bindings":[{"binding_id":"b","field_name":"Choice","role":"filter_target"}]}]}]}),
    );
    let (_, content) = written
        .iter()
        .find(|(path, _)| path.ends_with("/visual.json"))
        .unwrap();
    let doc: Value = serde_json::from_str(content).unwrap();
    let objects = &doc["visual"]["objects"];
    assert_eq!(
        objects["selection"][0]["properties"]["strictSingleSelect"]["expr"]["Literal"]["Value"],
        "true"
    );
    let filter = &objects["general"][0]["properties"]["filter"]["filter"];
    assert_eq!(filter["From"][0]["Entity"], "_Parameter_Choice");
    assert_eq!(
        filter["Where"][0]["Condition"]["In"]["Values"][0][0]["Literal"]["Value"],
        "2L"
    );
}

#[test]
fn date_parameters_start_at_a_date() {
    let parameter = |name: &str, kind: &str, value: &str| json!({"name": name, "data_type": kind, "default_value": value});
    let written = files(
        json!({"schema_version": "2.0.0", "name": "m",
        "entities": [{"name": "T", "fields": [{"name": "n", "data_type": "integer"}]}],
        "parameters": [
            parameter("Day", "date", "2020-12-01"),
            parameter("Moment", "datetime", "2020-12-01T03:04:05"),
            parameter("Lost", "date", "soon"),
        ]}),
        json!({"T": {"name": "T", "columns": ["n"], "rows": [[1]]}}),
        json!({"schema_version": "1.0.0", "pages": []}),
    );
    let tables: String = written
        .iter()
        .map(|(_, content)| content.as_str())
        .collect();
    for expected in [
        "'_Parameter_Day'[Value], DATE(2020, 12, 1))",
        "'_Parameter_Moment'[Value], (DATE(2020, 12, 1) + TIME(3, 4, 5)))",
        "'_Parameter_Lost'[Value], \"soon\")",
    ] {
        assert!(tables.contains(expected), "{expected}");
    }
}

#[test]
fn visuals_that_cannot_be_exported_explain_themselves() {
    let missing = "This visual was not exported because the model has none of its fields. Add it again in Power BI.";
    let unknown = "This visual was not exported because its type cannot be converted to Power BI. Add it again in Power BI.";
    for (intent, title, expected) in [
        ("line", "Sales", "Sales\nunsupported calculation".to_owned()),
        ("bar", "", missing.to_owned()),
        ("bar", "Sales", format!("Sales\n{missing}")),
        ("hologram", "", unknown.to_owned()),
        ("hologram", "Sales", format!("Sales\n{unknown}")),
    ] {
        let written = files(
            json!({
                "schema_version": "2.0.0",
                "name": "m",
                "entities": [{"name": "T", "fields": [{"name": "n", "data_type": "integer"}]}],
            }),
            json!({"T": {"name": "T", "columns": ["n"], "rows": [[1]]}}),
            json!({
                "schema_version": "1.0.0",
                "pages": [{
                    "page_id": "p",
                    "name": "Page",
                    "visuals": [{"visual_id": "v", "intent": intent, "title": title,
                    "properties":{"query_unavailable_reason": if intent == "line" {"unsupported calculation"} else {""}},
                    "bindings": if intent == "line" {json!([{"binding_id":"n","field_name":"n","role":"y_axis","aggregation":"sum"}])} else {json!([])}}],
                }],
            }),
        );
        let shown: Vec<Value> = written
            .iter()
            .filter(|(path, _)| path.ends_with("/visual.json"))
            .map(|(_, content)| serde_json::from_str(content).unwrap())
            .collect();
        assert_eq!(shown.len(), 1);
        let body = &shown[0]["visual"];
        assert_eq!(body["visualType"], "textbox");
        let paragraphs = &body["objects"]["general"][0]["properties"]["paragraphs"];
        assert_eq!(paragraphs[0]["textRuns"][0]["value"], json!(expected));
    }
}

#[test]
fn fields_named_with_their_table_reach_the_visual() {
    let table =
        |name: &str| json!({"name": name, "fields": [{"name": "Region", "data_type": "string"}]});
    let rows =
        |name: &str, values: Value| json!({"name": name, "columns": ["Region"], "rows": values});
    let binding = |field: &str| json!({"binding_id": field, "field_name": field, "role": "row"});
    let written = files(
        json!({
            "schema_version": "2.0.0",
            "name": "m",
            "entities": [table("orders.2024 (copy)"), table("orders.2025")],
        }),
        json!({
            "orders.2024 (copy)": rows("orders.2024 (copy)", json!([["Lima"], ["LIMA"]])),
            "orders.2025": rows("orders.2025", json!([["Quito"]])),
        }),
        json!({
            "schema_version": "1.0.0",
            "pages": [{
                "page_id": "p",
                "name": "Page",
                "visuals": [{
                    "visual_id": "v",
                    "intent": "table",
                    "bindings": [binding("orders.2025.Region"), binding("orders.2024 (copy).Region")],
                }],
            }],
        }),
    );
    let (_, content) = written
        .iter()
        .find(|(path, _)| path.ends_with("/visual.json"))
        .unwrap();
    let document: Value = serde_json::from_str(content).unwrap();
    let projections = &document["visual"]["query"]["queryState"]["Values"]["projections"];
    assert!(projections[0].get("displayName").is_none());
    assert_eq!(projections[1]["displayName"], "Region");
    let shown: Vec<(&str, &str)> = projections
        .as_array()
        .unwrap()
        .iter()
        .map(|item| {
            let column = &item["field"]["Column"];
            (
                column["Expression"]["SourceRef"]["Entity"]
                    .as_str()
                    .unwrap(),
                column["Property"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(shown.len(), 2);
    assert_eq!(shown[0], ("orders.2025", "Region"));
    assert_eq!(shown[1].0, "orders.2024 (copy)");
    assert!(shown[1].1.starts_with("__bridge_case_"), "{}", shown[1].1);
}

#[test]
fn visuals_keep_the_aggregation_they_choose() {
    let field = |name: &str| json!({"kind": "field_ref", "name": name, "entity": "", "data_type": "decimal"});
    let sum = |child: Value| json!({"kind": "agg", "name": "sum", "children": [child]});
    let doubled = binary("mul", field("Amount"), literal(json!(2)));
    let column = |name: &str, kind: &str| json!({"name": name, "data_type": kind});
    let bindings: Vec<Value> = [
        ("Total", "avg"),
        ("Total", "sum"),
        ("Double", "avg"),
        ("Ratio", "avg"),
        ("Order", "count"),
        ("Day", "year"),
    ]
    .iter()
    .enumerate()
    .map(|(index, (name, aggregation))| {
        json!({
            "binding_id": index.to_string(), "field_name": name, "role": "value",
            "aggregation": aggregation, "format_string": "0",
        })
    })
    .collect();
    let request = json!({
        "protocol": PROTOCOL,
        "operation": "build_project",
        "model": {
            "schema_version": "2.0.0",
            "name": "m",
            "entities": [{"name": "Sales", "fields": [
                column("Amount", "decimal"), column("Order", "string"), column("Day", "date"),
            ]}],
            "metrics": [
                {"name": "Total", "entity": "Sales", "expression": sum(field("Amount"))},
                {"name": "Double", "entity": "Sales", "expression": sum(doubled)},
                {"name": "Ratio", "entity": "Sales", "expression": binary("div", sum(field("Amount")), sum(field("Amount")))},
            ],
        },
        "datasets": {"Sales": {
            "name": "Sales", "columns": ["Amount", "Order", "Day"], "rows": [[1.5, "a", "2024-01-02"]],
        }},
        "presentation": {"schema_version": "1.0.0", "pages": [{
            "page_id": "p", "name": "Page",
            "visuals": [{"visual_id": "v", "intent": "table", "bindings": bindings}],
        }]},
    });
    let output = process_request(&serde_json::to_vec(&request).unwrap()).unwrap();
    let project = &output["project"];
    let visual = project["files"]
        .as_array()
        .unwrap()
        .iter()
        .find(|file| {
            file["relative_path"]
                .as_str()
                .unwrap()
                .ends_with("/visual.json")
        })
        .unwrap();
    let document: Value = serde_json::from_str(visual["content"].as_str().unwrap()).unwrap();
    let shown: Vec<Value> = document["visual"]["query"]["queryState"]["Values"]["projections"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| json!([item["queryRef"], item["displayName"], item["format"]]))
        .collect();
    assert_eq!(
        json!(shown),
        json!([
            ["Avg(Sales.Amount)", "Total", "0"],
            ["Sales.Total", null, "0"],
            ["Sales.Double (avg)", "Double", "0"],
            ["Sales.Ratio", null, "0"],
            ["CountNonNull(Sales.Order)", null, "0"],
            ["Sales.Day (year)", null, "0"],
        ])
    );
    let lost = project["approximations"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|note| note["category"] == "aggregation" && note["source"] == "v");
    assert_eq!(lost.count(), 1);
    let table = project["files"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| {
            f["relative_path"]
                .as_str()
                .unwrap()
                .ends_with("/Sales.tmdl")
        })
        .unwrap()["content"]
        .as_str()
        .unwrap();
    assert!(table.contains("column 'Day (year)' = ") && table.contains("YEAR("));
    assert!(table.contains("measure 'Double (avg)' = ") && table.contains("AVERAGEX('Sales', "));
}

#[test]
fn colors_that_power_bi_cannot_group_are_reported() {
    let binding =
        |name: &str, role: &str| json!({"binding_id": name, "field_name": name, "role": role});
    let visual = |id: &str, color: &str| {
        json!({
            "visual_id": id, "intent": "bar",
            "bindings": [binding("n", "x_axis"), binding(color, "color")],
        })
    };
    let request = json!({
        "protocol": PROTOCOL,
        "operation": "build_project",
        "model": {
            "schema_version": "2.0.0",
            "name": "m",
            "entities": [{"name": "T", "fields": [
                {"name": "n", "data_type": "integer"},
                {"name": "s", "data_type": "string"},
                {"name": "flag", "data_type": "boolean"},
            ]}],
            "parameters": [{"name": "Chosen", "data_type": "string", "default_value": "x"}],
        },
        "datasets": {"T": {"name": "T", "columns": ["n", "s", "flag"], "rows": [[1, "a", true]]}},
        "presentation": {"schema_version": "1.0.0", "pages": [{
            "page_id": "p", "name": "Page",
            "visuals": [visual("set", "flag"), visual("parameter", "Chosen"), visual("text", "s")],
        }]},
    });
    let output = process_request(&serde_json::to_vec(&request).unwrap()).unwrap();
    let told: Vec<&str> = output["project"]["approximations"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|note| note["category"] == "color")
        .map(|note| note["source"].as_str().unwrap())
        .collect();
    assert_eq!(told, ["parameter"]);
}

fn drawn_objects(intent: &str, origin: &str, roles: &[(&str, &str)]) -> Value {
    let bindings: Vec<Value> = roles
        .iter()
        .map(|(name, role)| {
            let aggregation = (*name == "n").then_some("sum");
            json!({"binding_id": name, "field_name": name, "role": role, "aggregation": aggregation})
        })
        .collect();
    let request = json!({
        "protocol": PROTOCOL,
        "operation": "build_project",
        "model": {"schema_version": "2.0.0", "name": "m", "entities": [{"name": "T", "fields": [
            {"name": "n", "data_type": "integer"},
            {"name": "s", "data_type": "string"},
            {"name": "flag", "data_type": "boolean"},
        ]}]},
        "datasets": {"T": {"name": "T", "columns": ["n", "s", "flag"], "rows": [[1, "a", true]]}},
        "presentation": {"schema_version": "1.0.0", "metadata": {"origin": origin}, "pages": [{
            "page_id": "p", "name": "Page", "visuals": [{
                "visual_id": "v", "intent": intent, "bindings": bindings,
                "properties": {"series_colors": {"true": "#112233", "false": "#445566", "other": "#778899"}},
            }],
        }]},
    });
    let output = process_request(&serde_json::to_vec(&request).unwrap()).unwrap();
    let mut files = output["project"]["files"].as_array().unwrap().iter();
    let visual = files
        .find(|file| {
            file["relative_path"]
                .as_str()
                .unwrap()
                .ends_with("/visual.json")
        })
        .unwrap();
    let visual: Value = serde_json::from_str(visual["content"].as_str().unwrap()).unwrap();
    visual["visual"]["objects"].clone()
}

#[test]
fn tables_show_totals_only_when_the_original_does() {
    let off = json!({"expr": {"Literal": {"Value": "false"}}});
    let table = [("s", "detail"), ("n", "value")];
    let matrix = [("s", "row"), ("flag", "column"), ("n", "value")];
    assert_eq!(
        drawn_objects("table", "tableau", &table)["total"],
        json!([{"properties": {"totals": off}}])
    );
    assert_eq!(
        drawn_objects("matrix", "tableau", &matrix)["subTotals"],
        json!([{"properties": {"rowSubtotals": off, "columnSubtotals": off}}])
    );
    assert!(drawn_objects("table", "power_bi", &table)["total"].is_null());
    assert!(drawn_objects("matrix", "power_bi", &matrix)["subTotals"].is_null());
}

#[test]
fn true_and_false_keep_their_colors() {
    let bars = [("s", "x_axis"), ("n", "y_axis"), ("flag", "color")];
    let colors = drawn_objects("stacked_column", "tableau", &bars)["dataPoint"].clone();
    let members: Vec<&str> = colors
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| {
            let compared = &entry["selector"]["data"][0]["scopeId"]["Comparison"];
            compared["Right"]["Literal"]["Value"].as_str().unwrap()
        })
        .collect();
    assert_eq!(members, ["true", "false"]);
}

#[test]
fn window_extrema_follow_one_consistent_date_axis() {
    let metric = |name: &str| {
        json!({"name":name,"entity":"T","data_type":"decimal","expression":{
            "kind":"window","name":name,"value":{"ordering_type":"Rows","order_fields":[]},"children":[{"kind":"agg","name":"sum","children":[{"kind":"measure_ref","name":"Amount"}]}]
        }})
    };
    let model = json!({"schema_version":"2.0.0","name":"m","entities":[{"name":"T","fields":[
        {"name":"Week","data_type":"date"},{"name":"Day","data_type":"date"},{"name":"n","data_type":"integer"}
    ]}],"metrics":[metric("min"),metric("max"),metric("sum"),metric("avg"),{"name":"Amount","entity":"T","data_type":"decimal",
        "expression":{"kind":"agg","name":"sum","children":[{"kind":"field_ref","name":"n"}]}},
        {"name":"Gap","entity":"T","data_type":"decimal","expression":binary("sub",
            json!({"kind":"measure_ref","name":"max"}),json!({"kind":"measure_ref","name":"min"}))}]});
    let visual = |id: &str, axis: &str| {
        json!({"visual_id":id,"intent":"line","bindings":[
            {"binding_id":"x","field_name":axis,"role":"x_axis"},
            {"binding_id":"y","field_name":"sum","role":"y_axis"},
            {"binding_id":"a","field_name":"min","role":"target_metric"},
            {"binding_id":"b","field_name":"max","role":"comparison_metric"}
        ]})
    };
    let written = files(
        model.clone(),
        json!({"T":{"name":"T","columns":["Week","Day","n"],"rows":[]}}),
        json!({"schema_version":"1.0.0","pages":[{"page_id":"p","name":"Page","visuals":[{
        "visual_id":"v","intent":"table","bindings":[
            {"binding_id":"a","field_name":"Week","role":"y_axis"},
            {"binding_id":"b","field_name":"n","role":"y_axis"},
            {"binding_id":"c","field_name":"avg","role":"label"},
            {"binding_id":"d","field_name":"max","role":"label"}
        ]}]}]}),
    );
    let (_, table) = written
        .iter()
        .find(|(path, _)| path.ends_with("/T.tmdl"))
        .unwrap();
    for op in ["AVERAGEX", "MAXX"] {
        assert!(table.contains(&format!(
            "{op}(ALLSELECTED('T'[Week], 'T'[n]), CALCULATE([Amount]))"
        )));
    }
    let card = json!({"visual_id":"c","intent":"kpi_card","bindings":[
        {"binding_id":"g","field_name":"Gap","role":"value"}
    ]});
    for (axis, extra, ambiguous) in [
        ("Week", None, false),
        ("Day", None, true),
        ("Week", Some(&card), true),
    ] {
        let mut visuals = vec![visual("a", "Week"), visual("b", axis)];
        visuals.extend(extra.cloned());
        let written = files(
            model.clone(),
            json!({"T":{"name":"T","columns":["Week","Day","n"],"rows":[]}}),
            json!({"schema_version":"1.0.0","pages":[{"page_id":"p","name":"Page","visuals":visuals}]}),
        );
        let (_, table) = written
            .iter()
            .find(|(path, _)| path.ends_with("/T.tmdl"))
            .unwrap();
        assert_eq!(
            table.contains("SUMX(ALLSELECTED('T'[Week]), CALCULATE([Amount]))"),
            axis == "Week"
        );
        for op in ["MINX", "MAXX"] {
            assert_eq!(
                table.contains(&format!(
                    "{op}(ALLSELECTED('T'[Week]), CALCULATE([Amount]))"
                )),
                !ambiguous
            );
        }
        assert_eq!(
            table.contains("WINDOW_MAX has no unambiguous visual partition"),
            ambiguous
        );
        assert!(!table.contains("ALLSELECTED('T')"));
    }
}

#[test]
fn what_the_report_loses_is_noted_once_per_visual_and_formula() {
    let field = |name: &str| json!({"kind": "field_ref", "name": name, "entity": "T", "data_type": "decimal"});
    let sum =
        |child: Value| json!({"kind": "agg", "name": "sum", "entity": "T", "children": [child]});
    let total =
        |kind: &str| json!({"kind": "lod", "name": kind, "children": [sum(field("n")), text("s")]});
    let running =
        json!({"kind": "window", "name": "sum", "entity": "T", "children": [sum(field("n"))]});
    let metric = |name: &str, kind: &str, expression: Value| json!({"name": name, "entity": "T", "data_type": kind, "expression": expression});
    let mut price = metric("Price", "decimal", sum(field("n")));
    price["format_string"] = json!("\"$\"#,##0");
    let binding =
        |name: &str, role: &str| json!({"binding_id": name, "field_name": name, "role": role});
    let visual = |id: &str, intent: &str, bindings: Value| json!({"visual_id": id, "intent": intent, "bindings": bindings});
    let colored = |color: &str| {
        json!([
            binding("s", "y_axis"),
            binding("Price", "x_axis"),
            binding(color, "color")
        ])
    };
    let looks = |id: &str, intent: &str, bindings: Value, properties: Value| {
        let mut shown = visual(id, intent, bindings);
        shown["properties"] = properties;
        shown
    };
    let plain = || json!([binding("s", "x_axis"), binding("Price", "y_axis")]);
    let paired = || {
        json!([
            binding("s", "x_axis"),
            binding("Price", "y_axis"),
            binding("Exact", "comparison_metric")
        ])
    };
    let up = json!({"axes": {"value": {"reversed": true}}});
    let rule = |source: &str, targets: Value| json!({"rule_id": format!("rule {source}"), "source_visual_id": source, "target_visual_ids": targets});
    let request = json!({
        "protocol": PROTOCOL,
        "operation": "build_project",
        "model": {
            "schema_version": "2.0.0",
            "name": "m",
            "entities": [{"name": "T", "fields": [
                {"name": "n", "data_type": "decimal"}, {"name": "s", "data_type": "string"},
            ]}],
            "metrics": [
                price,
                metric("Status", "string", json!({"kind": "agg", "name": "max", "children": [text("s")]})),
                metric("Names", "string", json!({"kind": "agg", "name": "count_distinct", "children": [text("s")]})),
                metric("Exact", "decimal", total("fixed")),
                metric("Finer", "decimal", binary("add", running.clone(), total("include"))),
                metric("Running", "decimal", running),
            ],
        },
        "datasets": {"T": {"name": "T", "columns": ["n", "s"], "rows": [[1.5, "a"]]}},
        "presentation": {"schema_version": "1.0.0", "pages": [{
            "page_id": "p", "name": "Page",
            "visuals": [
                visual("scaled", "bar", colored("Price")),
                visual("counted", "bar", colored("Names")),
                visual("status", "bar", colored("Status")),
                visual("places", "map", colored("Price")),
                visual("lost", "bar", json!([binding("gone", "color")])),
                visual("range", "slicer", json!([binding("Price", "value")])),
                visual("list", "slicer", json!([binding("s", "value")])),
                looks("turned", "column", plain(), up.clone()),
                looks("fallen", "waterfall", plain(), json!({"axes": {"category": {"reversed": true}}})),
                looks("paired", "combo", paired(), up.clone()),
                looks("upright", "combo", paired(), json!({"axes": {"value": {"reversed": true}, "second": {"reversed": false}}})),
                looks("grid", "table", plain(), up),
                looks("steps", "line", plain(), json!({"line_type": "step_after"})),
                looks("squared", "table", plain(), json!({"line_type": "step_after"})),
                looks("lined", "column", plain(), json!({"reference_lines": [{"compute": "constant", "value": 5.0}]})),
                looks("summed", "column", plain(), json!({"reference_lines": [{"compute": "sum", "scope": "table"}]})),
                looks("restored", "column", plain(), json!({"reference_lines": [{"compute": "average", "native": true}]})),
            ],
        }]},
        "interaction": {"schema_version": "1.1.0", "pages": [{
            "page_id": "p",
            "cross_filters": [rule("scaled", json!(["places"])), rule("status", json!(["elsewhere"]))],
        }]},
    });
    let output = process_request(&serde_json::to_vec(&request).unwrap()).unwrap();
    let project = &output["project"];
    let notes = project["approximations"].as_array().unwrap();
    let told = |category: &str| -> Vec<&str> {
        notes
            .iter()
            .filter(|note| note["category"] == category)
            .map(|note| note["source"].as_str().unwrap())
            .collect()
    };
    assert_eq!(told("measure_color"), ["status"]);
    assert_eq!(told("axis_direction"), ["fallen", "paired", "grid"]);
    assert_eq!(told("line_type"), ["squared"]);
    assert_eq!(told("analytics_line"), ["summed"]);
    assert_eq!(told("formula_blank"), ["Finer", "Running"]);
    assert!(told("formula_approximate").is_empty());
    assert_eq!(told("interaction_cross_filter"), ["status"]);
    assert_eq!(told("interaction_slicer"), ["range"]);
    let table = project["files"]
        .as_array()
        .unwrap()
        .iter()
        .find(|file| file["relative_path"] == format!("{TABLES}T.tmdl"))
        .unwrap()["content"]
        .as_str()
        .unwrap();
    assert!(table.contains("SUMX(SUMMARIZE('T', 'T'[s]), CALCULATE(SUM('T'[n])))"));
    assert!(
        table.contains("\t\tformatString: \"\"\"$\"\"#,##0\"\n"),
        "{table}"
    );
}

#[test]
fn the_report_registers_each_picture_once() {
    let digest = "ab".repeat(32);
    let image = json!({"image": {"sha256": digest, "content_type": "image/svg+xml"}});
    let visual = |id: &str| json!({"visual_id": id, "intent": "image", "properties": image});
    let written = files(
        json!({"schema_version": "2.0.0", "name": "m"}),
        json!({}),
        json!({
            "schema_version": "1.0.0",
            "pages": [
                {"page_id": "a", "name": "A", "visuals": [visual("1"), visual("2")]},
                {"page_id": "b", "name": "B", "visuals": [visual("3")]},
            ],
        }),
    );
    let (_, content) = written
        .iter()
        .find(|(path, _)| path == "m.Report/definition/report.json")
        .unwrap();
    let report: Value = serde_json::from_str(content).unwrap();
    let name = format!("{digest}.svg");
    assert_eq!(
        report["resourcePackages"],
        json!([{
            "name": "RegisteredResources",
            "type": "RegisteredResources",
            "items": [{"name": name, "path": name, "type": "Image"}],
        }])
    );
}

#[test]
fn columns_without_data_leave_no_reference_behind() {
    let sum = |name: &str| {
        json!({"kind": "agg", "name": "sum", "entity": "T", "children": [
            {"kind": "field_ref", "name": name, "entity": "", "data_type": "decimal"},
        ]})
    };
    let model = json!({
        "schema_version": "2.0.0", "name": "m",
        "entities": [
            {"name": "T", "fields": [
                {"name": "s", "data_type": "string"},
                {"name": "n", "data_type": "decimal"},
                {"name": "Gone", "data_type": "decimal"},
                {"name": "Lost", "data_type": "string", "expression": call("upper", json!([text("Gone")]))},
                {"name": "Kept", "data_type": "string", "expression": call("upper", json!([text("s")]))},
            ]},
            {"name": "U", "fields": [{"name": "k", "data_type": "string"}, {"name": "Gone", "data_type": "string"}]},
        ],
        "relationships": [
            {"name": "broken", "from_entity": "T", "from_fields": ["Gone"], "to_entity": "U", "to_fields": ["k"]},
            {"name": "whole", "from_entity": "T", "from_fields": ["s"], "to_entity": "U", "to_fields": ["k"]},
        ],
        "metrics": [
            {"name": "Lost total", "entity": "T", "expression": sum("Gone")},
            {"name": "Kept total", "entity": "T", "expression": sum("n")},
        ],
        "filters": [{
            "name": "narrow", "target": text("Gone"), "operator": "in", "values": [1], "applies_to": [],
        }],
    });
    let datasets = json!({
        "T": {"name": "T", "columns": ["s", "n"], "rows": [["a", 1.5]]},
        "U": {"name": "U", "columns": ["k", "Gone"], "rows": [["a", "b"]]},
    });
    let visual = |id: &str, bindings: &[(&str, &str, Value)]| {
        let bindings: Vec<Value> = bindings
            .iter()
            .map(|(name, role, sort)| json!({"binding_id": name, "field_name": name, "role": role, "sort_order": sort}))
            .collect();
        json!({"visual_id": id, "intent": "bar", "bindings": bindings})
    };
    let presentation = json!({"schema_version": "1.0.0", "doc_id": "d", "pages": [{"page_id": "p", "name": "Page", "visuals": [
        visual("mixed", &[
            ("s", "y_axis", Value::Null), ("Kept total", "x_axis", Value::Null),
            ("T.Gone", "x_axis", json!("desc")), ("T.Gone", "color", Value::Null),
        ]),
        visual("empty", &[("T.Gone", "x_axis", Value::Null)]),
    ]}]});
    let exported = project(model, datasets, presentation);
    let mut contents = Vec::new();
    for file in exported["files"].as_array().unwrap() {
        contents.push((
            file["relative_path"].as_str().unwrap(),
            file["content"].as_str().unwrap(),
        ));
    }
    let read = |end: &str| {
        let found = contents.iter().find(|(path, _)| path.ends_with(end));
        found.unwrap().1
    };
    let table = read("/tables/T.tmdl");
    assert!(!table.contains("Gone"), "{table}");
    for line in [
        "\tcolumn 'Lost' = BLANK()",
        "\tcolumn 'Kept' = UPPER('T'[s])",
        "\tmeasure 'Lost total' = BLANK()",
        "\tmeasure 'Kept total' = SUM('T'[n])",
    ] {
        assert!(table.lines().any(|found| found == line), "{line}\n{table}");
    }
    assert!(read("/tables/U.tmdl").contains("Gone"));
    let relationships = read("/relationships.tmdl");
    assert!(relationships.contains("whole") && !relationships.contains("broken"));
    for (path, content) in &contents {
        if path.contains(".Report/") {
            assert!(!content.contains("Gone"), "{path}\n{content}");
        }
    }
    let told = |category: &str| -> Vec<&str> {
        let notes = exported["approximations"].as_array().unwrap().iter();
        notes
            .filter(|note| note["category"] == category)
            .map(|note| note["source"].as_str().unwrap())
            .collect()
    };
    assert_eq!(told("formula_blank"), ["Lost", "Lost total"]);
    assert_eq!(told("filter"), ["narrow"]);
    assert_eq!(told("missing_field"), ["mixed", "mixed", "empty"]);
    assert_eq!(told("tmdl_table"), ["T"]);
}

#[test]
fn custom_report_palette_writes_theme_resource() {
    let written = files(
        json!({"schema_version": "2.0.0", "name": "m"}),
        json!({}),
        json!({
            "schema_version": "1.0.0",
            "theme": {
                "color_palette": ["#4E79A7", "#F28E2B", "#E15759"],
                "background_color": "#FAFAFA"
            },
            "pages": [{"page_id": "p", "name": "Page"}]
        }),
    );
    let (_, report_raw) = written
        .iter()
        .find(|(path, _)| path == "m.Report/definition/report.json")
        .unwrap();
    let report: Value = serde_json::from_str(report_raw).unwrap();
    assert_eq!(
        report["themeCollection"]["customTheme"]["name"],
        "dataviz_theme.json"
    );
    assert_eq!(
        report["resourcePackages"][0]["items"][0],
        json!({"name": "dataviz_theme.json", "path": "dataviz_theme.json", "type": "CustomTheme"})
    );
    let (_, theme_raw) = written
        .iter()
        .find(|(path, _)| path == "m.Report/StaticResources/RegisteredResources/dataviz_theme.json")
        .unwrap();
    let theme: Value = serde_json::from_str(theme_raw).unwrap();
    assert_eq!(
        theme["dataColors"],
        json!(["#4E79A7", "#F28E2B", "#E15759"])
    );
    assert_eq!(theme["background"], "#FAFAFA");
}

#[test]
fn measures_that_can_be_blank_keep_the_result_of_the_engine() {
    let cases = [
        (
            "Gap",
            r#"{"kind":"binary","op":"sub","children":[{"kind":"measure_ref","name":"A"},{"kind":"measure_ref","name":"B"}]}"#,
            "(VAR __left0 = [A] VAR __right0 = [B] RETURN IF(ISBLANK(__left0) || ISBLANK(__right0), BLANK(), __left0 - __right0))",
        ),
        (
            "Product",
            r#"{"kind":"binary","op":"mul","children":[{"kind":"measure_ref","name":"A"},{"kind":"measure_ref","name":"B"}]}"#,
            "([A] * [B])",
        ),
        (
            "Rate",
            r#"{"kind":"binary","op":"div","children":[{"kind":"measure_ref","name":"A"},{"kind":"measure_ref","name":"B"}]}"#,
            "DIVIDE([A], [B])",
        ),
        (
            "Opposite",
            r#"{"kind":"unary","op":"neg","children":[{"kind":"measure_ref","name":"A"}]}"#,
            "-[A]",
        ),
        (
            "More rows",
            r#"{"kind":"binary","op":"add","children":[{"kind":"measure_ref","name":"N"},{"kind":"literal","value":1}]}"#,
            "([N] + 1)",
        ),
        (
            "Low",
            r#"{"kind":"conditional","children":[{"kind":"binary","op":"lt","children":[{"kind":"measure_ref","name":"A"},{"kind":"literal","value":5}]},{"kind":"literal","value":1},{"kind":"literal","value":0}]}"#,
            "IF((VAR __left1 = [A] RETURN IF(ISBLANK(__left1), BLANK(), __left1 < 5)), 1, 0)",
        ),
        (
            "High",
            r#"{"kind":"conditional","children":[{"kind":"binary","op":"gt","children":[{"kind":"measure_ref","name":"A"},{"kind":"literal","value":5}]},{"kind":"literal","value":1},{"kind":"literal","value":0}]}"#,
            "IF(([A] > 5), 1, 0)",
        ),
        (
            "Nothing",
            r#"{"kind":"binary","op":"eq","children":[{"kind":"measure_ref","name":"A"},{"kind":"literal","value":0}]}"#,
            "([A] == 0)",
        ),
        (
            "Filled",
            r#"{"kind":"binary","op":"sub","children":[{"kind":"func","name":"coalesce","children":[{"kind":"measure_ref","name":"A"},{"kind":"literal","value":0}]},{"kind":"func","name":"coalesce","children":[{"kind":"measure_ref","name":"B"},{"kind":"literal","value":0}]}]}"#,
            "(COALESCE([A], 0) - COALESCE([B], 0))",
        ),
        (
            "Later rows",
            r#"{"kind":"binary","op":"add","children":[{"kind":"measure_ref","name":"More rows"},{"kind":"literal","value":1}]}"#,
            "([More rows] + 1)",
        ),
        (
            "Power BI product",
            r#"{"kind":"binary","op":"sub","children":[{"kind":"conditional","children":[{"kind":"binary","op":"eq","children":[{"kind":"binary","op":"mul","children":[{"kind":"measure_ref","name":"A"},{"kind":"measure_ref","name":"B"}]},{"kind":"literal","value":null}]},{"kind":"literal","value":0},{"kind":"binary","op":"mul","children":[{"kind":"measure_ref","name":"A"},{"kind":"measure_ref","name":"B"}]}]},{"kind":"literal","value":1}]}"#,
            "(([A] * [B]) - 1)",
        ),
        (
            "Power BI gap",
            r#"{"kind":"conditional","children":[{"kind":"binary","op":"eq","children":[{"kind":"measure_ref","name":"A"},{"kind":"literal","value":null}]},{"kind":"conditional","children":[{"kind":"binary","op":"eq","children":[{"kind":"measure_ref","name":"B"},{"kind":"literal","value":null}]},{"kind":"literal","value":null},{"kind":"binary","op":"sub","children":[{"kind":"literal","value":0},{"kind":"measure_ref","name":"B"}]}]},{"kind":"binary","op":"sub","children":[{"kind":"measure_ref","name":"A"},{"kind":"conditional","children":[{"kind":"binary","op":"eq","children":[{"kind":"measure_ref","name":"B"},{"kind":"literal","value":null}]},{"kind":"literal","value":0},{"kind":"measure_ref","name":"B"}]}]}]}"#,
            "([A] - [B])",
        ),
        (
            "Present",
            r#"{"kind":"conditional","children":[{"kind":"binary","op":"ne","children":[{"kind":"measure_ref","name":"A"},{"kind":"literal","value":null}]},{"kind":"binary","op":"sub","children":[{"kind":"measure_ref","name":"A"},{"kind":"literal","value":1}]},{"kind":"literal","value":0}]}"#,
            "IF(NOT ISBLANK([A]), ([A] - 1), 0)",
        ),
    ];
    let metric = |name: &str, expression: Value| json!({"name": name, "entity": "T", "data_type": "decimal", "expression": expression});
    let total = |name: &str, field: &str| {
        let field = json!({"kind": "field_ref", "name": field, "entity": "T"});
        json!({"kind": "agg", "name": name, "entity": "T", "children": [field]})
    };
    let mut metrics: Vec<Value> = cases
        .iter()
        .rev()
        .map(|(name, source, _)| metric(name, serde_json::from_str(source).unwrap()))
        .collect();
    metrics.push(metric("A", total("sum", "n")));
    metrics.push(metric("B", total("sum", "k")));
    metrics.push(metric("N", total("count", "n")));
    let written = files(
        json!({"schema_version": "2.0.0", "name": "m", "metrics": metrics, "entities": [{"name": "T", "fields": [
            {"name": "n", "data_type": "integer"}, {"name": "k", "data_type": "integer"}]}]}),
        json!({"T": {"name": "T", "columns": ["n", "k"], "rows": [[1, 2]]}}),
        json!({"schema_version": "1.0.0", "pages": []}),
    );
    let (_, table) = written
        .iter()
        .find(|(path, _)| path.ends_with("/T.tmdl"))
        .unwrap();
    for (name, _, expected) in cases {
        let name = format!("'{name}'");
        let body = table
            .split(&format!("measure {name} = "))
            .nth(1)
            .unwrap_or_default();
        let body = body.trim_start_matches("```").trim_start();
        assert!(body.starts_with(&format!("{expected}\n")), "{name}: {body}");
    }
}
