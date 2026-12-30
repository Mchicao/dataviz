use pbip_exporter::model::PROTOCOL;
use pbip_exporter::pbir::{page_id, visual_id};
use pbip_exporter::process_request;
use serde_json::{Value, json};

struct Exported(Value);

impl Exported {
    fn new(pages: Value, home: Value) -> Self {
        let mut home = home;
        home["page_id"] = json!("home");
        let amount = json!({"kind": "field_ref", "name": "Amount", "entity": "Sales"});
        let request = json!({
            "protocol": PROTOCOL,
            "operation": "build_project",
            "model": {
                "schema_version": "2.0.0",
                "name": "m",
                "entities": [
                    {"name": "Sales", "fields": [
                        {"name": "Region", "data_type": "string"},
                        {"name": "Amount", "data_type": "decimal"},
                        {"name": "Day", "data_type": "date"},
                    ]},
                    {"name": "People", "fields": [{"name": "Region", "data_type": "string"}, {"name": "Lead", "data_type": "string"}]},
                ],
                "relationships": [{
                    "name": "both", "from_entity": "Sales", "from_fields": ["Region", "Amount"],
                    "to_entity": "People", "to_fields": ["Region", "Lead"],
                }],
                "metrics": [{
                    "name": "Total", "entity": "Sales",
                    "expression": {"kind": "agg", "name": "sum", "children": [amount]},
                }],
            },
            "datasets": {
                "Sales": {"name": "Sales", "columns": ["Region", "Amount", "Day"], "rows": [["East", 1.5, "2024-01-02"]]},
                "People": {"name": "People", "columns": ["Region", "Lead"], "rows": [["East", "Ana"]]},
            },
            "presentation": {"schema_version": "1.0.0", "pages": pages},
            "interaction": {"schema_version": "1.1.0", "pages": [home]},
        });
        let output = process_request(&serde_json::to_vec(&request).unwrap()).unwrap();
        Self(output["project"].clone())
    }

    fn read(&self, path: &str) -> Value {
        let path = format!("m.Report/definition/{path}");
        let files = self.0["files"].as_array().unwrap();
        let file = files
            .iter()
            .find(|file| file["relative_path"] == path.as_str());
        serde_json::from_str(file.unwrap()["content"].as_str().unwrap()).unwrap()
    }

    fn visual(&self, id: &str) -> Value {
        let (page, visual) = (page_id("Home"), visual_id("Home", id));
        self.read(&format!("pages/{page}/visuals/{visual}/visual.json"))
    }

    fn told(&self, category: &str) -> Vec<&str> {
        let notes = self.0["approximations"].as_array().unwrap().iter();
        notes
            .filter(|note| note["category"] == category)
            .map(|note| note["source"].as_str().unwrap())
            .collect()
    }
}

fn literal(token: &str) -> Value {
    json!({"expr": {"Literal": {"Value": token}}})
}

fn placed(id: &str, intent: &str, place: (f64, f64), tab_index: i64) -> Value {
    json!({
        "visual_id": id, "intent": intent, "title": id,
        "geometry": {"x": place.0, "y": place.1, "width": 10.0, "height": 10.0},
        "accessibility": {"tab_index": tab_index, "alt_text": ""},
    })
}

fn pages(visuals: Value, properties: Value) -> Value {
    json!([
        {"page_id": "home", "name": "Home", "visuals": visuals, "properties": properties},
        {"page_id": "detail", "name": "Detail"},
    ])
}

#[test]
fn tab_reaches_visuals_in_the_order_of_the_viewer() {
    let visuals = json!([
        placed("low", "text_box", (0.0, 90.0), 0),
        placed("right", "text_box", (50.0, 10.0), 0),
        placed("skipped", "text_box", (0.0, 0.0), -1),
        placed("second", "text_box", (0.0, 95.0), 2),
        placed("left", "text_box", (5.0, 10.0), 0),
        placed("first", "text_box", (0.0, 99.0), 1),
    ]);
    let exported = Exported::new(pages(visuals, json!({})), json!({}));
    let orders = ["first", "second", "left", "right", "low", "skipped"]
        .map(|id| exported.visual(id)["position"]["tabOrder"].clone());
    assert_eq!(json!(orders), json!([4, 3, 2, 1, 0, -1]));
}

#[test]
fn buttons_open_the_page_they_open_in_the_viewer() {
    let mut go = placed("go", "custom_visual", (0.0, 0.0), 0);
    go["accessibility"]["alt_text"] = json!("Ana's page");
    go["properties"] =
        json!({"display_style": {"text_color": "#FFFFFF", "background_color": "#112233"}});
    let mut unnamed = placed("actionButton", "custom_visual", (0.0, 0.0), 0);
    unnamed["properties"] = json!({"pbir_visual_type": "actionButton"});
    let visuals = json!([
        go,
        unnamed,
        placed("shape", "shape", (0.0, 0.0), 0),
        placed("toggle", "custom_visual", (0.0, 0.0), 0),
        placed("lost", "custom_visual", (0.0, 0.0), 0),
        placed("clear", "custom_visual", (0.0, 0.0), 0),
        placed("apply", "shape", (0.0, 0.0), 0),
        placed("twice", "custom_visual", (0.0, 0.0), 0),
    ]);
    let action = |source: &str, kind: &str, target: Value, parameters: Value| json!({"trigger_source_id": source, "kind": kind, "target_page_id": target, "parameters": parameters});
    let navigations = json!([
        action("go", "page_nav", json!("detail"), json!({})),
        action(
            "actionButton",
            "bookmark",
            json!("detail"),
            json!({"label": "Detail"})
        ),
        action("shape", "back", Value::Null, json!({})),
        action(
            "toggle",
            "bookmark",
            json!("home"),
            json!({"show": ["go"], "hide": []})
        ),
        action("lost", "page_nav", json!("gone"), json!({})),
        action("clear", "clear_filters", Value::Null, json!({})),
        action("apply", "apply_filters", Value::Null, json!({})),
        action("twice", "clear_filters", Value::Null, json!({})),
        action("twice", "apply_filters", Value::Null, json!({})),
    ]);
    let exported = Exported::new(
        pages(visuals, json!({})),
        json!({"navigations": navigations, "selections": [{}], "tooltips": [{}]}),
    );
    let opens_detail = json!([{"properties": {
        "show": literal("true"),
        "type": literal("'PageNavigation'"),
        "navigationSection": literal(&format!("'{}'", page_id("Detail"))),
    }}]);
    let go = &exported.visual("go")["visual"];
    assert_eq!(go["visualType"], "actionButton");
    assert_eq!(
        go["objects"]["text"][1]["properties"]["text"],
        literal("'go'")
    );
    let color = &go["objects"]["text"][1]["properties"]["fontColor"]["solid"]["color"];
    assert_eq!(*color, literal("'#FFFFFF'"));
    let container = &go["visualContainerObjects"];
    assert!(container["background"][0]["properties"]["color"].is_object());
    assert_eq!(container["visualLink"], opens_detail);
    assert_eq!(
        container["general"],
        json!([{"properties": {"altText": literal("'Ana''s page'")}}])
    );
    let unnamed = &exported.visual("actionButton")["visual"];
    assert_eq!(
        unnamed["visualContainerObjects"]["visualLink"],
        opens_detail
    );
    assert!(unnamed["objects"]["text"].is_null());
    let shape = &exported.visual("shape")["visual"];
    assert_eq!(shape["visualType"], "shape");
    assert_eq!(
        shape["visualContainerObjects"]["visualLink"],
        json!([{"properties": {"show": literal("true"), "type": literal("'Back'")}}])
    );
    let toggle = &exported.visual("toggle")["visual"];
    assert_eq!(toggle["visualType"], "actionButton");
    let link = &toggle["visualContainerObjects"]["visualLink"][0]["properties"];
    assert_eq!(link["type"], literal("'Bookmark'"));
    for (id, native, link) in [
        ("clear", "actionButton", "'ClearAllSlicers'"),
        ("apply", "shape", "'ApplyAllSlicers'"),
    ] {
        let button = &exported.visual(id)["visual"];
        assert_eq!(button["visualType"], native);
        assert_eq!(
            button["visualContainerObjects"]["visualLink"],
            json!([{"properties": {"show": literal("true"), "type": literal(link)}}])
        );
    }
    assert_eq!(exported.told("interaction_slicer_button"), ["home", "home"]);
    assert_eq!(exported.visual("lost")["visual"]["visualType"], "textbox");
    assert!(exported.told("interaction_bookmark").is_empty());
    assert_eq!(exported.told("interaction_navigation"), ["home"]);
    assert_eq!(exported.told("interaction_selection"), ["home"]);
    assert_eq!(exported.told("interaction_tooltip"), ["home"]);
    assert_eq!(exported.told("visual"), ["lost", "twice"]);
    assert_eq!(exported.told("relationship"), ["Sales - People"]);
}

#[test]
fn pages_keep_their_background_picture() {
    let name = format!("{}.png", "ab".repeat(32));
    let picture = json!({"background_color": "#112233", "image": {
        "sha256": "ab".repeat(32), "content_type": "image/png", "fit": "contain", "opacity": 0.25,
    }});
    let exported = Exported::new(pages(json!([]), picture), json!({}));
    let page = exported.read(&format!("pages/{}/page.json", page_id("Home")));
    let background = &page["objects"]["background"][0]["properties"];
    assert_eq!(background["transparency"], literal("75D"));
    assert_eq!(background["color"]["solid"]["color"], literal("'#112233'"));
    let image = &background["image"]["image"];
    assert_eq!(image["name"], literal(&format!("'{name}'")));
    assert_eq!(image["scaling"], literal("'Fit'"));
    assert_eq!(
        image["url"]["expr"]["ResourcePackageItem"]["ItemName"],
        name.as_str()
    );
    let report = exported.read("report.json");
    assert_eq!(
        report["resourcePackages"][0]["items"][0]["name"],
        name.as_str()
    );
    let other = exported.read(&format!("pages/{}/page.json", page_id("Detail")));
    assert!(other["objects"].is_null());
}

fn condition(id: &str, target: &str, operator: &str, values: Value) -> Value {
    json!({
        "filter_id": id, "target_field": target, "operator": operator, "values": values,
        "scope": "visual", "target_visual_ids": ["chart"],
    })
}

#[test]
fn a_measure_filter_writes_its_values_as_comparisons() {
    let filters = json!([
        condition("one", "measure:Sales.Total", "in", json!([1])),
        condition("two", "measure:Sales.Total", "not_in", json!([1, 2])),
        condition("many", "measure:Sales.Total", "in", json!([1, 2, 3])),
    ]);
    let mut chart = placed("chart", "bar", (0.0, 0.0), 0);
    chart["bindings"] = json!([{"binding_id": "t", "field_name": "Total", "role": "x_axis"}]);
    let exported = Exported::new(
        pages(json!([chart]), json!({})),
        json!({"filters": filters}),
    );
    let document = exported.visual("chart");
    let written = document["filterConfig"]["filters"].as_array().unwrap();
    assert_eq!(written.len(), 2);
    let value = |comparison: &Value| comparison["Comparison"]["Right"]["Literal"]["Value"].clone();
    let one = &written[0]["filter"]["Where"][0]["Condition"];
    assert_eq!(
        (&written[0]["type"], value(one)),
        (&json!("Advanced"), json!("1L"))
    );
    let either = &written[1]["filter"]["Where"][0]["Condition"]["Not"]["Expression"]["Or"];
    assert_eq!(
        (value(&either["Left"]), value(&either["Right"])),
        (json!("1L"), json!("2L"))
    );
}

#[test]
fn filters_on_dates_write_their_values_as_moments() {
    let filters = json!([
        condition("day", "Sales.Day", "in", json!(["2024-01-02", null])),
        condition(
            "since",
            "aggregate:max:Sales.Day",
            "gte",
            json!(["2024-01-02 03:04:05"])
        ),
        condition("text", "Sales.Region", "eq", json!(["2024-01-02"])),
        condition("lost", "Sales.Day", "eq", json!(["January"])),
    ]);
    let mut chart = placed("chart", "bar", (0.0, 0.0), 0);
    chart["bindings"] = json!([{"binding_id": "t", "field_name": "Total", "role": "x_axis"}]);
    let exported = Exported::new(
        pages(json!([chart]), json!({})),
        json!({"filters": filters}),
    );
    let document = exported.visual("chart");
    let conditions: Vec<&Value> = document["filterConfig"]["filters"]
        .as_array()
        .unwrap()
        .iter()
        .map(|filter| &filter["filter"]["Where"][0]["Condition"])
        .collect();
    let literal = |value: &str| json!({"Literal": {"Value": value}});
    assert_eq!(conditions.len(), 3);
    assert_eq!(
        conditions[0]["In"]["Values"],
        json!([
            [literal("datetime'2024-01-02T00:00:00'")],
            [literal("null")]
        ])
    );
    assert_eq!(
        conditions[1]["Comparison"]["Right"],
        literal("datetime'2024-01-02T03:04:05'")
    );
    assert_eq!(
        conditions[2]["In"]["Values"],
        json!([[literal("'2024-01-02'")]])
    );
}

#[test]
fn visuals_keep_filters_on_values_and_rankings() {
    let mut chart = placed("chart", "bar", (0.0, 0.0), 0);
    chart["bindings"] = json!([
        {"binding_id": "r", "field_name": "Sales.Region", "role": "y_axis"},
        {"binding_id": "t", "field_name": "Total", "role": "x_axis"},
    ]);
    let filters = json!([
        condition("over", "measure:Sales.Total", "gt", json!([10])),
        condition("same", "aggregate:avg:Sales.Amount", "eq", json!([2])),
        condition(
            "top",
            "Sales.Region",
            "top_n",
            json!([5, "measure:Sales.Total"])
        ),
        condition(
            "joined",
            "People.Lead",
            "top_n",
            json!([3, "aggregate:sum:Sales.Amount"])
        ),
        condition(
            "unknown",
            "Sales.Region",
            "top_n",
            json!([5, "measure:Sales.Gone"])
        ),
    ]);
    let exported = Exported::new(
        pages(json!([chart]), json!({})),
        json!({"filters": filters}),
    );
    let document = exported.visual("chart");
    let written = document["filterConfig"]["filters"].as_array().unwrap();
    let kinds: Vec<&str> = written
        .iter()
        .map(|filter| filter["type"].as_str().unwrap())
        .collect();
    assert_eq!(kinds, ["Advanced", "Advanced", "TopN", "TopN"]);
    assert_eq!(written[0]["field"]["Measure"]["Property"], "Total");
    assert_eq!(written[1]["field"]["Aggregation"]["Function"], 1);
    let compared = &written[1]["filter"]["Where"][0]["Condition"]["Comparison"];
    assert_eq!(compared["ComparisonKind"], 0);
    assert_eq!(compared["Right"]["Literal"]["Value"], "2L");
    let query =
        |filter: &Value| filter["filter"]["From"][0]["Expression"]["Subquery"]["Query"].clone();
    let source = |alias: &str| json!({"SourceRef": {"Source": alias}});
    let region = json!({"Expression": source("f"), "Property": "Region"});
    assert_eq!(
        query(&written[2]),
        json!({
            "Version": 2,
            "From": [{"Name": "f", "Entity": "Sales", "Type": 0}],
            "Select": [{"Column": region, "Name": "field"}],
            "OrderBy": [{"Direction": 2, "Expression": {"Measure": {"Expression": source("f"), "Property": "Total"}}}],
            "Top": 5,
        })
    );
    assert_eq!(
        written[2]["filter"]["Where"],
        json!([{"Condition": {"In": {
            "Expressions": [{"Column": region}],
            "Table": source("subquery"),
        }}}])
    );
    let joined = query(&written[3]);
    assert_eq!(joined["From"][1]["Entity"], "Sales");
    assert_eq!(
        joined["OrderBy"][0]["Expression"]["Aggregation"],
        json!({
            "Expression": {"Column": {"Expression": source("m"), "Property": "Amount"}},
            "Function": 0,
        })
    );
    assert_eq!(exported.told("filter"), ["unknown"]);
}

#[test]
fn a_slicer_keeps_a_selection_made_of_several_conditions() {
    let mut days = placed("days", "slicer", (0.0, 0.0), 0);
    days["bindings"] = json!([{"binding_id": "d", "field_name": "Sales.Day", "role": "value"}]);
    let visuals = json!([days, placed("chart", "text_box", (0.0, 0.0), 0)]);
    let part = |id: &str, operator: &str, day: &str| {
        let mut part = condition(id, "Sales.Day", operator, json!([day]));
        part["is_interactive_slicer"] = json!(true);
        part
    };
    let filters = json!([
        part("days::0", "gte", "2024-01-01"),
        part("days::1", "lte", "2024-01-31"),
    ]);
    let exported = Exported::new(pages(visuals, json!({})), json!({"filters": filters}));
    let general = exported.visual("days")["visual"]["objects"]["general"].clone();
    assert_eq!(general.as_array().unwrap().len(), 1);
    let clauses = general[0]["properties"]["filter"]["filter"]["Where"].clone();
    let kinds: Vec<&Value> = clauses
        .as_array()
        .unwrap()
        .iter()
        .map(|clause| &clause["Condition"]["Comparison"]["ComparisonKind"])
        .collect();
    assert_eq!(json!(kinds), json!([2, 4]));
    let page = exported.read(&format!("pages/{}/page.json", page_id("Home")));
    assert_eq!(
        page["visualInteractions"],
        json!([{"source": visual_id("Home", "days"), "target": visual_id("Home", "chart"), "type": "DataFilter"}])
    );
    assert!(exported.told("interaction_slicer").is_empty());
}

fn chart(id: &str, intent: &str, place: (f64, f64), look: Value) -> Value {
    let mut visual = placed(id, intent, place, 0);
    visual["properties"] = look;
    visual["bindings"] = json!([
        {"binding_id": "x", "field_name": "Region", "role": "x_axis"},
        {"binding_id": "y", "field_name": "Total", "role": "y_axis"},
    ]);
    visual
}

fn label_colors(visual: &Value) -> Value {
    let objects = &visual["visual"]["objects"];
    let color = |object: &str, name: &str| {
        objects[object][0]["properties"][name]["solid"]["color"]["expr"]["Literal"]["Value"].clone()
    };
    json!([
        color("categoryAxis", "labelColor"),
        color("valueAxis", "titleColor"),
        color("legend", "labelColor"),
    ])
}

#[test]
fn axes_and_legends_can_be_read_on_the_color_behind_them() {
    let dark = json!({"background_color": "#3E566D"});
    let chosen = json!({"background_color": "#3E566D", "label_color": "#b4b4b4"});
    let mut panel = placed("panel", "shape", (90.0, 0.0), 0);
    panel["geometry"]["width"] = json!(20.0);
    panel["properties"] = json!({"shape": {"fill": "#102030"}});
    let visuals = json!([
        panel,
        chart("dark", "bar", (0.0, 0.0), dark.clone()),
        chart("chosen", "bar", (20.0, 0.0), chosen),
        chart(
            "light",
            "bar",
            (40.0, 0.0),
            json!({"background_color": "#F0F0F0"})
        ),
        chart("plain", "bar", (60.0, 0.0), json!({})),
        chart(
            "over",
            "bar",
            (95.0, 0.0),
            json!({"background_color": "transparent"})
        ),
        chart(
            "open",
            "bar",
            (120.0, 0.0),
            json!({"background_color": "transparent"})
        ),
        chart("slices", "pie", (140.0, 0.0), dark),
    ]);
    let exported = Exported::new(pages(visuals, json!({})), json!({}));
    let all = |color: &str| {
        let color = format!("'{color}'");
        json!([color, color, color])
    };
    let none = json!([null, null, null]);
    for (id, expected) in [
        ("dark", all("#F1F5F9")),
        ("chosen", all("#B4B4B4")),
        ("light", none.clone()),
        ("plain", none.clone()),
        ("over", all("#F1F5F9")),
        ("open", none),
        ("slices", json!([null, null, "'#F1F5F9'"])),
    ] {
        assert_eq!(label_colors(&exported.visual(id)), expected, "{id}");
    }
}
