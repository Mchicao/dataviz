use pbip_exporter::model::PROTOCOL;
use pbip_exporter::pbir::{page_id, visual_id};
use pbip_exporter::process_request;
use serde_json::{Value, json};

const MODEL: &str = r##"{"schema_version":"2.0.0","name":"m","entities":[{"name":"T","fields":[{"name":"Month","data_type":"string"},{"name":"Number","data_type":"integer"},{"name":"Side","data_type":"string"}]},{"name":"Only measures","fields":[]}],"metrics":[{"name":"Total","entity":"T","expression":{"kind":"agg","name":"sum","children":[{"kind":"field_ref","name":"Number","entity":"T"}]}},{"name":"Latest","entity":"Only measures","expression":{"kind":"modify","name":"replace_filter","children":[{"kind":"agg","name":"sum","children":[{"kind":"field_ref","name":"Number","entity":"T"}]},{"kind":"binary","op":"eq","children":[{"kind":"field_ref","name":"Number","entity":"T"},{"kind":"agg","name":"max","children":[{"kind":"field_ref","name":"Number","entity":"T"}]}]}]}},{"name":"Unknown","entity":"Only measures","expression":{"kind":"modify","name":"made_up","children":[{"kind":"agg","name":"sum","children":[{"kind":"field_ref","name":"Number","entity":"T"}]}]}}]}"##;
const DATA: &str = r##"{"T":{"name":"T","columns":["Month","Number","Side"],"rows":[["Jan",1,"a"],["Feb",2,"a"],["Jan",1,"b"]]}}"##;
const REPORT: &str = r##"{"schema_version":"1.0.0","pages":[{"page_id":"home","name":"Home","visuals":[{"visual_id":"months","intent":"table","title":"pivotTable","properties":{"pbir_visual_type":"pivotTable","sort_by_columns":{"a":"T.Number"}},"bindings":[{"binding_id":"a","field_name":"T.Month","role":"row","sort_order":"desc"},{"binding_id":"b","field_name":"Total","role":"value"}]},{"visual_id":"unordered","intent":"table","title":"Sides","properties":{"pbir_visual_type":"tableEx","sort_by_columns":{"a":"T.Side"}},"bindings":[{"binding_id":"a","field_name":"T.Number","role":"row","sort_order":"asc"}]},{"visual_id":"cycle","intent":"table","title":"","properties":{"pbir_visual_type":"tableEx","sort_by_columns":{"a":"T.Month"}},"bindings":[{"binding_id":"a","field_name":"T.Number","role":"row","sort_order":"asc"}]},{"visual_id":"tree","intent":"custom_visual","title":"decompositionTreeVisual","properties":{"pbir_visual_type":"decompositionTreeVisual"},"bindings":[{"binding_id":"a","field_name":"T.Side","role":"row"},{"binding_id":"b","field_name":"Total","role":"value"}]},{"visual_id":"leaves","intent":"custom_visual","title":"Leaves","properties":{"pbir_visual_type":"decompositionTreeVisual"},"bindings":[{"binding_id":"a","field_name":"T.Side","role":"row"}]},{"visual_id":"go","intent":"custom_visual","title":"Go","properties":{"pbir_visual_type":"actionButton","display_style":{"text_color":"#112233"}},"bindings":[]},{"visual_id":"back","intent":"custom_visual","title":"actionButton","properties":{"pbir_visual_type":"actionButton"},"bindings":[]},{"visual_id":"group","intent":"custom_visual","title":"visualGroup","properties":{"pbir_visual_type":"visualGroup"},"bindings":[]},{"visual_id":"tabs","intent":"custom_visual","title":"pageNavigator","properties":{"pbir_visual_type":"pageNavigator"},"bindings":[]}]}]}"##;
const ACTIONS: &str = r##"{"schema_version":"1.1.0","pages":[{"page_id":"home","navigations":[{"trigger_source_id":"back","kind":"back","target_page_id":null,"parameters":{}}],"cross_filters":[{"rule_id":"r","source_visual_id":"months","target_visual_ids":["group","tabs"]}]}]}"##;

const STATE_MODEL: &str = r##"{"schema_version":"2.0.0","name":"m","entities":[{"name":"T","fields":[{"name":"Side","data_type":"string"},{"name":"Number","data_type":"integer"}]}],"metrics":[{"name":"Total","entity":"T","format_string":"dd mmm yyyy hh:mm","expression":{"kind":"agg","name":"sum","children":[{"kind":"field_ref","name":"Number","entity":"T"}]}},{"name":"Broken","entity":"T","expression":{"kind":"opaque","name":"dax","value":"ERROR(\"pbix_invalid_measure:measure_calculation_group\")"}}]}"##;
const STATE_DATA: &str =
    r##"{"T":{"name":"T","columns":["Side","Number"],"rows":[["a",1],["b",2]]}}"##;
const STATE_REPORT: &str = r##"{"schema_version":"1.0.0","pages":[{"page_id":"home","name":"Home","visuals":[{"visual_id":"chart","intent":"bar","title":"Chart","bindings":[{"binding_id":"a","field_name":"T.Side","role":"y_axis"},{"binding_id":"b","field_name":"Total","role":"x_axis","format_string":"yyyy-mm-dd"}]},{"visual_id":"box","intent":"text_box","title":"Extra","is_visible":false},{"visual_id":"sides","intent":"slicer","title":"Side","geometry":{"x":0,"y":0,"width":200,"height":40},"properties":{"pbir_visual_type":"slicer"},"bindings":[{"binding_id":"a","field_name":"T.Side","role":"value"}]},{"visual_id":"list","intent":"slicer","title":"List","properties":{"pbir_visual_type":"listSlicer"},"bindings":[{"binding_id":"a","field_name":"T.Side","role":"value"}]},{"visual_id":"show","intent":"custom_visual","title":"Show","properties":{"pbir_visual_type":"actionButton"}},{"visual_id":"reset","intent":"custom_visual","title":"Reset","properties":{"pbir_visual_type":"actionButton"}},{"visual_id":"steps","intent":"custom_visual","title":"Bookmark navigator","geometry":{"x":0,"y":0,"width":100,"height":300},"properties":{"pbir_visual_type":"bookmarkNavigator"}},{"visual_id":"gauge","intent":"gauge","title":"Units","properties":{"pbir_visual_type":"gauge"},"bindings":[{"binding_id":"a","field_name":"Broken","role":"value"},{"binding_id":"b","field_name":"Total","role":"target_metric"}]},{"visual_id":"tight","intent":"text_box","title":"","geometry":{"x":0,"y":0,"width":500,"height":38},"properties":{"paragraphs":[{"runs":[{"text":"Page title","font_size_pt":20.0}]}]}}]},{"page_id":"detail","name":"Detail"}]}"##;
const STATE_ACTIONS: &str = r##"{"schema_version":"1.1.0","pages":[{"page_id":"home","navigations":[{"trigger_source_id":"show","kind":"bookmark","target_page_id":null,"parameters":{"show":["box"],"hide":["chart"]}},{"trigger_source_id":"reset","kind":"bookmark","target_page_id":null,"parameters":{"resets_data":true}},{"trigger_source_id":"steps","kind":"bookmark","target_page_id":"detail","parameters":{"label":"Open detail"}},{"trigger_source_id":"steps","kind":"bookmark","target_page_id":"gone","parameters":{"label":"Lost"}},{"trigger_source_id":"steps","kind":"bookmark","target_page_id":null,"parameters":{"label":"Again","show":["chart"],"hide":["box"]}}]}]}"##;

const CONTEXT_MODEL: &str = r##"{"schema_version":"2.0.0","name":"m","entities":[{"name":"T","fields":[{"name":"Side","data_type":"string"},{"name":"Number","data_type":"integer"}]}],"metrics":[{"name":"Total","entity":"T","expression":{"kind":"agg","name":"sum","children":[{"kind":"field_ref","name":"Number","entity":"T"}]}},{"name":"Last","entity":"T","expression":{"kind":"agg","name":"max","children":[{"kind":"field_ref","name":"Number","entity":"T"},{"kind":"literal","value":true}]}},{"name":"Rows","entity":"T","expression":{"kind":"agg","name":"sum","entity":"T","children":[{"kind":"literal","value":1},{"kind":"literal","value":true}]}},{"name":"Bare","entity":"T","expression":{"kind":"modify","name":"reset_filter","entity":"T","children":[{"kind":"measure_ref","name":"Total"},{"kind":"binary","op":"eq","children":[{"kind":"field_ref","name":"Number","entity":"T"},{"kind":"agg","name":"max","children":[{"kind":"field_ref","name":"Number","entity":"T"}]}]}]}},{"name":"Measured","entity":"T","expression":{"kind":"modify","name":"reset_filter","entity":"T","children":[{"kind":"measure_ref","name":"Total"},{"kind":"binary","op":"eq","children":[{"kind":"field_ref","name":"Number","entity":"T"},{"kind":"measure_ref","name":"Total"}]}]}},{"name":"Filtered","entity":"T","expression":{"kind":"modify","name":"replace_filter","children":[{"kind":"measure_ref","name":"Total"},{"kind":"binary","op":"eq","children":[{"kind":"field_ref","name":"Number","entity":"T"},{"kind":"modify","name":"add_filter","entity":"T","children":[{"kind":"agg","name":"max","children":[{"kind":"field_ref","name":"Number","entity":"T"}]},{"kind":"binary","op":"le","children":[{"kind":"field_ref","name":"Number","entity":"T"},{"kind":"literal","value":1,"data_type":"integer"}]}]}]}]}},{"name":"Cleared","entity":"T","expression":{"kind":"modify","name":"reset_filter","children":[{"kind":"measure_ref","name":"Total"},{"kind":"binary","op":"eq","children":[{"kind":"field_ref","name":"Number","entity":"T"},{"kind":"binary","op":"sub","children":[{"kind":"agg","name":"max","children":[{"kind":"field_ref","name":"Number","entity":"T"}]},{"kind":"literal","value":1,"data_type":"integer"}]}]}]}},{"name":"Grouped","entity":"T","expression":{"kind":"modify","name":"sum_values","children":[{"kind":"modify","name":"reset_filter","entity":"T","children":[{"kind":"measure_ref","name":"Total"},{"kind":"binary","op":"eq","children":[{"kind":"field_ref","name":"Side","entity":"T"},{"kind":"modify","name":"row_value","children":[{"kind":"field_ref","name":"Side","entity":"T"}]}]}]},{"kind":"modify","name":"table_values","entity":"T","children":[{"kind":"field_ref","name":"Side","entity":"T"}]}]}},{"name":"Loose","entity":"T","expression":{"kind":"modify","name":"reset_filter","entity":"T","children":[{"kind":"measure_ref","name":"Total"},{"kind":"binary","op":"eq","children":[{"kind":"field_ref","name":"Side","entity":"T"},{"kind":"modify","name":"row_value","children":[{"kind":"field_ref","name":"Side","entity":"T"}]}]}]}},{"name":"Kept","entity":"T","expression":{"kind":"opaque","name":"dax","value":"SUM(T[Number]) + [Total]"}},{"name":"No table","entity":"T","expression":{"kind":"opaque","name":"dax","value":"SUM(Gone[Number])"}},{"name":"No column","entity":"T","expression":{"kind":"opaque","name":"dax","value":"SUM(T[Gone])"}},{"name":"No measure","entity":"T","expression":{"kind":"opaque","name":"dax","value":"[Total] - [Gone]"}}]}"##;

const EMPTY_REPORT: &str = r#"{"schema_version":"1.0.0","pages":[]}"#;

struct Exported(Value);

impl Exported {
    fn new() -> Self {
        Self::of([MODEL, DATA, REPORT, ACTIONS])
    }

    fn of([model, data, report, actions]: [&str; 4]) -> Self {
        let read = |source: &str| serde_json::from_str::<Value>(source).unwrap();
        let request = json!({
            "protocol": PROTOCOL,
            "operation": "build_project",
            "model": read(model),
            "datasets": read(data),
            "presentation": read(report),
            "interaction": read(actions),
        });
        let output = process_request(&serde_json::to_vec(&request).unwrap()).unwrap();
        Self(output["project"].clone())
    }

    fn file(&self, end: &str) -> Option<&str> {
        let files = self.0["files"].as_array().unwrap();
        files
            .iter()
            .find(|file| file["relative_path"].as_str().unwrap().ends_with(end))
            .map(|file| file["content"].as_str().unwrap())
    }

    fn visual(&self, id: &str) -> Option<Value> {
        let (page, visual) = (page_id("Home"), visual_id("Home", id));
        let content = self.file(&format!("pages/{page}/visuals/{visual}/visual.json"))?;
        Some(serde_json::from_str::<Value>(content).unwrap()["visual"].clone())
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

#[test]
fn columns_keep_the_column_that_orders_them() {
    let exported = Exported::new();
    let table = exported.file("/tables/T.tmdl").unwrap();
    let sorts: Vec<&str> = table
        .lines()
        .filter(|line| line.contains("sortByColumn"))
        .collect();
    assert_eq!(sorts, ["\t\tsortByColumn: Number"]);
    let month = table.find("column 'Month'").unwrap();
    let number = table.find("column 'Number'").unwrap();
    let place = table.find("sortByColumn").unwrap();
    assert!(month < place && place < number, "{table}");
    assert_eq!(exported.told("hidden_sort"), ["unordered", "cycle"]);
    let order = |id: &str| exported.visual(id).unwrap()["query"]["sortDefinition"].clone();
    assert_eq!(order("months")["sort"][0]["direction"], "Descending");
    assert!(order("unordered").is_null() && order("cycle").is_null());
}

#[test]
fn a_visual_type_is_never_shown_as_a_title() {
    let exported = Exported::new();
    let title = |id: &str| {
        let visual = exported.visual(id).unwrap();
        visual["visualContainerObjects"]["title"][0]["properties"].clone()
    };
    for id in ["months", "tree"] {
        assert_eq!(title(id), json!({"show": literal("false")}));
    }
    assert_eq!(title("unordered")["text"], literal("'Sides'"));
}

#[test]
fn buttons_stay_buttons() {
    let exported = Exported::new();
    let (go, back) = (
        exported.visual("go").unwrap(),
        exported.visual("back").unwrap(),
    );
    for button in [&go, &back] {
        assert_eq!(button["visualType"], "actionButton");
        let outline = &button["objects"]["outline"][0]["properties"]["show"];
        assert_eq!(*outline, literal("false"));
        assert!(button["visualContainerObjects"]["title"].is_null());
    }
    let label = &go["objects"]["text"][1]["properties"];
    assert_eq!(label["text"], literal("'Go'"));
    assert_eq!(label["fontColor"]["solid"]["color"], literal("'#112233'"));
    assert!(back["objects"]["text"].is_null());
    let icon = |button: &Value| button["objects"]["icon"][0]["properties"]["shapeType"].clone();
    assert_eq!(icon(&go), literal("'blank'"));
    assert_eq!(icon(&back), literal("'back'"));
    let link = &back["visualContainerObjects"]["visualLink"][0]["properties"]["type"];
    assert_eq!(*link, literal("'Back'"));
}

#[test]
fn visuals_with_nothing_to_show_do_not_cover_the_others() {
    let exported = Exported::new();
    assert!(exported.visual("group").is_none());
    let tabs = exported.visual("tabs").unwrap();
    assert_eq!(tabs["visualType"], "pageNavigator");
    let layout = &tabs["objects"]["layout"][0]["properties"];
    assert_eq!(layout["orientation"], literal("0D"));
    assert_eq!(exported.told("visual"), ["leaves"]);
    assert!(exported.told("interaction_cross_filter").is_empty());
}

#[test]
fn a_decomposition_tree_is_native_when_it_has_a_value_to_explain() {
    let exported = Exported::new();
    let tree = exported.visual("tree").unwrap();
    assert_eq!(tree["visualType"], "decompositionTreeVisual");
    let roles = &tree["query"]["queryState"];
    assert!(roles["Analyze"].is_object() && roles["ExplainBy"].is_object());
    assert_eq!(exported.visual("leaves").unwrap()["visualType"], "tableEx");
}

#[test]
fn a_table_of_measures_needs_no_data_and_loses_only_unknown_formulas() {
    let exported = Exported::new();
    let table = exported.file("/tables/Only_measures.tmdl").unwrap();
    assert!(table.contains("column '__bridge_anchor'"), "{table}");
    let start = table.find("measure 'Latest'").unwrap();
    let latest = table[start..].split_whitespace().collect::<String>();
    assert!(
        latest.contains("CALCULATE(SUM('T'[Number]),FILTER(ALL('T'[Number]),"),
        "{latest}"
    );
    assert!(table.contains("measure 'Unknown' = BLANK()"), "{table}");
    assert_eq!(exported.told("formula_blank"), ["Unknown"]);
}

fn exported_formula(name: &str) -> String {
    let exported = Exported::of([CONTEXT_MODEL, STATE_DATA, EMPTY_REPORT, STATE_ACTIONS]);
    let table = exported.file("/tables/T.tmdl").unwrap();
    let start = table.find(&format!("measure '{name}' =")).unwrap();
    let written = &table[start..];
    let end = written.find("lineageTag").unwrap_or(written.len());
    let joined: String = written[..end].split_whitespace().collect();
    joined.replace("```", "")
}

#[test]
fn a_filter_reads_measures_outside_the_rows_it_tests() {
    for (name, dax) in [
        ("Last", "MAX('T'[Number])"),
        ("Rows", "SUMX('T',1)"),
        (
            "Bare",
            "CALCULATE([Total],FILTER(ALL('T'),('T'[Number]==MAX('T'[Number]))))",
        ),
        (
            "Measured",
            "(VAR__outer0x0=[Total]RETURNCALCULATE([Total],FILTER(ALL('T'),('T'[Number]==__outer0x0))))",
        ),
        (
            "Filtered",
            "VAR__outer0x0=CALCULATE(MAX('T'[Number]),FILTER('T',IF(ISBLANK('T'[Number]),BLANK(),'T'[Number]<=1)))RETURNCALCULATE([Total],FILTER(ALL('T'[Number]),('T'[Number]==__outer0x0)))",
        ),
        (
            "Cleared",
            "CALCULATE([Total],REMOVEFILTERS(),FILTER(ALL('T'[Number]),'T'[Number]==(VAR__left2=MAX('T'[Number])RETURNIF(ISBLANK(__left2),BLANK(),__left2-1))))",
        ),
        (
            "Grouped",
            "SUMX(SUMMARIZE('T','T'[Side]),VAR__row0x0='T'[Side]RETURNCALCULATE(CALCULATE([Total],FILTER(ALL('T'),('T'[Side]==__row0x0)))))",
        ),
        ("Loose", "BLANK()"),
    ] {
        assert_eq!(exported_formula(name), format!("measure'{name}'={dax}"));
    }
}

#[test]
fn formulas_that_name_something_missing_become_a_notice() {
    let exported = Exported::of([CONTEXT_MODEL, STATE_DATA, EMPTY_REPORT, STATE_ACTIONS]);
    assert!(exported_formula("Kept").contains("SUM(T[Number])+[Total]"));
    for name in ["No table", "No column", "No measure"] {
        assert!(exported_formula(name).ends_with("=BLANK()"), "{name}");
    }
    assert_eq!(
        exported.told("formula_blank"),
        ["Loose", "No table", "No column", "No measure"]
    );
}

fn exported_state() -> Exported {
    Exported::of([STATE_MODEL, STATE_DATA, STATE_REPORT, STATE_ACTIONS])
}

fn bookmark_of(exported: &Exported, button: &str) -> Value {
    let visual = exported.visual(button).unwrap();
    let link = &visual["visualContainerObjects"]["visualLink"][0]["properties"];
    assert_eq!(link["type"], literal("'Bookmark'"));
    let name = link["bookmark"]["expr"]["Literal"]["Value"]
        .as_str()
        .unwrap();
    let file = format!("bookmarks/{}.bookmark.json", name.trim_matches('\''));
    serde_json::from_str(exported.file(&file).unwrap()).unwrap()
}

#[test]
fn bookmarks_show_hide_and_reset_the_same_visuals() {
    let exported = exported_state();
    let id = |name: &str| visual_id("Home", name);
    let show = bookmark_of(&exported, "show");
    assert_eq!(show["displayName"], "Show");
    assert_eq!(
        show["options"],
        json!({
            "applyOnlyToTargetVisuals": true, "targetVisualNames": [id("chart"), id("box")],
            "suppressActiveSection": true, "suppressData": true,
        })
    );
    let state = |bookmark: &Value, name: &str| {
        let section = &bookmark["explorationState"]["sections"][page_id("Home")];
        section["visualContainers"][id(name)]["singleVisual"].clone()
    };
    assert_eq!(state(&show, "chart")["display"], json!({"mode": "hidden"}));
    assert!(state(&show, "box").is_object() && state(&show, "box")["display"].is_null());
    let reset = bookmark_of(&exported, "reset");
    assert_eq!(
        reset["options"],
        json!({"suppressActiveSection": true, "suppressDisplay": true})
    );
    let merged = &state(&reset, "sides")["objects"]["merge"];
    let slicer = exported.visual("sides").unwrap();
    assert!(merged["data"].is_array());
    assert_eq!(merged["data"], slicer["objects"]["data"]);
    assert_eq!(state(&reset, "chart")["objects"], json!({}));
}

fn exported_choice(filters: &Value, names: &Value) -> Exported {
    let mut actions: Value = serde_json::from_str(STATE_ACTIONS).unwrap();
    let page = &mut actions["pages"][0];
    page["navigations"] = json!([{"trigger_source_id":"steps","kind":"bookmark","target_page_id":null,
        "parameters":{"label":"Pick","resets_data":true,"reset_visuals":names,"active_filters":filters}}]);
    let condition = |id: &str, scope: &str, operator: &str, field: &str, value: Value| json!({"filter_id":id,"name":"Side","target_field":field,"operator":operator,"values":[value],"scope":scope,"target_visual_ids":["chart"],"is_interactive_slicer":scope == "page"});
    page["filters"] = json!([
        condition("sides", "page", "in", "T.Side", json!("b")),
        condition("kept", "visual", "less_than", "T.Number", json!(9)),
    ]);
    Exported::of([STATE_MODEL, STATE_DATA, STATE_REPORT, &actions.to_string()])
}

fn read_back(exported: &Exported) -> Vec<Value> {
    let files = exported.0["files"].as_array().unwrap();
    let read =
        |file: &Value| serde_json::from_str::<Value>(file["content"].as_str().unwrap()).unwrap();
    let under = |folder: &str, end: &str| -> Vec<Value> {
        files
            .iter()
            .filter(|file| {
                let path = file["relative_path"].as_str().unwrap();
                path.contains(folder) && path.ends_with(end)
            })
            .map(read)
            .collect()
    };
    let home = format!("pages/{}/", page_id("Home"));
    let visuals = under(&home, "visual.json");
    let page = under(&home, "page.json").remove(0);
    let layout =
        dataviz_core_pbi_analyzers::pbir_layout(&page, &visuals.iter().collect::<Vec<_>>());
    let bookmarks = json!(under("bookmarks/", ".bookmark.json"));
    dataviz_core_pbi_analyzers::pbir_navigator(&json!({}), &bookmarks, &[layout], &page_id("Home"))
}

fn choice(slicer: bool, operator: &str, values: Value) -> Value {
    let (id, scope, field) = if slicer {
        ("sides", "page", "T.Side")
    } else {
        ("bookmark:chart:0", "visual", "T.Number")
    };
    json!({"filter_id":id,"name":"Pick","target_field":field,"operator":operator,"values":values,"scope":scope,"target_visual_ids":["chart"],"is_interactive_slicer":slicer})
}

fn exported_order(sorts: &Value) -> Exported {
    let mut report: Value = serde_json::from_str(STATE_REPORT).unwrap();
    report["pages"][0]["visuals"][0]["bindings"][0]["sort_order"] = json!("asc");
    let mut actions: Value = serde_json::from_str(STATE_ACTIONS).unwrap();
    let action = |parameters: Value| json!({"trigger_source_id":"steps","kind":"bookmark","target_page_id":null,"parameters":parameters});
    actions["pages"][0]["navigations"] = json!([
        action(json!({"label":"Sort","resets_data":true,"active_sorts":sorts})),
        action(json!({"label":"Published","resets_data":true})),
    ]);
    Exported::of([
        STATE_MODEL,
        STATE_DATA,
        &report.to_string(),
        &actions.to_string(),
    ])
}

#[test]
fn a_bookmark_brings_back_the_order_it_saved() {
    let total = json!({"kind":"measure_ref","name":"Total","entity":""});
    let exported = exported_order(&json!([
        {"visual_id":"chart","sort_by":[{"expression":total,"direction":"desc"}]},
    ]));
    assert!(exported.told("interaction_bookmark").is_empty());
    let mut actions = read_back(&exported);
    actions.sort_by_key(|action| action["label"].as_str().unwrap().to_owned());
    let [published, sorted] = actions.as_slice() else {
        panic!("{actions:?}")
    };
    assert!(
        published["reason"].is_null() && published.get("saved_sorts").is_none(),
        "{published}"
    );
    assert!(sorted["reason"].is_null(), "{sorted}");
    let saved = &sorted["saved_sorts"];
    assert_eq!(saved.as_array().map(Vec::len), Some(1), "{sorted}");
    assert_eq!(saved[0]["visual"], visual_id("Home", "chart"));
    assert_eq!(saved[0]["keys"][0]["direction"], "desc");
    let orders: Vec<Value> = exported.0["files"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|file| {
            let path = file["relative_path"].as_str().unwrap();
            path.ends_with(".bookmark.json")
        })
        .map(|file| {
            let read: Value = serde_json::from_str(file["content"].as_str().unwrap()).unwrap();
            let section = &read["explorationState"]["sections"][page_id("Home")];
            let chart = &section["visualContainers"][visual_id("Home", "chart")];
            chart["singleVisual"]["orderBy"][0].clone()
        })
        .collect();
    assert!(
        orders
            .iter()
            .any(|order| order["Direction"] == 2 && order["Expression"]["Measure"].is_object())
    );
    assert!(
        orders
            .iter()
            .any(|order| order["Direction"] == 1 && order["Expression"]["Column"].is_object())
    );
}

#[test]
fn a_bookmark_that_sorts_by_a_field_the_visual_lacks_is_reported() {
    let number = json!({"kind":"field_ref","name":"Number","entity":"T"});
    let exported = exported_order(&json!([
        {"visual_id":"chart","sort_by":[{"expression":number,"direction":"desc"}]},
    ]));
    assert_eq!(exported.told("interaction_bookmark").len(), 1);
    assert_eq!(read_back(&exported).len(), 1);
}

#[test]
fn a_bookmark_brings_back_the_values_it_saved() {
    let filters = json!([
        choice(false, "greater_than", json!([1])),
        choice(true, "in", json!(["a", null])),
    ]);
    let exported = exported_choice(&filters, &json!(["sides", "chart"]));
    assert!(exported.told("interaction_bookmark").is_empty());
    let actions = read_back(&exported);
    let [action] = actions.as_slice() else {
        panic!("{actions:?}")
    };
    assert!(action["reason"].is_null(), "{action}");
    assert_eq!(action["resets_data"], true);
    let saved = action["saved_filters"].as_array().unwrap();
    assert_eq!(saved.len(), 2, "{action}");
    for (id, slicer, property, condition) in [
        (
            "chart",
            false,
            "Number",
            json!({"Comparison":{"ComparisonKind":1,"Right":{"Literal":{"Value":"1L"}}}}),
        ),
        (
            "sides",
            true,
            "Side",
            json!({"In":{"Values":[[{"Literal":{"Value":"'a'"}}],[{"Literal":{"Value":"null"}}]]}}),
        ),
    ] {
        let found = saved.iter().find(|item| item["slicer"] == slicer).unwrap();
        assert_eq!(found["visual"], visual_id("Home", id));
        assert_eq!(found["field"]["Column"]["Property"], property);
        let mut read = found["filter"]["Where"][0]["Condition"].clone();
        for (kind, operand) in [("Comparison", "Left"), ("In", "Expressions")] {
            if let Some(body) = read.get_mut(kind).and_then(Value::as_object_mut) {
                body.remove(operand);
            }
        }
        assert_eq!(read, condition);
    }
}

#[test]
fn a_bookmark_that_cannot_be_written_exactly_keeps_its_note() {
    let all = json!(["sides", "chart"]);
    let mut other = choice(true, "in", json!(["a"]));
    other["filter_id"] = json!("list");
    let mut elsewhere = choice(true, "in", json!([1]));
    elsewhere["target_field"] = json!("T.Number");
    let mut gone = choice(false, "in", json!([1]));
    gone["target_visual_ids"] = json!(["gone"]);
    for (filters, names) in [
        (json!([choice(true, "between", json!(["a", "b"]))]), &all),
        (json!([choice(true, "in", json!(["a"]))]), &json!(["chart"])),
        (json!([other]), &json!(["list"])),
        (json!([elsewhere]), &all),
        (json!([choice(true, "in", json!(["a"])), gone]), &all),
        (json!("a"), &all),
    ] {
        let exported = exported_choice(&filters, names);
        assert_eq!(exported.told("interaction_bookmark"), ["home"], "{filters}");
        assert!(exported.file(".bookmark.json").is_none());
    }
}

#[test]
fn a_bookmark_navigator_lists_only_the_bookmarks_that_work() {
    let exported = exported_state();
    let steps = exported.visual("steps").unwrap();
    assert_eq!(steps["visualType"], "bookmarkNavigator");
    let layout = &steps["objects"]["layout"][0]["properties"];
    assert_eq!(layout["orientation"], literal("1D"));
    let list: Value =
        serde_json::from_str(exported.file("bookmarks/bookmarks.json").unwrap()).unwrap();
    let items = list["items"].as_array().unwrap();
    assert_eq!(items.len(), 3);
    assert_eq!(items[2]["children"].as_array().unwrap().len(), 2);
    let group = format!("'{}'", items[2]["name"].as_str().unwrap());
    let shown = &steps["objects"]["bookmarks"][0]["properties"]["bookmarkGroup"];
    assert_eq!(*shown, literal(&group));
    let first = items[2]["children"][0].as_str().unwrap();
    let file = exported.file(&format!("bookmarks/{first}.bookmark.json"));
    let opened: Value = serde_json::from_str(file.unwrap()).unwrap();
    assert_eq!(opened["displayName"], "Open detail");
    assert_eq!(
        opened["explorationState"]["activeSection"],
        page_id("Detail").as_str()
    );
    assert_eq!(
        opened["options"],
        json!({"targetVisualNames": [], "suppressData": true, "suppressDisplay": true})
    );
    assert_eq!(exported.told("interaction_bookmark"), ["home"]);
}

#[test]
fn measures_that_cannot_be_read_never_break_a_visual() {
    let exported = exported_state();
    let table = exported.file("/tables/T.tmdl").unwrap();
    assert!(table.contains("measure 'Broken' = BLANK()"), "{table}");
    assert!(!table.contains("ERROR("));
    assert_eq!(exported.told("formula_blank"), ["Broken"]);
    let gauge = exported.visual("gauge").unwrap();
    assert_eq!(gauge["visualType"], "textbox");
    let paragraph = &gauge["objects"]["general"][0]["properties"]["paragraphs"][0];
    let shown = paragraph["textRuns"][0]["value"].as_str().unwrap();
    assert!(shown.starts_with("Units\nThis visual was not exported because"));
    assert_eq!(exported.told("unreadable"), ["gauge"]);
}

#[test]
fn dates_name_their_month_and_keep_their_minutes() {
    let exported = exported_state();
    let table = exported.file("/tables/T.tmdl").unwrap();
    assert!(
        table.contains("formatString: dd MMM yyyy hh:mm\n"),
        "{table}"
    );
    let chart = exported.visual("chart").unwrap();
    let shown = &chart["query"]["queryState"]["Y"]["projections"][0]["format"];
    assert_eq!(*shown, "yyyy-MM-dd");
}

#[test]
fn tight_titles_and_list_slicers_look_like_the_source() {
    let exported = exported_state();
    let title = exported.visual("tight").unwrap();
    let paragraph = &title["objects"]["general"][0]["properties"]["paragraphs"][0];
    assert_eq!(paragraph["textRuns"][0]["textStyle"]["fontSize"], "20pt");
    let padding = &title["visualContainerObjects"]["padding"][0]["properties"];
    assert_eq!(padding["top"], literal("0D"));
    let list = exported.visual("list").unwrap();
    assert_eq!(list["visualType"], "listSlicer");
    assert!(list["query"]["queryState"]["Values"].is_object());
}

fn measure(table: &str, name: &str) -> Value {
    json!({"Measure": {"Expression": {"SourceRef": {"Entity": table}}, "Property": name}})
}

fn formatted(intent: &str, native: &str, entries: Value) -> Exported {
    formatted_with(intent, native, entries, Value::Null)
}

fn formatted_with(intent: &str, native: &str, entries: Value, scale: Value) -> Exported {
    let report = json!({"schema_version": "1.0.0", "pages": [{"page_id": "home", "name": "Home", "visuals": [{
        "visual_id": "v", "intent": intent, "title": "V",
        "properties": {"pbir_visual_type": native, "native_formatting": entries, "color_scale": scale},
        "bindings": [
            {"binding_id": "a", "field_name": "T.Side", "role": if intent == "bar" { "y_axis" } else { "row" }},
            {"binding_id": "b", "field_name": "Total", "role": if intent == "bar" { "x_axis" } else { "value" }},
        ],
    }]}]})
    .to_string();
    Exported::of([STATE_MODEL, STATE_DATA, &report, "null"])
}

#[test]
fn rules_and_lines_of_power_bi_are_written_again() {
    let total = measure("T", "Total");
    let wildcard = json!([{"dataViewWildcard": {"matchingOption": 1}}]);
    let rule =
        |field: &Value| json!({"solid": {"color": {"expr": {"FillRule": {"Input": field}}}}});
    let exported = formatted(
        "table",
        "tableEx",
        json!([
            {"card": "values", "properties": {"backColor": rule(&total), "fontColor": rule(&measure("T", "Gone"))},
             "selector": {"data": wildcard, "field": total}},
            {"card": "values", "properties": {"backColor": rule(&total)}, "selector": {"field": measure("T", "Broken")}},
        ]),
    );
    assert_eq!(
        exported.visual("v").unwrap()["objects"]["values"],
        json!([{"properties": {"backColor": rule(&total)},
            "selector": {"data": wildcard, "metadata": "T.Total"}}])
    );
    assert_eq!(exported.told("formatting"), ["v"]);

    let average = |field: Value| json!({"value": {"expr": {"Aggregation": {"Expression": {"SelectRef": field}, "Function": 1}}}});
    let lines = json!([
        {"card": "referenceLine", "properties": average(json!({"Field": total})), "selector": {"field": total, "id": "1"}},
        {"card": "y1AxisReferenceLine", "properties": {"value": literal("120D")}, "selector": {"id": "1"}},
        {"card": "dataPoint", "properties": {"fill": rule(&total)}, "selector": {"data": wildcard}},
    ]);
    let exported = formatted("bar", "barChart", lines.clone());
    for input in ["Total", "Other"] {
        let scale = json!({"input": format!("measure:{input}"), "supplemental": input == "Other",
            "min_color": "#A0D1FF", "mid_color": "#4070A0", "max_color": "#094780"});
        let shaded = formatted_with("bar", "barChart", lines.clone(), scale);
        assert_eq!(shaded.visual("v"), exported.visual("v"));
        assert_eq!(shaded.told("formatting"), exported.told("formatting"));
    }
    let objects = &exported.visual("v").unwrap()["objects"];
    assert_eq!(
        objects["referenceLine"],
        json!([{"properties": average(json!({"ExpressionName": "T.Total"})),
            "selector": {"metadata": "T.Total", "id": "1"}}])
    );
    assert_eq!(
        objects["y1AxisReferenceLine"],
        json!([{"properties": {"value": literal("120D")}, "selector": {"id": "1"}}])
    );
    assert_eq!(objects["dataPoint"][0]["properties"]["fill"], rule(&total));
    assert!(exported.told("formatting").is_empty());
    assert!(exported.told("analytics_line").is_empty());

    let exported = formatted("bar", "columnChart", lines);
    assert!(
        exported.visual("v").unwrap()["objects"]
            .get("referenceLine")
            .is_none()
    );
    assert_eq!(exported.told("formatting"), ["v"]);
    assert_eq!(exported.told("analytics_line"), ["v"]);
}

#[test]
fn totals_of_power_bi_are_written_again() {
    let exported = |origin: &str, native: &str, totals: Value| {
        let intent = if native == "pivotTable" {
            "pivot_matrix"
        } else {
            "table"
        };
        let bound = |id: &str, field: &str, role: &str| json!({"binding_id": id, "field_name": field, "role": role});
        let report = json!({"schema_version": "1.0.0", "metadata": {"origin": origin}, "pages": [{
            "page_id": "home", "name": "Home", "visuals": [{
                "visual_id": "v", "intent": intent, "title": "V",
                "properties": {"pbir_visual_type": native, "display_style": {"totals": totals}},
                "bindings": [
                    bound("a", "T.Side", "row"),
                    bound("b", "T.Month", "row_2"),
                    bound("c", "T.Number", "column"),
                    bound("d", "Total", "value"),
                ],
            }],
        }]})
        .to_string();
        let exported = Exported::of([MODEL, DATA, &report, "null"]);
        exported.visual("v").unwrap()["objects"].clone()
    };
    let off = |name: &str| json!({"properties": {name: literal("false")}});
    for (totals, expected) in [
        (json!({"rows": [0], "columns": []}), Value::Null),
        (json!({"rows": [], "columns": []}), json!([off("totals")])),
        (Value::Null, Value::Null),
    ] {
        let objects = exported("power_bi", "tableEx", totals);
        assert_eq!(objects["total"], expected);
    }
    let level = |name: &str, value: &str| json!({"properties": {"levelSubtotalEnabled": literal(value)}, "selector": {"metadata": name}});
    for (totals, expected) in [
        (json!({"rows": [0, 1], "columns": [0]}), Value::Null),
        (
            json!({"rows": [0, 1], "columns": [0], "row_position":"top"}),
            json!([{"properties":{"rowSubtotalsPosition":literal("'Top'")}}]),
        ),
        (
            json!({"rows": [0, 1], "columns": [], "row_position":"bottom"}),
            json!([{"properties":{"rowSubtotalsPosition":literal("'Bottom'"), "columnSubtotals":literal("false")}}]),
        ),
        (
            json!({"rows": [], "columns": [0]}),
            json!([off("rowSubtotals")]),
        ),
        (
            json!({"rows": [1], "columns": []}),
            json!([
                {"properties": {"perRowLevel": literal("true"), "columnSubtotals": literal("false")}},
                level("T.Side", "false"),
                level("T.Month", "true"),
            ]),
        ),
    ] {
        let objects = exported("power_bi", "pivotTable", totals);
        assert_eq!(objects["subTotals"], expected);
    }
    let objects = exported("tableau", "tableEx", json!({"rows": [0], "columns": []}));
    assert_eq!(objects["total"], json!([off("totals")]));
}

fn narrative(properties: Value, bindings: Value) -> Exported {
    const PEOPLE: &str = r#"{"schema_version":"2.0.0","name":"m","entities":[{"name":"Sales","fields":[{"name":"Person","data_type":"integer"},{"name":"Amount","data_type":"integer"}]},{"name":"People","fields":[{"name":"Id","data_type":"integer"},{"name":"Name","data_type":"string"}]}],"metrics":[{"name":"Total","entity":"Sales","expression":{"kind":"agg","name":"sum","children":[{"kind":"field_ref","name":"Amount","entity":"Sales"}]}},{"name":"Staff","entity":"People","expression":{"kind":"agg","name":"count","children":[{"kind":"field_ref","name":"Id","entity":"People"}]}}]}"#;
    const ROWS: &str = r#"{"Sales":{"name":"Sales","columns":["Person","Amount"],"rows":[[1,5],[2,7]]},"People":{"name":"People","columns":["Id","Name"],"rows":[[1,"Ann"],[2,"Bob"]]}}"#;
    let report = json!({"schema_version": "1.0.0", "pages": [{"page_id": "home", "name": "Home",
        "visuals": [{"visual_id": "text", "intent": "text_box", "title": "",
            "properties": properties, "bindings": bindings}]}]});
    let actions = json!({"schema_version": "1.1.0", "pages": []});
    Exported::of([PEOPLE, ROWS, &report.to_string(), &actions.to_string()])
}

fn ranked_properties() -> Value {
    json!({
        "pbir_visual_type": "textbox",
        "inline_values": [
            {"value_ref": "field:__inline_1", "entity": "People", "key": "Id", "column": "Name",
                "measure": "Total", "direction": "desc"},
            {"value_ref": "field:__inline_3", "entity": "People", "key": "Id",
                "measure": "Staff", "direction": "asc", "format_string": "0.0%"},
        ],
        "paragraphs": [
            {"runs": [{"text": "…", "value_ref": "field:__inline_1"}, {"text": " sold "},
                {"text": "…", "measure_ref": "measure:Total"}]},
            {"runs": [{"text": "…", "value_ref": "field:__inline_3"}]},
        ],
    })
}

#[test]
fn a_text_box_writes_the_query_of_its_first_group_again() {
    let total = json!([{"binding_id": "text::value_2_0", "field_name": "Total", "role": "value"}]);
    let exported = narrative(ranked_properties(), total.clone());
    assert!(exported.told("inline_text").is_empty());
    let visual = exported.visual("text").unwrap();
    assert_eq!(visual["visualType"], "textbox");
    let entries = visual["objects"]["values"].as_array().unwrap();
    let ids: Vec<_> = entries
        .iter()
        .map(|entry| &entry["selector"]["id"])
        .collect();
    assert_eq!(ids, ["Value", "Value2", "Value3"]);
    let shown = |index: usize| {
        let aggregation = &entries[index]["properties"]["expr"]["expr"]["Aggregation"];
        assert_eq!(aggregation["Function"], 3);
        let column = &aggregation["Expression"]["Column"];
        (
            column["Property"].clone(),
            column["Expression"]["Subquery"]["Query"].clone(),
        )
    };
    let item = |kind: &str, source: &str, name: &str| json!({kind: {"Expression": {"SourceRef": {"Source": source}}, "Property": name}});
    let named = |mut item: Value, name: &str| {
        item["Name"] = json!(name);
        item
    };
    let (people, sales) = (
        json!({"Name": "k", "Entity": "People", "Type": 0}),
        json!({"Name": "m", "Entity": "Sales", "Type": 0}),
    );
    let key = item("Column", "k", "Id");
    let kept = json!([{"Condition": {"In": {"Expressions": [key],
        "Table": {"SourceRef": {"Source": "subquery"}}}}}]);
    let order = json!([{"Direction": 2, "Expression": item("Measure", "m", "Total")}]);
    let inner = json!({"Version": 2, "From": [people, sales], "Select": [named(key.clone(), "People.Id")],
        "OrderBy": order, "Top": 1});
    let nested = |query: &Value| json!({"Name": "subquery", "Expression": {"Subquery": {"Query": query}}, "Type": 2});
    assert_eq!(
        shown(0),
        (
            json!("People.Name"),
            json!({"Version": 2, "From": [people, sales, nested(&inner)],
                "Select": [named(item("Column", "k", "Name"), "People.Name")],
                "Where": kept, "OrderBy": order})
        )
    );
    assert_eq!(shown(1).1["Select"][0]["Measure"]["Property"], "Total");
    let order = json!([{"Direction": 1, "Expression": item("Measure", "k", "Staff")}]);
    let inner = json!({"Version": 2, "From": [people], "Select": [named(key.clone(), "People.Id")],
        "OrderBy": order, "Top": 1});
    assert_eq!(
        shown(2),
        (
            json!("People.Staff"),
            json!({"Version": 2, "From": [people, nested(&inner)],
                "Select": [named(item("Measure", "k", "Staff"), "People.Staff")], "Where": kept})
        )
    );
    assert_eq!(entries[2]["properties"]["formatString"], literal("'0.0%'"));
    assert!(entries[0]["properties"].get("formatString").is_none());
    let paragraphs = &visual["objects"]["general"][0]["properties"]["paragraphs"];
    for (paragraph, run, id) in [(0, 0, "Value"), (0, 2, "Value2"), (1, 0, "Value3")] {
        let run = &paragraphs[paragraph]["textRuns"][run]["value"];
        assert_eq!(run["selector"]["id"], id);
    }
}

#[test]
fn an_exported_text_box_is_read_again_with_the_same_groups() {
    let total = json!([{"binding_id": "text::value_2_0", "field_name": "Total", "role": "value"}]);
    let visual = narrative(ranked_properties(), total)
        .visual("text")
        .unwrap();
    let style = dataviz_core_pbi_analyzers::theme::text_style(&visual);
    assert_eq!(
        style["inline_values"],
        json!([
            {"entity": "People", "key": "Id", "column": "Name", "measure_entity": "Sales",
                "measure": "Total", "direction": "desc"},
            {"entity": "Sales", "property": "Total"},
            {"entity": "People", "key": "Id", "measure_entity": "People", "measure": "Staff",
                "direction": "asc", "format_string": "0.0%"},
        ])
    );
    assert!(!style.contains_key("omitted_text"));
    let source = ranked_properties();
    for (paragraph, run) in [(0, 0), (0, 1), (0, 2), (1, 0)] {
        let path = format!("/{paragraph}/runs/{run}");
        let read = style["paragraphs"].pointer(&path).unwrap();
        let given = source["paragraphs"].pointer(&path).unwrap();
        for name in ["text", "value_ref", "measure_ref"] {
            assert_eq!(read[name], given[name], "{path} {name}");
        }
    }
}

#[test]
fn text_of_a_missing_group_is_told_and_keeps_its_box() {
    let mut alone = ranked_properties();
    alone["inline_values"].as_array_mut().unwrap().truncate(1);
    alone["paragraphs"] = json!([{"runs": [{"text": "…", "value_ref": "field:__inline_1"}]}]);
    let exported = narrative(alone.clone(), json!([]));
    assert!(exported.told("inline_text").is_empty());
    let visual = exported.visual("text").unwrap();
    assert_eq!(visual["visualType"], "textbox");
    assert_eq!(visual["objects"]["values"].as_array().unwrap().len(), 1);
    for (path, value) in [
        ("/inline_values/0/measure", json!("Gone")),
        ("/inline_values/0/key", json!("Gone")),
        ("/inline_values/0/column", json!("Gone")),
        ("/inline_values/0/direction", json!("up")),
        ("/paragraphs/0/runs/0/value_ref", json!("field:__inline_2")),
        ("/paragraphs/0/runs/0/text", json!("Bob")),
    ] {
        let mut changed = alone.clone();
        *changed.pointer_mut(path).unwrap() = value;
        let exported = narrative(changed, json!([]));
        let visual = exported.visual("text").unwrap();
        assert_eq!(exported.told("inline_text"), ["text"], "{path}");
        assert_eq!(visual["visualType"], "textbox");
        assert!(visual["objects"].get("values").is_none());
        let runs = &visual["objects"]["general"][0]["properties"]["paragraphs"][0]["textRuns"];
        assert!(runs[0]["value"].is_string());
    }
}
