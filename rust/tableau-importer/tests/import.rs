use serde_json::{Value, json};
use tableau_importer::{MAX_XML_BYTES, PROTOCOL, import_request};

fn request(xml: &str) -> Value {
    json!({"protocol":PROTOCOL,"xml":xml,"source_name":"original.twbx","workbook_name":"original","provenance":{"schema_version":"1.0","artifact_path":"Demos/original.twbx","artifact_hash":"a".repeat(64),"hash_algorithm":"sha256","origin":"tableau"}})
}

fn import(xml: &str) -> Value {
    import_request(&serde_json::to_vec(&request(xml)).unwrap()).unwrap()
}

fn rejection(xml: &str) -> &'static str {
    import_request(&serde_json::to_vec(&request(xml)).unwrap()).unwrap_err()
}

#[test]
fn original_package_identity_and_hash_are_not_recomputed() {
    let doc = import(
        "<workbook version='18.1'><future enabled='true'>original<x/>tail</future></workbook>",
    );
    assert_eq!(doc["metadata"], json!({"source_name":"original.twbx"}));
    assert_eq!(doc["provenance"], request("")["provenance"]);
    assert_eq!(doc["root"]["name"], "original");
    assert_eq!(
        doc["root"]["children"][0]["raw_payload"],
        json!({"tag":"future","attrib":{"enabled":"true"},"text":"original","children":[{"tag":"x"}]})
    );
}

#[test]
fn comments_and_processing_instructions_match_elementtree_text() {
    let doc = import(
        "<workbook><future>first<!-- comment -->second<?target data?>third<child/>tail</future></workbook>",
    );
    assert_eq!(
        doc["root"]["children"][0]["raw_payload"]["text"],
        "firstsecondthird"
    );
    assert_eq!(
        doc["root"]["children"][0]["raw_payload"]["children"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn namespace_attribute_names_are_expanded() {
    let doc = import(
        "<workbook xmlns='urn:workbook' xmlns:u='urn:user'><future u:key='value'/></workbook>",
    );
    assert_eq!(
        doc["root"]["children"][0]["attributes"],
        json!({"{urn:user}key":"value"})
    );
}

#[test]
fn worksheet_title_expansion_obeys_exact_utf8_scalar_boundary() {
    for name in ["x".repeat(65_536), "é".repeat(32_768)] {
        for (count, accepted) in [(16, true), (17, false)] {
            let xml = format!(
                "<workbook><worksheets><worksheet name='{name}'><title><![CDATA[{}]]></title></worksheet></worksheets></workbook>",
                "<Sheet Name>".repeat(count)
            );
            let result = import_request(&serde_json::to_vec(&request(&xml)).unwrap());
            if accepted {
                let doc = result.unwrap();
                let title = doc["root"]["children"][0]["attributes"]["title"]
                    .as_str()
                    .unwrap();
                assert_eq!(title.len(), 1024 * 1024);
                assert!(title == name.repeat(count));
            } else {
                assert_eq!(result.err(), Some("scalar_limit"));
            }
        }
    }
}

#[test]
fn enum_attributes_reject_unicode_folding_and_use_first_local_name() {
    for attribute in [
        "ui-builder='identity-ſet'",
        "ui-enumeration='excluſive'",
        "class='relative-ſate'",
    ] {
        let xml = format!(
            "<workbook><worksheets><worksheet name='W'><filter {attribute}/></worksheet></worksheets></workbook>"
        );
        assert_eq!(rejection(&xml), "unsupported_structure");
    }
    let doc = import(
        "<workbook xmlns:x='urn:x'><worksheets><worksheet name='W'><filter><groupfilter function='member' member='falſe' ui-enumeration='inclusive' x:ui-enumeration='exclusive'/></filter></worksheet></worksheets></workbook>",
    );
    let filter = &doc["root"]["children"][0]["children"][0]["attributes"];
    assert_eq!(filter["operator"], "eq");
    assert_eq!(filter["values"], json!(["falſe"]));
}

#[test]
fn duplicate_node_ids_fail_closed() {
    assert_eq!(
        rejection(
            "<workbook><datasources><datasource name='same'/><datasource name='same'/></datasources></workbook>"
        ),
        "duplicate_identity"
    );
}

#[test]
fn unknown_compact_structures_fail_closed_but_raw_subtrees_are_kept() {
    assert_eq!(
        rejection(
            "<workbook><datasources><datasource name='D'><column name='[A]'><future/></column></datasource></datasources></workbook>"
        ),
        "unsupported_structure"
    );
    let doc = import(
        "<workbook><worksheets><worksheet name='W'><table><panes><pane><future key='kept'/></pane></panes></table></worksheet></worksheets></workbook>",
    );
    assert_eq!(
        doc["root"]["children"][0]["children"][0]["raw_payload"]["children"][0]["tag"],
        "future"
    );
}

#[test]
fn conflicting_extract_bindings_fail_closed() {
    assert_eq!(
        rejection(
            "<workbook><datasources><datasource name='D'><extract><connection dbname='Data/a.hyper'><cols><map key='[A]' value='[T].[a]'/><map key='[A]' value='[T].[b]'/></cols></connection></extract></datasource></datasources></workbook>"
        ),
        "conflicting_bindings"
    );
}

#[test]
fn dtd_and_external_entities_are_not_resolved() {
    assert_eq!(rejection("<!DOCTYPE workbook><workbook/>"), "unsafe_xml");
    assert_eq!(
        rejection(
            "<!DOCTYPE workbook [<!ENTITY ext SYSTEM 'file:///secret'>]><workbook>&ext;</workbook>"
        ),
        "unsafe_xml"
    );
    let doc = import("<workbook><future>&lt;!DOCTYPE harmless</future></workbook>");
    assert_eq!(
        doc["root"]["children"][0]["raw_payload"]["text"],
        "<!DOCTYPE harmless"
    );
}

#[test]
fn depth_is_checked_before_tree_construction() {
    let xml = format!(
        "<workbook>{}{}</workbook>",
        "<x>".repeat(10_000),
        "</x>".repeat(10_000)
    );
    assert_eq!(rejection(&xml), "depth_limit");
}

#[test]
fn input_scalar_and_node_limits_are_independent() {
    assert_eq!(rejection(&"x".repeat(MAX_XML_BYTES + 1)), "input_limit");
    assert_eq!(
        rejection(&format!(
            "<workbook><x a='{}'/></workbook>",
            "x".repeat(1024 * 1024 + 1)
        )),
        "scalar_limit"
    );
    assert_eq!(
        rejection(&format!("<workbook>{}</workbook>", "<x/>".repeat(100_001))),
        "node_limit"
    );
}

#[test]
fn output_and_repeated_traversal_are_bounded_before_ast_amplification() {
    let many_text = format!(
        "<workbook>{}</workbook>",
        format!("<future>{}</future>", "x".repeat(900_000)).repeat(14)
    );
    assert_eq!(rejection(&many_text), "output_limit");
    let nested = format!(
        "<workbook><dashboards><dashboard><zones>{}{}{}</zones></dashboard></dashboards></workbook>",
        "<zone>".repeat(50),
        "<zone/>".repeat(45_000),
        "</zone>".repeat(50)
    );
    assert_eq!(rejection(&nested), "traversal_limit");
}

#[test]
fn attribute_budgets_precede_tree_and_duplicate_check_amplification() {
    let attributes = (0..1025).map(|i| format!(" a{i}='x'")).collect::<String>();
    assert_eq!(
        rejection(&format!("<workbook{attributes}/>")),
        "attribute_limit"
    );
    assert_eq!(rejection("<workbook a='1' a='2'/>"), "invalid_xml");
}

#[test]
fn malformed_request_is_rejected_without_panicking() {
    let mut r = request("<workbook/>");
    r["provenance"] = json!({"one":1,"two":2,"three":3,"four":4,"five":5});
    assert_eq!(
        import_request(&serde_json::to_vec(&r).unwrap()).unwrap_err(),
        "invalid_request"
    );
    assert_eq!(import_request(b"[]").unwrap_err(), "invalid_request");
}

#[test]
fn numeric_literals_keep_invalid_separators_and_large_integer_identity() {
    let doc = import(
        "<workbook><worksheets><worksheet name='W'><filter><groupfilter function='member' member='1__2'/><groupfilter function='member' member='-99999999999999999999999999999'/><groupfilter function='member' member='1_000.25'/></filter></worksheet></worksheets></workbook>",
    );
    let values = &doc["root"]["children"][0]["children"][0]["attributes"]["values"];
    assert_eq!(values[0], "1__2");
    assert_eq!(values[1].to_string(), "-99999999999999999999999999999");
    assert_eq!(values[2], json!(1000.25));
}

#[test]
fn worksheet_table_calcs_and_sorts_are_extracted_deterministically() {
    let doc = import(
        "<workbook><datasources><datasource name='Orders'><column name='[Idx]' role='measure'><calculation formula='INDEX()'><table-calc ordering-type='Field' ordering-field='[Orders].[none:Region:nk]'/></calculation></column></datasource></datasources><worksheets><worksheet name='W'><table><view><datasource-dependencies datasource='Orders'><column-instance column='[Idx]' derivation='User' name='[usr:Idx:4]' type='quantitative'><table-calc ordering-type='Columns'/></column-instance></datasource-dependencies><computed-sort column='[Orders].[none:Region:nk]' direction='DESC' using='[Orders].[sum:Sales:qk]'/><shelf-sorts><shelf-sort-v2 dimension-to-sort='[Orders].[none:Region:nk]' direction='ASC' measure-to-sort-by='[Orders].[sum:Sales:qk]' shelf='rows'/></shelf-sorts></view><rows>[Orders].[none:Region:nk]</rows></table></worksheet></worksheets></workbook>",
    );
    let ds = &doc["root"]["children"][0];
    let idx_col = &ds["children"][0];
    assert_eq!(
        idx_col["attributes"]["table_calc"],
        json!({"ordering_type": "Field", "order_fields": []})
    );
    assert_eq!(
        idx_col["attributes"]["table_calc_spec"]["ordering_field"],
        "[Orders].[none:Region:nk]"
    );
    let ws = &doc["root"]["children"][1];
    assert_eq!(
        ws["attributes"]["table_calcs"][0]["instance"],
        "[usr:Idx:4]"
    );
    assert_eq!(
        ws["attributes"]["table_calcs"][0]["table_calcs"][0]["ordering_type"],
        "Columns"
    );
    assert_eq!(ws["attributes"]["sorts"][0]["kind"], "computed");
    assert_eq!(ws["attributes"]["sorts"][1]["kind"], "shelf");
}
