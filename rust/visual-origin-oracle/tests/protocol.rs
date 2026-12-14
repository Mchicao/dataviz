use dataviz_visual_origin_oracle::{PROTOCOL, run};
use serde_json::{Value, json};

fn call(request: &Value) -> Value {
    serde_json::from_slice(&run(request.to_string().as_bytes())).expect("json response")
}

fn plan(xml: &str) -> Value {
    let response = call(&json!({
        "protocol": PROTOCOL,
        "op": "extract_origin_plan",
        "xml": xml,
        "workbook_member": "book.twb",
    }));
    assert_eq!(response["status"], "ok", "{response}");
    response["plan"].clone()
}

fn reason(xml: &str) -> String {
    let response = call(&json!({
        "protocol": PROTOCOL,
        "op": "extract_origin_plan",
        "xml": xml,
        "workbook_member": "book.twb",
    }));
    assert_eq!(response["status"], "rejected", "{response}");
    response["reason"].as_str().unwrap_or_default().to_owned()
}

#[test]
fn rejects_duplicate_keys_unknown_ops_and_extra_keys() {
    let duplicate = format!(
        r#"{{"protocol":"{PROTOCOL}","op":"parameter_captions","xml":"<a/>","xml":"<b/>"}}"#
    );
    let out: Value = serde_json::from_slice(&run(duplicate.as_bytes())).expect("json");
    assert_eq!(out["reason"], "json_duplicate_key");
    let out = call(&json!({"protocol": PROTOCOL, "op": "nope"}));
    assert_eq!(out["reason"], "unsupported_op");
    let out =
        call(&json!({"protocol": PROTOCOL, "op": "parameter_captions", "xml": "<a/>", "x": 1}));
    assert_eq!(out["reason"], "bad_request_keys");
    let out = call(&json!({"protocol": "other", "op": "parameter_captions", "xml": "<a/>"}));
    assert_eq!(out["reason"], "protocol_mismatch");
    let out: Value = serde_json::from_slice(&run(b"[[[[[[1]]]]]]")).expect("json");
    assert_eq!(out["reason"], "json_depth_budget");
}

#[test]
fn rejects_dtd_and_malformed_xml() {
    assert_eq!(
        reason("<!DOCTYPE w [<!ENTITY a \"b\">]><workbook>&a;</workbook>"),
        "invalid_xml"
    );
    assert_eq!(reason("<workbook>"), "invalid_xml");
    assert_eq!(reason("<workbook>&#1;</workbook>"), "invalid_xml");
    assert_eq!(reason("<p:workbook/>"), "invalid_xml");
}

#[test]
fn element_text_skips_comments_like_element_tree() {
    let xml = "<workbook><worksheets><worksheet name='W'><table>\
        <rows>[d].[sum:<!--c-->Sales:qk]</rows><cols>[d].[none:<![CDATA[Re]]>gion:nk]<x/>[d].[none:Late:nk]</cols>\
        </table></worksheet></worksheets></workbook>";
    let out = plan(xml);
    assert_eq!(
        out["visuals"][0]["data_roles"],
        json!({"x_axis": "field:Region", "y_axis": "measure:Sales"})
    );
    assert_eq!(out["visuals"][0]["kind"], "bar");
}

#[test]
fn namespaced_attributes_do_not_match_plain_names() {
    let xml = "<workbook xmlns:p='urn:x-test'><worksheets>\
        <worksheet p:name='Hidden' name='Shown'/></worksheets></workbook>";
    let out = plan(xml);
    assert_eq!(out["visuals"][0]["name"], "Shown");
    assert_eq!(
        out["visuals"][0]["kind_cause"],
        Value::Null,
        "visual payload must not leak internal facts"
    );
}

fn nested(depth: usize) -> String {
    let mut xml = String::from("<workbook><dashboards><dashboard name='D'><zones>");
    for _ in 0..depth {
        xml.push_str(
            "<zone type-v2='layout-flow' title='a>b'><!-- <x> --><![CDATA[<y>]]><?p <z>?>",
        );
    }
    for _ in 0..depth {
        xml.push_str("<leaf/></zone>");
    }
    xml.push_str("</zones></dashboard></dashboards></workbook>");
    xml
}

#[test]
fn deep_nesting_is_bounded_without_stack_overflow() {
    let out = plan(&nested(1020));
    assert_eq!(out["pages"][0]["visuals_count"], 0);
    assert_eq!(reason(&nested(1021)), "xml_depth_budget");
    assert_eq!(reason(&nested(100_000)), "xml_depth_budget");
    assert_eq!(reason("<!DOCTYPE workbook><workbook/>"), "invalid_xml");
}

#[test]
fn python_float_and_z_order_semantics() {
    let zone = |attrs: &str| {
        format!(
            "<workbook><worksheets><worksheet name='W'/></worksheets>\
             <dashboards><dashboard name='D'><zones><zone name='W' {attrs}/></zones></dashboard></dashboards></workbook>"
        )
    };
    let out = plan(&zone(
        "x=' 1_0 ' y='\u{661}' w='5' h='6' z-order='' z_order='9'",
    ));
    assert_eq!(
        out["visuals"][0]["geometry"],
        json!({"x": 10.0, "y": 1.0, "width": 5.0, "height": 6.0, "z_index": 0, "layout_mode": "tiled"})
    );
    let out = plan(&zone(
        "x='0' y='0' w='5' h='6' z_order='-2.9' floating='Yes'",
    ));
    assert_eq!(out["visuals"][0]["geometry"]["z_index"], -2);
    assert_eq!(out["visuals"][0]["geometry"]["layout_mode"], "floating");
    let out = plan(&zone("x='0' y='0' w='5' h='6' z-order='nan'"));
    assert_eq!(out["visuals"][0]["geometry"], json!({}));
    assert_eq!(
        reason(&zone("x='0' y='0' w='0' h='6' z-order='inf'")),
        "z_index_overflow"
    );
    assert_eq!(
        reason(&zone("x='0' y='0' w='5' h='6' z-order='1e30'")),
        "z_index_budget"
    );
    assert_eq!(
        reason(&zone("x='inf' y='0' w='5' h='6'")),
        "non_finite_geometry"
    );
    let out = plan(&zone("x='50000' y='0' w='100000' h='100000'"));
    assert_eq!(out["visuals"][0]["geometry"]["x"], 640.0);
    assert_eq!(out["visuals"][0]["geometry"]["height"], 720.0);
}

#[test]
fn casefold_and_ignorecase_follow_python() {
    let xml = "<workbook><worksheets><worksheet name='W'><table>\
        <panes><pane><mark class='STRAßE'/></pane><pane><mark class='strasse'/></pane></panes>\
        <rows>[d].[ſum:Sales:qK]</rows><cols>[d].[none:Region:nk]</cols>\
        </table></worksheet></worksheets></workbook>";
    let out = plan(xml);
    assert_eq!(out["visuals"][0]["kind"], "table");
    assert_eq!(
        out["visuals"][0]["data_roles"],
        json!({"x_axis": "field:Region", "y_axis": "field:Sales"})
    );
    let issues = out["metadata"]["not_evaluable"].as_array().expect("issues");
    assert!(issues.iter().all(|item| item["fact"] != "visual.kind"));
}

#[test]
fn captions_keep_first_position_and_last_value() {
    let xml = "<workbook><column name='[P1]' caption='A' param-domain-type='list'/>\
        <column name='[P2]' caption='B' param-domain-type='list'/>\
        <column name='[P1]' caption=' C ' param-domain-type='range'/>\
        <column name='[P3]' caption='D'/></workbook>";
    let out = call(&json!({"protocol": PROTOCOL, "op": "parameter_captions", "xml": xml}));
    assert_eq!(out["status"], "ok");
    let keys: Vec<&String> = out["captions"].as_object().expect("map").keys().collect();
    assert_eq!(keys, ["P1", "P2"]);
    assert_eq!(out["captions"], json!({"P1": "C", "P2": "B"}));
}
