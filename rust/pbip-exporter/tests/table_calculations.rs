use pbip_exporter::model::PROTOCOL;
use pbip_exporter::process_request;
use serde_json::{Value, json};

struct Exported(Value);

impl Exported {
    fn content(&self, end: &str) -> &str {
        self.0["files"]
            .as_array()
            .unwrap()
            .iter()
            .find(|file| file["relative_path"].as_str().unwrap().ends_with(end))
            .unwrap()["content"]
            .as_str()
            .unwrap()
    }

    fn table(&self) -> &str {
        self.content("/tables/T.tmdl")
    }

    fn visuals(&self) -> Vec<Value> {
        self.0["files"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|file| {
                file["relative_path"]
                    .as_str()
                    .unwrap()
                    .ends_with("/visual.json")
            })
            .map(|file| serde_json::from_str(file["content"].as_str().unwrap()).unwrap())
            .collect()
    }

    fn blank(&self) -> bool {
        self.0["approximations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|note| note["category"] == "formula_blank")
    }
}

fn field(name: &str) -> Value {
    json!({"kind": "field_ref", "name": name})
}

fn amount() -> Value {
    json!({"kind": "measure_ref", "name": "Amount"})
}

fn window(op: &str, children: Vec<Value>) -> Value {
    json!({"kind": "window", "name": "lookup", "op": op, "children": children})
}

fn along(body: Value, dimensions: &[&str], count: usize) -> Value {
    let mut children = vec![body];
    children.extend(dimensions.iter().map(|name| field(name)));
    window(&format!("along:{count}"), children)
}

fn visual(id: &str, columns: &[&str], properties: Value) -> Value {
    let mut bindings: Vec<Value> = columns
        .iter()
        .map(|name| json!({"binding_id": name, "field_name": name, "role": "row"}))
        .collect();
    bindings.push(json!({"binding_id": "y", "field_name": "Moved", "role": "value"}));
    json!({"visual_id": id, "intent": "table", "bindings": bindings, "properties": properties})
}

fn export(moved: Value, regions: [&str; 2], visuals: Vec<Value>, filters: Value) -> Exported {
    export_as("decimal", moved, regions, visuals, filters)
}

fn export_as(
    kind: &str,
    moved: Value,
    regions: [&str; 2],
    visuals: Vec<Value>,
    filters: Value,
) -> Exported {
    export_from("", kind, moved, regions, visuals, filters)
}

fn export_from(
    origin: &str,
    kind: &str,
    moved: Value,
    regions: [&str; 2],
    visuals: Vec<Value>,
    filters: Value,
) -> Exported {
    let pages = json!([{"page_id": "p", "name": "Page", "visuals": visuals}]);
    let interactions = json!([{"page_id": "p", "filters": filters}]);
    export_pages(origin, kind, moved, regions, pages, interactions)
}

fn export_pages(
    origin: &str,
    kind: &str,
    moved: Value,
    regions: [&str; 2],
    pages: Value,
    interactions: Value,
) -> Exported {
    let sum = json!({"kind": "agg", "name": "sum", "children": [field("n")]});
    let request = json!({
        "protocol": PROTOCOL,
        "operation": "build_project",
        "model": {
            "schema_version": "2.0.0",
            "name": "m",
            "entities": [{"name": "T", "fields": [
                {"name": "Year", "data_type": "integer"},
                {"name": "Quarter", "data_type": "integer"},
                {"name": "Region", "data_type": "string"},
                {"name": "n", "data_type": "decimal"},
            ]}],
            "metrics": [
                {"name": "Amount", "entity": "T", "data_type": "decimal", "expression": sum},
                {"name": "Moved", "entity": "T", "data_type": kind, "expression": moved},
            ],
        },
        "datasets": {"T": {
            "name": "T",
            "columns": ["Year", "Quarter", "Region", "n"],
            "rows": [[2017, 1, regions[0], 1.5], [2017, 2, regions[1], 2.5]],
        }},
        "presentation": {"schema_version": "1.0.0", "metadata": {"origin": origin}, "pages": pages},
        "interaction": {"schema_version": "1.1.0", "pages": interactions},
    });
    let output = process_request(&serde_json::to_vec(&request).unwrap()).unwrap();
    Exported(output["project"].clone())
}

fn shown(moved: Value, properties: Value) -> Exported {
    let sheet = visual("v", &["Year", "Quarter"], properties);
    export(moved, ["East", "West"], vec![sheet], json!([]))
}

fn running() -> Value {
    along(window("sum:*:0", vec![amount()]), &["Quarter"], 1)
}

#[test]
fn a_running_total_restarts_in_each_partition() {
    let exported = shown(running(), json!({}));
    let expected = [
        "IF(ISINSCOPE('T'[Year]) && ISINSCOPE('T'[Quarter]),",
        "VAR __c1 = SELECTEDVALUE('T'[Quarter])",
        "VAR __rows = CALCULATETABLE(ADDCOLUMNS(SUMMARIZE('T', 'T'[Year], 'T'[Quarter]), \"@v0\", [Amount]), ALLSELECTED(), VALUES('T'[Year]))",
        "VAR __placed = ADDCOLUMNS(__rows, \"@n\", ROWNUMBER(__rows, ORDERBY('T'[Quarter], ASC BLANKS FIRST)))",
        "VAR __own_row = FILTER(__placed, 'T'[Quarter] == __c1)",
        "VAR __shown = ADDCOLUMNS(__own_row, \"@w0\", (VAR __at = [@n] RETURN SUMX(FILTER(__placed, [@n] <= __at), [@v0])))",
        "RETURN MAXX(__shown, [@w0])",
        ")",
    ]
    .map(|line| format!("\t\t{line}\n"))
    .concat();
    assert!(exported.table().contains(&expected), "{}", exported.table());
    assert!(!exported.blank());
}

#[test]
fn a_running_product_stops_at_the_first_missing_value() {
    let binary = |op: &str, left: Value, right: Value| json!({"kind":"binary","op":op,"children":[left, right]});
    let literal = |value: Value| json!({"kind":"literal","value":value,"data_type":"decimal"});
    let placed = binary(
        "eq",
        window("count:*:0", vec![amount()]),
        window("index", vec![]),
    );
    let total = binary(
        "mul",
        literal(json!(1)),
        window("product:*:0", vec![amount()]),
    );
    let body = json!({"kind":"conditional","children":[placed, total, literal(Value::Null)]});
    let exported = shown(along(body, &["Quarter"], 1), json!({}));
    let table = exported.table();
    assert!(!exported.blank(), "{table}");
    assert!(table.contains("PRODUCTX(FILTER(__placed, [@n] <= __at), [@v0])"));
    assert!(table.contains("COALESCE(COUNTX(FILTER(__placed, [@n] <= __at), [@v0]), 0)"));
}

#[test]
fn table_calculations_follow_the_order_of_the_sheet() {
    let previous = along(window("lookup:-1", vec![amount()]), &["Quarter"], 1);
    let sorts = json!({"query_sort": [
        {"expression": field("Year"), "direction": "asc"},
        {"expression": field("Quarter"), "direction": "desc"},
    ]});
    let exported = shown(previous.clone(), sorts);
    let table = exported.table();
    assert!(table.contains("ORDERBY('T'[Quarter], DESC BLANKS LAST)"));
    assert!(table.contains("MAXX(FILTER(__placed, [@n] = __at - 1), [@v0])"));
    let by_measure = json!({"query_sort": [
        {"expression": amount(), "direction": "desc"},
        {"expression": field("Quarter"), "direction": "asc"},
    ]});
    let exported = shown(previous, by_measure);
    assert!(
        exported
            .table()
            .contains("ORDERBY([@o0], DESC BLANKS LAST, 'T'[Quarter], ASC BLANKS FIRST)")
    );
}

#[test]
fn shares_and_ranks_do_not_need_an_order() {
    let share = json!({"kind": "binary", "op": "div", "children": [
        amount(), window("total", vec![amount()]),
    ]});
    let exported = shown(along(share, &["Quarter"], 1), json!({}));
    let table = exported.table();
    assert!(table.contains("VAR __t0 = CALCULATE([Amount], ALLSELECTED(), VALUES('T'[Year]))"));
    assert!(!table.contains("ROWNUMBER") && !exported.blank());
    let rank = window("rank:competition:desc", vec![amount()]);
    let exported = shown(along(rank, &["Quarter"], 1), json!({}));
    let table = exported.table();
    assert!(table.contains("COUNTROWS(FILTER(__ranked, [@r] > __of)) + 1"));
    assert!(table.contains("ROUND("));
    assert!(!table.contains("ROWNUMBER") && !exported.blank());
}

#[test]
fn last_uses_the_existing_marks_of_the_partition() {
    let last = along(window("last", vec![]), &["Quarter"], 1);
    let exported = shown(last, json!({}));
    let table = exported.table();
    assert!(table.contains("COUNTROWS(__placed) - [@n]"), "{table}");
    assert!(table.contains("ALLSELECTED(), VALUES('T'[Year])"));
    assert!(!table.contains("ERROR("));
}

#[test]
fn a_missing_cell_stops_the_calculation() {
    let position = along(window("index", vec![]), &["Quarter", "Year"], 1);
    let exported = shown(position, json!({}));
    let table = exported.table();
    assert!(table.contains("IF(__at_row <> __at_cell, ERROR(\"This table calculation needs a value in every cell that it crosses\"), MAXX(__shown, [@w0]))"));
    assert!(
        table.contains("VAR __cells = CALCULATETABLE(SUMMARIZE('T', 'T'[Quarter]), ALLSELECTED())")
    );
}

#[test]
fn each_layout_reads_its_own_measure() {
    let visuals = vec![
        visual("a", &["Year", "Quarter"], json!({})),
        visual("b", &["Quarter"], json!({})),
        visual("c", &["Year", "Quarter"], json!({})),
    ];
    let exported = export(running(), ["East", "West"], visuals, json!([]));
    assert_eq!(exported.table().matches("\tmeasure 'Moved").count(), 2);
    let mut names: Vec<(String, String)> = exported
        .visuals()
        .iter()
        .map(|document| {
            let values = &document["visual"]["query"]["queryState"]["Values"]["projections"];
            let last = values.as_array().unwrap().last().unwrap();
            (
                last["queryRef"].as_str().unwrap().to_owned(),
                last["nativeQueryRef"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    names.sort();
    let named = |reference: &str| (reference.to_owned(), "Moved".to_owned());
    assert_eq!(names, ["T.Moved", "T.Moved", "T.Moved 2"].map(named));
}

#[test]
fn a_calculation_that_could_differ_stays_blank() {
    let by_region = || along(window("sum:*:0", vec![amount()]), &["Region"], 1);
    let sheet = |columns: &[&str]| vec![visual("v", columns, json!({}))];
    let ordered = export(by_region(), ["East", "West"], sheet(&["Region"]), json!([]));
    assert!(!ordered.blank());
    let filter = json!([{
        "filter_id": "f", "name": "f", "target_field": "measure:T.Amount", "operator": "gt",
        "values": [2], "scope": "visual", "target_visual_ids": ["v"],
    }]);
    for (exported, reason) in [
        (
            export(by_region(), ["a-b", "ab"], sheet(&["Region"]), json!([])),
            "Power BI can order the text of 'Region' in another way",
        ),
        (
            export(by_region(), ["East", "West"], sheet(&["Region"]), filter),
            "a value filter of the visual changes the rows of a table calculation",
        ),
        (
            export(by_region(), ["East", "West"], sheet(&["Year"]), json!([])),
            "a table calculation runs along a field that the visual does not show",
        ),
        (
            export(by_region(), ["East", "West"], vec![], json!([])),
            "a table calculation needs a visual that shows it",
        ),
    ] {
        assert!(exported.blank(), "{reason}");
        let table = exported.table();
        assert!(table.contains(reason), "{table}");
        assert!(!table.contains("__placed"), "{table}");
    }
}

#[test]
fn a_filter_on_a_table_calculation_is_told_and_keeps_the_calculation() {
    let running = along(window("sum:*:0", vec![amount()]), &["Region"], 1);
    let filter = json!([{
        "filter_id": "v::filter_0", "name": "Moved", "target_field": "measure:T.Moved", "operator": "lte",
        "values": [2], "scope": "visual", "target_visual_ids": ["v"],
    }]);
    let sheet = vec![visual("v", &["Region"], json!({}))];
    let exported = export(running, ["East", "West"], sheet, filter);
    assert!(!exported.blank());
    let mut notes = exported.0["approximations"].as_array().unwrap().iter();
    assert!(notes.any(|note| note["category"] == "filter" && note["source"] == "v"));
    let files = exported.0["files"].as_array().unwrap();
    let is_filtered = files.iter().any(|file| {
        file["relative_path"]
            .as_str()
            .unwrap()
            .ends_with("/visual.json")
            && file["content"].as_str().unwrap().contains("filterConfig")
    });
    assert!(!is_filtered);
}

#[test]
fn a_filter_on_a_table_calculation_blanks_the_marks_that_it_hides() {
    let running = along(window("sum:*:0", vec![amount()]), &["Region"], 1);
    let filter = |operator: &str, values: Value| {
        json!([{
            "filter_id": "v::filter_0", "name": "Moved", "target_field": "measure:T.Moved", "operator": operator,
            "values": values, "scope": "visual", "target_visual_ids": ["v"],
        }])
    };
    let bar = |measure: &str, properties: Value| {
        vec![json!({"visual_id": "v", "intent": "bar", "bindings": [
            {"binding_id": "x", "field_name": "Region", "role": "y_axis"},
            {"binding_id": "y", "field_name": measure, "role": "x_axis"},
        ], "properties": properties})]
    };
    let is_told = |exported: &Exported| {
        let mut notes = exported.0["approximations"].as_array().unwrap().iter();
        notes.any(|note| note["category"] == "filter")
    };
    for (operator, values, test) in [
        ("lte", json!([2]), "NOT ISBLANK([Moved]) && [Moved] <= 2"),
        (
            "between",
            json!([1, 2.5]),
            "NOT ISBLANK([Moved]) && [Moved] >= 1 && [Moved] <= 2.5",
        ),
        (
            "in",
            json!(["a\"b", "c"]),
            "(EXACT([Moved], \"a\"\"b\") || EXACT([Moved], \"c\"))",
        ),
        ("is_not_null", json!([]), "NOT ISBLANK([Moved])"),
    ] {
        let visuals = bar("Moved", json!({}));
        let exported = export(
            running.clone(),
            ["East", "West"],
            visuals,
            filter(operator, values),
        );
        assert!(!is_told(&exported) && !exported.blank());
        let expected = format!("measure 'Moved 2' = IF({test}, [Moved])");
        assert!(exported.table().contains(&expected), "{}", exported.table());
        let shown = exported.visuals()[0].to_string();
        assert!(
            shown.contains("T.Moved 2") && !shown.contains("filterConfig"),
            "{shown}"
        );
    }
    let hidden = export(
        running.clone(),
        ["East", "West"],
        bar("Amount", json!({})),
        filter("gt", json!([2])),
    );
    let table = hidden.table();
    assert!(!is_told(&hidden));
    assert!(
        table.contains("IF(NOT ISBLANK([Moved 2]) && [Moved 2] > 2, [Amount])"),
        "{table}"
    );
    for (properties, operator) in [(json!({"keep_blank_rows": true}), "lte"), (json!({}), "ne")] {
        let exported = export(
            running.clone(),
            ["East", "West"],
            bar("Moved", properties),
            filter(operator, json!([2])),
        );
        assert!(is_told(&exported) && !exported.table().contains("Moved 2"));
    }
}

#[test]
fn a_filter_on_a_table_calculation_stays_on_its_page_and_leaves_the_others() {
    let running = along(window("sum:*:0", vec![amount()]), &["Region"], 1);
    let bar = json!({"visual_id": "v", "intent": "bar", "bindings": [
        {"binding_id": "x", "field_name": "Region", "role": "y_axis"},
        {"binding_id": "y", "field_name": "Amount", "role": "x_axis"},
    ]});
    let filter = |field: &str, operator: &str, value: Value| {
        json!({"filter_id": "same", "name": field, "target_field": field, "operator": operator,
            "values": [value], "scope": "visual", "target_visual_ids": ["v"]})
    };
    let pages = json!([
        {"page_id": "p", "name": "One", "visuals": [bar]},
        {"page_id": "q", "name": "Two", "visuals": [bar]},
    ]);
    let interactions = json!([
        {"page_id": "p", "filters": [filter("measure:T.Moved", "lte", json!(2)), filter("T.Region", "in", json!("East"))]},
        {"page_id": "q", "filters": [filter("measure:T.Moved", "gt", json!(2))]},
    ]);
    let exported = export_pages(
        "",
        "decimal",
        running,
        ["East", "West"],
        pages,
        interactions,
    );
    let table = exported.table();
    for test in ["<= 2", "> 2"] {
        let shown = format!("IF(NOT ISBLANK([Moved]) && [Moved] {test}, [Amount])");
        let hidden = format!("IF(NOT ISBLANK([Moved 2]) && [Moved 2] {test}, [Amount])");
        assert!(table.contains(&shown) || table.contains(&hidden), "{table}");
    }
    assert!(!table.contains("> 2 && ") && !table.contains("<= 2 && "));
    let filtered: Vec<bool> = exported
        .visuals()
        .iter()
        .map(|visual| visual.to_string().contains("filterConfig"))
        .collect();
    assert_eq!(filtered.iter().filter(|has| **has).count(), 1);
    let notes = exported.0["approximations"].as_array().unwrap();
    assert!(!notes.iter().any(|note| note["category"] == "filter"));
}

#[test]
fn a_value_filter_of_another_page_leaves_a_calculation_alone() {
    let running = along(window("sum:*:0", vec![amount()]), &["Year", "Quarter"], 2);
    let sheet = visual("v", &["Year", "Quarter"], json!({}));
    let hidden = json!([{"filter_id": "f", "name": "Amount", "target_field": "measure:T.Amount",
        "operator": "gt", "values": [2], "scope": "visual", "target_visual_ids": ["v"]}]);
    for (page, is_blank) in [("q", false), ("p", true)] {
        let exported = export_pages(
            "",
            "decimal",
            running.clone(),
            ["East", "West"],
            json!([{"page_id": "p", "name": "One", "visuals": [sheet]},
                {"page_id": "q", "name": "Two", "visuals": []}]),
            json!([{"page_id": page, "filters": hidden}]),
        );
        assert_eq!(exported.blank(), is_blank, "{page}");
    }
}

#[test]
fn a_filter_on_a_table_calculation_reaches_every_panel_of_a_split_chart() {
    let running = along(window("sum:*:0", vec![amount()]), &["Region"], 1);
    let visual = json!({"visual_id": "v", "intent": "line", "geometry": {"x": 0.0, "y": 0.0, "width": 400.0, "height": 300.0},
    "bindings": [
        {"binding_id": "v::x_axis_0", "field_name": "Region", "role": "x_axis"},
        {"binding_id": "v::y_axis_0", "field_name": "Amount", "role": "y_axis"},
        {"binding_id": "v::y_axis_2_0", "field_name": "Moved", "role": "y_axis_2"},
    ]});
    let filter = json!([{
        "filter_id": "v::filter_0", "name": "Moved", "target_field": "measure:T.Moved", "operator": "lte",
        "values": [2], "scope": "visual", "target_visual_ids": ["v"],
    }]);
    let exported = export_from(
        "tableau",
        "decimal",
        running,
        ["East", "West"],
        vec![visual],
        filter,
    );
    let notes = exported.0["approximations"].as_array().unwrap();
    assert!(!notes.iter().any(|note| note["category"] == "filter"));
    let table = exported.table();
    for name in ["Amount", "Moved"] {
        let shown = format!("IF(NOT ISBLANK([Moved]) && [Moved] <= 2, [{name}])");
        assert!(table.contains(&shown), "{table}");
    }
    let visuals = exported.visuals();
    assert_eq!(visuals.len(), 2);
    for visual in visuals {
        let shown = visual.to_string();
        assert!(
            shown.contains(" 2\"") && !shown.contains("showAll") && !shown.contains("filterConfig"),
            "{shown}"
        );
    }
}

#[test]
fn a_text_measure_colors_the_marks_with_its_own_palette() {
    let status = json!({"kind": "conditional", "children": [
        {"kind": "binary", "op": "lt", "children": [amount(), {"kind": "literal", "value": 0}]},
        {"kind": "literal", "value": "Negative"},
        {"kind": "literal", "value": "Positive"},
    ]});
    let bar = |id: &str| {
        json!({"visual_id": id, "intent": "bar", "bindings": [
            {"binding_id": "x", "field_name": "Region", "role": "y_axis"},
            {"binding_id": "y", "field_name": "Amount", "role": "x_axis"},
            {"binding_id": "c", "field_name": "Moved", "role": "color"},
        ], "properties": {"series_colors": {"Negative": "#f28e2b", "Positive": "#4e79a7"}}})
    };
    let colored = |kind: &str| {
        let visuals = vec![bar("a"), bar("b")];
        export_as(kind, status.clone(), ["East", "West"], visuals, json!([]))
    };
    assert!(!colored("decimal").table().contains("__shown"));
    let exported = colored("string");
    let table = exported.table();
    assert_eq!(table.matches("measure 'Moved color'").count(), 1);
    assert!(table.contains("VAR __shown = [Moved]\n"));
    assert!(table.contains(
        "SWITCH(TRUE(), __shown == \"Negative\", \"#F28E2B\", __shown == \"Positive\", \"#4E79A7\")"
    ));
    for document in exported.visuals() {
        assert_eq!(
            document["visual"]["objects"]["dataPoint"],
            json!([{
                "properties": {"fill": {"solid": {"color": {"expr": {"Measure": {
                    "Expression": {"SourceRef": {"Entity": "T"}},
                    "Property": "Moved color",
                }}}}}},
                "selector": {"data": [{"dataViewWildcard": {"matchingOption": 1}}]},
            }])
        );
    }
}

#[test]
fn a_middle_color_keeps_the_point_where_the_viewer_puts_it() {
    let bar = |id: &str, axis: &str, middle: Value| {
        json!({"visual_id": id, "intent": "bar", "bindings": [
            {"binding_id": "x", "field_name": axis, "role": "y_axis"},
            {"binding_id": "y", "field_name": "Amount", "role": "x_axis"},
            {"binding_id": "c", "field_name": "Moved", "role": "color"},
        ], "properties": {"color_scale": {
            "min_color": "#AE123A", "mid_color": middle, "max_color": "#49525E",
        }}})
    };
    let less = json!({"kind": "binary", "op": "sub", "children": [
        amount(), {"kind": "literal", "value": 2},
    ]});
    let shaded =
        |moved: Value, visuals: Vec<Value>| export(moved, ["East", "West"], visuals, json!([]));
    let told = |exported: &Exported| {
        exported.0["approximations"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|note| note["category"] == "measure_color")
            .map(|note| note["detail"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    let white = || json!("#FFFFFF");
    let exported = shaded(
        less.clone(),
        vec![
            bar("a", "Region", white()),
            bar("b", "Region", white()),
            bar("c", "Year", white()),
        ],
    );
    let table = exported.table();
    assert_eq!(table.matches("measure 'Moved shade").count(), 2, "{table}");
    for expected in [
        "VAR __rows = CALCULATETABLE(ADDCOLUMNS(SUMMARIZE('T', 'T'[Region]), \"@v\", [Moved]), ALLSELECTED())",
        "SUMMARIZE('T', 'T'[Year])",
        "IF(__min < 0 && __max > 0, 0.5 + DIVIDE(__own, 2 * MAX(-__min, __max)), DIVIDE(__own - __min, __max - __min))",
        "RETURN IF(ISBLANK(__own) || __max <= __min, BLANK(), __share)",
    ] {
        assert!(table.contains(expected), "{expected}\n{table}");
    }
    assert!(told(&exported).is_empty());
    let stop = |color: &str, share: &str| {
        json!({
            "color": {"Literal": {"Value": color}}, "value": {"Literal": {"Value": share}},
        })
    };
    for document in exported.visuals() {
        let rule = &document["visual"]["objects"]["dataPoint"][0]["properties"]["fill"]["solid"]["color"]
            ["expr"]["FillRule"];
        assert!(
            rule["Input"]["Measure"]["Property"]
                .as_str()
                .unwrap()
                .starts_with("Moved shade")
        );
        assert_eq!(
            rule["FillRule"]["linearGradient3"],
            json!({
                "min": stop("'#AE123A'", "0D"),
                "mid": stop("'#FFFFFF'", "0.5D"),
                "max": stop("'#49525E'", "1D"),
                "nullColoringStrategy": {"strategy": {"Literal": {"Value": "'noColor'"}}},
            })
        );
    }

    let plain = shaded(less, vec![bar("a", "Region", Value::Null)]);
    assert!(!plain.table().contains("Moved shade"));
    assert!(told(&plain).is_empty());
    let total = along(window("total", vec![amount()]), &["Region"], 1);
    let neighbours = shaded(total, vec![bar("a", "Region", white())]);
    assert!(!neighbours.table().contains("Moved shade"));
    assert!(told(&neighbours)[0].contains("puts it at zero"));
}

#[test]
fn a_difference_with_a_table_calculation_is_blank_without_its_measure() {
    let total = along(window("total", vec![amount()]), &["Quarter"], 1);
    let less = json!({"kind": "binary", "op": "sub", "children": [amount(), total]});
    let exported = shown(less, json!({}));
    let table = exported.table();
    assert!(
        table.contains("(VAR __left0 = [Amount] VAR __right0 = "),
        "{table}"
    );
    assert!(
        table.contains("IF(ISBLANK(__left0) || ISBLANK(__right0), BLANK(), __left0 - __right0)"),
        "{table}"
    );
    assert!(!exported.blank());
}

#[test]
fn a_distinct_count_of_a_field_leaves_missing_values_out() {
    let counted = |id: &str, field: &str| {
        json!({"visual_id": id, "intent": "bar", "bindings": [
            {"binding_id": "x", "field_name": "Year", "role": "y_axis"},
            {"binding_id": "y", "field_name": field, "role": "x_axis", "aggregation": "count_distinct"},
        ]})
    };
    let visuals = vec![
        counted("a", "Region"),
        counted("b", "T.Region"),
        counted("c", "Amount"),
    ];
    let exported = export(running(), ["East", "West"], visuals, json!([]));
    let table = exported.table();
    for expected in [
        "measure 'Region (count_distinct)' = DISTINCTCOUNTNOBLANK('T'[Region])",
        "measure 'Amount (count_distinct)' = DISTINCTCOUNTNOBLANK('T'[n])",
    ] {
        assert!(table.contains(expected), "{expected}\n{table}");
    }
    let mut shown: Vec<(String, String)> = exported
        .visuals()
        .iter()
        .map(|document| {
            let value = &document["visual"]["query"]["queryState"]["Y"]["projections"][0];
            (
                value["field"]["Measure"]["Property"]
                    .as_str()
                    .unwrap()
                    .to_owned(),
                value["nativeQueryRef"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    shown.sort();
    let named = |name: &str| (format!("{name} (count_distinct)"), name.to_owned());
    assert_eq!(shown, [named("Amount"), named("Region"), named("Region")]);
}

#[test]
fn an_aggregate_over_a_measure_reads_the_rows_of_that_measure() {
    let of = |name: &str, body: Value| json!({"kind": "agg", "name": name, "children": [body]});
    let less = json!({"kind": "binary", "op": "sub", "children": [amount(), field("Year")]});
    for (moved, expected) in [
        (of("avg", amount()), "AVERAGE('T'[n])"),
        (of("sum", amount()), "[Amount]"),
        (
            of("sum", less),
            "SUMX('T', IF(ISBLANK('T'[n]) || ISBLANK('T'[Year]), BLANK(), 'T'[n] - 'T'[Year]))",
        ),
        (
            along(window("total", vec![of("avg", amount())]), &["Quarter"], 1),
            "CALCULATE(CALCULATE(AVERAGE('T'[n])), ALLSELECTED(), VALUES('T'[Year]))",
        ),
    ] {
        let exported = shown(moved, json!({}));
        let table = exported.table();
        assert!(table.contains(expected), "{expected}\n{table}");
    }
}

#[test]
fn median_windows_skip_blank_cells() {
    for op in ["median:*:*", "median:-2:0"] {
        let exported = shown(
            along(window(op, vec![amount()]), &["Quarter"], 1),
            json!({}),
        );
        assert!(exported.table().contains("NOT ISBLANK([@v0])"));
    }
}

#[test]
fn integer_ranks_keep_all_digits() {
    let count = json!({"kind":"agg","name":"count","children":[field("n")]});
    let sum = json!({"kind":"agg","name":"sum","children":[
        {"kind":"field_ref","name":"Year","data_type":"integer"}
    ]});
    for value in [count, sum] {
        let rank = window("rank:competition:desc", vec![value]);
        let exported = shown(along(rank, &["Quarter"], 1), json!({}));
        assert!(exported.table().contains("VAR __ranked"));
        assert!(!exported.table().contains("ROUND("));
    }
}

#[test]
fn colors_without_a_chosen_scale_show_negative_values_like_the_viewer() {
    let bar = |id: &str, color: &str, properties: Value| {
        let mut bar = json!({"visual_id": id, "intent": "bar", "bindings": [
            {"binding_id": "x", "field_name": "Region", "role": "y_axis"},
            {"binding_id": "y", "field_name": "Amount", "role": "x_axis"},
            {"binding_id": "c", "field_name": color, "role": "color"},
        ]});
        if !properties.is_null() {
            bar["properties"] = properties;
        }
        bar
    };
    let less = || {
        json!({"kind": "binary", "op": "sub", "children": [
            amount(), {"kind": "literal", "value": 2},
        ]})
    };
    let told = |exported: &Exported| {
        exported.0["approximations"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|note| note["category"] == "measure_color")
            .map(|note| note["detail"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    let half = json!({"color_scale": {"min_color": "#AE123A"}});
    let visuals = vec![bar("a", "Moved", Value::Null), bar("b", "Moved", half)];
    let exported = export(less(), ["East", "West"], visuals, json!([]));
    let table = exported.table();
    assert_eq!(table.matches("measure 'Moved color").count(), 1, "{table}");
    for expected in [
        "VAR __share = IF(__min < 0, DIVIDE(ABS(__own), MAX(-__min, ABS(__max))), DIVIDE(__own - __min, __max - __min))",
        "VAR __red = ROUND(SWITCH(TRUE(), __min >= 0, 185 - 147 * __share, __own < 0, 217 - 33 * __share, 217 - 179 * __share), 0)",
        "VAR __green = ROUND(SWITCH(TRUE(), __min >= 0, 221 - 133 * __share, __own < 0, 217 - 127 * __share, 217 - 129 * __share), 0)",
        "VAR __blue = ROUND(SWITCH(TRUE(), __min >= 0, 241 - 98 * __share, __own < 0, 217 - 204 * __share, 217 - 74 * __share), 0)",
        "\"rgb(\" & __red & \", \" & __green & \", \" & __blue & \")\"",
    ] {
        assert!(table.contains(expected), "{expected}\n{table}");
    }
    assert!(told(&exported).is_empty());
    for document in exported.visuals() {
        let color = &document["visual"]["objects"]["dataPoint"][0]["properties"]["fill"]["solid"]["color"]
            ["expr"];
        assert_eq!(color["Measure"]["Property"], "Moved color");
    }

    let positive = export(
        less(),
        ["East", "West"],
        vec![bar("a", "Amount", Value::Null)],
        json!([]),
    );
    assert!(!positive.table().contains(" color'"));
    assert!(told(&positive).is_empty());
    assert!(positive.visuals()[0].to_string().contains("#b9ddf1"));

    let total = along(window("total", vec![amount()]), &["Region"], 1);
    let lost = export(
        total,
        ["East", "West"],
        vec![bar("a", "Moved", Value::Null)],
        json!([]),
    );
    assert!(!lost.table().contains("Moved color"));
    assert!(told(&lost)[0].contains("orange through gray to blue"));
}

#[test]
fn shaded_cells_tell_that_their_text_keeps_one_color() {
    let sheet = |id: &str, intent: &str, dimension: &str, measure: &str| {
        json!({"visual_id": id, "intent": intent, "bindings": [
            {"binding_id": "x", "field_name": "Region", "role": dimension},
            {"binding_id": "y", "field_name": "Amount", "role": measure},
            {"binding_id": "c", "field_name": "Moved", "role": "color"},
        ]})
    };
    let visuals = vec![
        sheet("cells", "heatmap", "row", "value"),
        sheet("bars", "bar", "y_axis", "x_axis"),
    ];
    let exported = export(amount(), ["East", "West"], visuals, json!([]));
    let told: Vec<&str> = exported.0["approximations"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|note| note["category"] == "cell_text")
        .map(|note| note["source"].as_str().unwrap())
        .collect();
    assert_eq!(told, ["cells"]);
}
