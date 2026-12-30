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
fn date_calculations_keep_the_workbook_locale() {
    let doc = import(
        "<workbook locale='en_GB'><datasources><datasource name='T'><column name='[Day]' datatype='date'><calculation class='tableau' formula='DATE([s])'/></column></datasource></datasources></workbook>",
    );
    let attrs = &doc["root"]["children"][0]["children"][0]["attributes"];
    assert_eq!(attrs["workbook_locale"], "en_GB");
    assert_eq!(attrs["formula"], "DATE([s])");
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
fn unknown_compact_structures_are_listed_and_raw_subtrees_are_kept() {
    let doc = import(
        "<workbook><datasources><datasource name='D'><column name='[A]'><future/></column></datasource></datasources></workbook>",
    );
    assert_eq!(
        doc["root"]["attributes"]["unrecognized_elements"],
        json!(["column/future"])
    );
    assert_eq!(doc["root"]["children"][0]["children"][0]["name"], "[A]");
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
        rejection(&format!(
            "<workbook>{}</workbook>",
            "<x/>".repeat(4_000_001)
        )),
        "node_limit"
    );
}

#[test]
fn output_and_repeated_traversal_are_bounded_before_ast_amplification() {
    let many_text = format!(
        "<workbook>{}</workbook>",
        format!("<future>{}</future>", "x".repeat(900_000)).repeat(56)
    );
    assert_eq!(rejection(&many_text), "output_limit");
    let nested = format!(
        "<workbook><dashboards><dashboard><zones>{}{}{}</zones></dashboard></dashboards></workbook>",
        "<zone>".repeat(50),
        "<zone/>".repeat(900_000),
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

fn descend<'a>(node: &'a Value, name: &str) -> Option<&'a Value> {
    if node["name"] == name {
        return Some(node);
    }
    node["children"]
        .as_array()?
        .iter()
        .find_map(|child| descend(child, name))
}

#[test]
fn uncertain_clock_parts_keep_the_original_pill() {
    let doc = import("<workbook><datasources><datasource name='ds'>
        <column name='[Stamp]' datatype='datetime'/><column name='[Stamp (hour)]' datatype='integer'/>
        <column name='[Day]' datatype='date'/></datasource></datasources><worksheets>
        <worksheet name='Clock'><table><view/><rows>([ds].[hr:Stamp:ok] / [ds].[mi:Day:ok])</rows>
        <cols>[ds].[tsc:Stamp:qk]</cols></table></worksheet></worksheets></workbook>");
    let attrs = &descend(&doc["root"], "Clock").unwrap()["attributes"];
    assert_eq!(attrs["rows"], json!(["hr:Stamp:ok", "mi:Day:ok"]));
    assert_eq!(attrs["columns"], json!(["tsc:Stamp:qk"]));
}

#[test]
fn saved_filters_dates_and_tabs_survive_the_import() {
    let doc = import(
        "<workbook>
          <datasources><datasource name='Orders'><date-options start-of-week='monday'/></datasource></datasources>
          <shared-views><shared-view name='Orders'>
            <filter class='categorical' column='[Orders].[yr:Order Date:ok]'><groupfilter function='member' member='2020'/></filter>
          </shared-view></shared-views>
          <worksheets>
            <worksheet name='Trend'><table>
              <view><datasource-dependencies datasource='Orders'><column name='[Order Date]' datatype='date' caption='Ordered'/></datasource-dependencies>
                <filter class='quantitative' column='[Orders].[none:Order Date:qk]'><min>#2020-01-01 00:00:00#</min><max>#2020-06-30#</max></filter>
                <filter class='quantitative' column='[Orders].[sum:Sales:qk]'><min>1</min><max>13</max></filter>
                <slices><column>[Orders].[yr:Order Date:ok]</column></slices></view>
              <rows>[Orders].[sum:Sales:qk]</rows><cols>[Orders].[twk:Order Date:qk]</cols></table></worksheet>
            <worksheet name='Unfiltered'><table><view/><rows>[Orders].[yr:Order Date:ok]</rows><cols/></table></worksheet>
          </worksheets>
          <windows><window class='worksheet' name='Unfiltered' hidden='true'/><window class='worksheet' name='Trend'/></windows>
        </workbook>",
    );
    let pages: Vec<_> = doc["root"]["children"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|node| node["origin_tag"] == "worksheet")
        .collect();
    assert_eq!(pages[0]["name"], "Unfiltered");
    assert_eq!(pages[0]["attributes"]["hidden_window"], true);
    assert_eq!(pages[0]["attributes"]["rows"], json!(["yr:Order Date:ok"]));
    assert_eq!(
        pages[1]["attributes"]["columns"],
        json!(["none:Order Date (week start):qk"])
    );
    let filters: Vec<_> = pages[1]["children"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|node| node["kind"] == "filter")
        .map(|node| &node["attributes"])
        .collect();
    assert_eq!(filters[0]["operator"], "between");
    assert_eq!(filters[0]["values"], json!(["2020-01-01", "2020-06-30"]));
    assert_eq!(filters[1]["filter_kind"], "aggregate");
    assert_eq!(filters[1]["operator"], "between");
    assert_eq!(filters[1]["values"], json!([1, 13]));
    assert!(filters[1]["manual_reason"].is_null());
    assert_eq!(filters[2]["values"], json!([2020]));
    let week = descend(&doc["root"], "[Order Date (week start)]").unwrap();
    assert_eq!(week["attributes"]["caption"], "Week of Ordered");
    assert_eq!(
        week["attributes"]["formula"],
        "DATETRUNC('week', [Order Date], 'monday')"
    );
    assert!(descend(&doc["root"], "[Order Date (year)]").is_some());
}

#[test]
fn aggregate_filters_say_which_values_they_keep() {
    let doc = import(
        "<workbook><worksheets><worksheet name='W'><table><view>
          <filter class='quantitative' column='[ds].[sum:Sales:qk]' included-values='in-range'><min>1000</min></filter>
          <filter class='quantitative' column='[ds].[sum:Sales:qk]' included-values='non-null'/>
          <filter class='quantitative' column='[ds].[sum:Sales:qk]' included-values='in-range-or-null'><min>1</min></filter>
          <filter class='quantitative' column='[ds].[sum:Sales:qk]' included-values='all'><min>1</min></filter>
          <filter class='categorical' column='[ds].[usr:Is Big:nk]'><groupfilter function='member' level='[usr:Is Big:nk]' member='true'/></filter>
          <filter class='categorical' column='[ds].[none:Region:nk]'><groupfilter function='member' level='[none:Region:nk]' member='&quot;East&quot;'/></filter>
        </view></table></worksheet></worksheets></workbook>",
    );
    let sheet = descend(&doc["root"], "W").unwrap();
    let filters: Vec<_> = sheet["children"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|node| node["kind"] == "filter")
        .map(|node| {
            let attrs = &node["attributes"];
            (
                attrs["operator"].clone(),
                attrs["values"].clone(),
                attrs["manual_reason"].is_string(),
            )
        })
        .collect();
    assert_eq!(
        filters,
        [
            (json!("gte"), json!([1000]), false),
            (json!("is_not_null"), json!([]), false),
            (Value::Null, Value::Null, true),
            (Value::Null, Value::Null, false),
            (json!("eq"), json!([true]), false),
            (json!("eq"), json!(["East"]), false),
        ]
    );
}

#[test]
fn range_filters_keep_the_empty_values_they_were_saved_with() {
    let filter = |column: &str, included: &str, bounds: &str| {
        format!(
            "<filter class='quantitative' column='[ds].[none:{column}:qk]' included-values='{included}'>{bounds}</filter>"
        )
    };
    let filters = [
        filter("Sales", "in-range-or-null", "<min>10</min><max>20.5</max>"),
        filter("Sales", "in-range-or-null", "<min>10</min><max>20.5</max>"),
        filter("Sales", "in-range-or-null", "<min>-5</min>"),
        filter("Day", "in-range-or-null", "<max>#2024-01-31#</max>"),
        filter("Region", "non-null", ""),
        filter("Sales", "null", ""),
        filter("Moment", "in-range-or-null", "<max>#2024-01-31#</max>"),
        filter("Code", "null", ""),
        filter("Sales", "all", "<min>1</min>"),
        filter("Sales", "in-range", "<min>1</min>"),
    ]
    .concat();
    let doc = import(&format!(
        "<workbook><datasources><datasource name='ds'>
          <column name='[Sales]' datatype='real' role='measure'/>
          <column name='[Day]' datatype='date' role='dimension'/>
          <column name='[Moment]' datatype='datetime' role='dimension'/>
          <column name='[Region]' caption='Area' datatype='string' role='dimension'/>
          <column name='[Code]' datatype='integer' role='measure' aggregation='CountD'/>
        </datasource></datasources><worksheets><worksheet name='W'><table><view>{filters}</view></table></worksheet></worksheets></workbook>"
    ));
    let sheet = descend(&doc["root"], "W").unwrap();
    let shown: Vec<_> = sheet["children"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|node| node["kind"] == "filter")
        .map(|node| {
            let attrs = &node["attributes"];
            (
                node["name"].as_str().unwrap().to_owned(),
                attrs["operator"].as_str().unwrap_or("").to_owned(),
                attrs["values"].clone(),
                attrs["manual_reason"].is_string(),
            )
        })
        .collect();
    let chosen = |name: &str| {
        (
            format!("[ds].[none:{name}:nk]"),
            "eq".to_owned(),
            json!([true]),
            false,
        )
    };
    let untouched = |name: &str, operator: &str, values: Value, has_notice: bool| {
        (
            format!("[ds].[none:{name}:qk]"),
            operator.to_owned(),
            values,
            has_notice,
        )
    };
    assert_eq!(
        shown,
        [
            chosen("Sales (range or empty)"),
            chosen("Sales (range or empty)"),
            chosen("Sales (range or empty 2)"),
            chosen("Day (range or empty)"),
            chosen("Region (not empty)"),
            chosen("Sales (empty)"),
            untouched("Moment", "", Value::Null, true),
            untouched("Code", "", Value::Null, true),
            untouched("Sales", "", Value::Null, false),
            untouched("Sales", "gte", json!([1]), false),
        ]
    );
    let formula = |name: &str| {
        descend(&doc["root"], name).unwrap()["attributes"]["formula"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    assert_eq!(
        formula("[Sales (range or empty)]"),
        "ISNULL([Sales]) OR ([Sales] >= 10 AND [Sales] <= 20.5)"
    );
    assert_eq!(
        formula("[Sales (range or empty 2)]"),
        "ISNULL([Sales]) OR [Sales] >= -5"
    );
    assert_eq!(
        formula("[Day (range or empty)]"),
        "ISNULL([Day]) OR (YEAR([Day]) * 10000 + MONTH([Day]) * 100 + DAY([Day])) <= 20240131"
    );
    assert_eq!(formula("[Region (not empty)]"), "NOT ISNULL([Region])");
    let caption = descend(&doc["root"], "[Region (not empty)]").unwrap();
    assert_eq!(caption["attributes"]["caption"], "Area (not empty)");
}

#[test]
fn sheets_say_when_they_show_every_row() {
    let shown = |value: &str| {
        let doc = import(&format!(
            "<workbook><worksheets><worksheet name='W'><table><view><aggregation value='{value}'/></view></table></worksheet></worksheets></workbook>"
        ));
        descend(&doc["root"], "W").unwrap()["attributes"]["disaggregated"].clone()
    };
    assert_eq!(shown("false"), json!(true));
    assert_eq!(shown("true"), Value::Null);
}

#[test]
fn sheets_list_the_measures_they_can_show_together() {
    let listed = |shelf: &str| {
        let doc = import(&format!(
            "<workbook><worksheets><worksheet name='W'><table><view><datasource-dependencies datasource='ds'>
              <column-instance column='[Region]' derivation='None' name='[none:Region:nk]' pivot='key' type='nominal'/>
              <column-instance column='[Sales]' derivation='Sum' name='[sum:Sales:qk]' pivot='key' type='quantitative'/>
              <column-instance column='[Sales]' derivation='Avg' name='[avg:Sales:qk]' pivot='key' type='quantitative'/>
            </datasource-dependencies></view><cols>{shelf}</cols></table></worksheet></worksheets></workbook>"
        ));
        descend(&doc["root"], "W").unwrap()["attributes"]["measure_values"].clone()
    };
    assert_eq!(
        listed("[ds].[Multiple Values]"),
        json!(["[ds].[sum:Sales:qk]", "[ds].[avg:Sales:qk]"])
    );
    assert_eq!(listed("[ds].[:Measure Names]"), Value::Null);
}

#[test]
fn dashboard_buttons_name_the_sheet_they_open() {
    let doc = import(
        "<workbook><dashboards><dashboard name='Main'><zones>
          <zone id='1' name='1' type='dashboard-object'><button action='tabdoc:goto-sheet window-id=&quot;{0A-b}&quot;'><button-visual-state><tooltip-text>Jump</tooltip-text></button-visual-state></button></zone>
          <zone id='2' name='2' type-v2='dashboard-object'><button action='tabdoc:goto-sheet window-id=&quot;{0A-B}&quot;' button-type='text'><button-visual-state><tooltip-text>Jump</tooltip-text><caption>Details</caption></button-visual-state></button></zone>
          <zone id='3' name='3' type='dashboard-object'><button action='tabdoc:goto-sheet window-id=&quot;{0C}&quot;'><button-visual-state/></button></zone>
          <zone id='4' name='4' type='dashboard-object'><button action=''><toggle-action>tabdoc:toggle-button-click-action window-id=&quot;{0A-B}&quot; zone-id=&quot;1&quot;</toggle-action><button-visual-state/><button-visual-state/></button></zone>
        </zones></dashboard></dashboards>
        <actions><nav-action caption='Go' name='[A1]'><activation type='on-select'/><source dashboard='Main' type='sheet'/><params><param name='target' value='{0A-B}'/></params></nav-action></actions>
        <windows><window class='dashboard' name='Detail'><simple-id uuid='{0A-B}'/></window></windows></workbook>",
    );
    let button = |id: &str| descend(&doc["root"], id).unwrap()["attributes"]["button"].clone();
    assert_eq!(
        button("1"),
        json!({"opens_sheet": true, "sheet": "Detail", "label": "Jump"})
    );
    assert_eq!(button("2")["label"], "Details");
    assert_eq!(
        button("3"),
        json!({"opens_sheet": true, "sheet": null, "label": null})
    );
    assert_eq!(button("4")["opens_sheet"], false);
    assert_eq!(
        descend(&doc["root"], "[A1]").unwrap()["attributes"]["navigation_targets"],
        json!(["Detail"])
    );
}

#[test]
fn auto_clear_is_optional() {
    for (attribute, expected) in [
        ("", None),
        ("auto-clear='true'", Some(true)),
        ("auto-clear='false'", Some(false)),
    ] {
        let doc = import(&format!(
            "<workbook><actions><action name='[A1]'><activation type='on-select' {attribute}/></action></actions></workbook>"
        ));
        let attrs = &doc["root"]["children"][0]["attributes"];
        assert_eq!(attrs.get("auto_clear"), expected.map(Value::Bool).as_ref());
    }
}

#[test]
fn every_dashboard_action_is_imported_with_its_options() {
    let doc = import(
        "<workbook><actions>
          <action caption='Open' name='[A1]'><activation type='explicitly'/><source dashboard='D' type='sheet'><exclude-sheet name='Map'/></source><link expression='https://example.com/&lt;[City]&gt;' url-escape='true'/></action>
          <edit-parameter-action caption='Pick' name='[A2]'><activation type='on-select'/><source dashboard='D' type='sheet' worksheet='W'/><agg-type type='attr'/><_.fcp.ParameterActionClearSelection.true...clear-option type='do-nothing' value='i:1'/><params><param name='source-field' value='[ds].[none:City:nk]'/><param name='target-parameter' value='[Parameters].[P1]'/></params></edit-parameter-action>
          <edit-group-action caption='Mark' name='[A3]'><activation type='on-select'/><source dashboard='D' type='sheet' worksheet='W'/><_.fcp.GroupActionAddRemove.true...add-or-remove-marks value='assign'/><params><param name='selection-clear-set-option' value='exclude-all'/><param name='target-group' value='[ds].[Cities]'/></params></edit-group-action>
          <nav-action caption='Go' name='[A4]'><activation type='on-select'/><source dashboard='D' type='sheet' worksheet='W'/><params><param name='target' value='Detail'/></params></nav-action>
        </actions></workbook>",
    );
    let actions: Vec<_> = doc["root"]["children"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|node| node["origin_tag"] == "action")
        .map(|node| &node["attributes"])
        .collect();
    assert_eq!(actions.len(), 4);
    assert_eq!(actions[0]["source_excluded"], json!(["Map"]));
    assert_eq!(actions[0]["url_escape"], true);
    assert_eq!(actions[1]["action_kind"], "parameter");
    assert_eq!(actions[1]["param_target_parameter"], "[Parameters].[P1]");
    assert_eq!(actions[1]["clear_option"], "do-nothing");
    assert_eq!(actions[1]["aggregation"], "attr");
    assert_eq!(actions[2]["action_kind"], "set");
    assert_eq!(actions[2]["set_mode"], "assign");
    assert_eq!(
        actions[2]["param_selection_clear_set_option"],
        "exclude-all"
    );
    assert_eq!(actions[3]["navigation_targets"], json!(["Detail"]));
    assert!(doc["root"]["attributes"]["unrecognized_elements"].is_null());
}

#[test]
fn story_points_keep_their_order_caption_and_sheet() {
    let doc = import(
        "<workbook><dashboards><dashboard name='Story' type='storyboard'><zones><zone id='5' type-v2='flipboard'><flipboard active-id='1'><story-points>
          <story-point caption=' First ' captured-sheet='D' id='7'><capturedDeltas><worksheet name='W'><selection-collection/></worksheet></capturedDeltas></story-point>
          <story-point caption='Second' captured-sheet='W' id='2'><capturedDeltas><datasource name='Parameters'><column name='[P1]' value='5'/></datasource></capturedDeltas></story-point>
        </story-points></flipboard></zone></zones></dashboard></dashboards></workbook>",
    );
    assert_eq!(
        descend(&doc["root"], "5").unwrap()["attributes"]["story_points"],
        json!([
            {"id": "7", "caption": "First", "sheet": "D", "has_changes": false},
            {"id": "2", "caption": "Second", "sheet": "W", "has_changes": true},
        ])
    );
}

#[test]
fn worksheets_report_the_detail_that_no_channel_carries() {
    let sheet = |panes: &str| {
        let doc = import(&format!(
            "<workbook><worksheets><worksheet name='W'><table><panes>{panes}</panes></table></worksheet></worksheets></workbook>"
        ));
        descend(&doc["root"], "W").unwrap()["attributes"].clone()
    };
    let plain = sheet(
        "<pane><encodings><color column='[ds].[none:Region:nk]'/></encodings></pane><pane><encodings><color column='[ds].[none:Region:nk]'/></encodings></pane>",
    );
    assert!(plain["unread_pills"].is_null() && plain["mixed_detail"].is_null());
    let hidden = sheet(
        "<pane><encodings><tooltip column='[ds].[none:City:nk]'/><text column='[ds].[sum:Sales:qk]'/></encodings></pane>",
    );
    assert_eq!(hidden["unread_pills"], json!(["none:City:nk"]));
    let mixed =
        sheet("<pane/><pane><encodings><lod column='[ds].[none:City:nk]'/></encodings></pane>");
    assert_eq!(mixed["mixed_detail"], true);
}

#[test]
fn worksheets_keep_the_number_formats_of_their_marks() {
    let doc = import(
        "<workbook><worksheets><worksheet name='Bars'><table><style>
          <style-rule element='axis'><format attr='text-format' field='[ds].[sum:Sales:qk]' value='n0' /></style-rule>
          <style-rule element='cell'><format attr='height' field='[ds].[none:Area:nk]' value='33' />
            <format attr='text-format' field='[ds].[sum:Sales:qk]' value='p0.0%' /></style-rule>
        </style></table></worksheet></worksheets></workbook>",
    );
    assert_eq!(
        descend(&doc["root"], "Bars").unwrap()["attributes"]["formats"],
        json!([{"field": "[ds].[sum:Sales:qk]", "format": "p0.0%"}])
    );
}

#[test]
fn parameters_keep_the_values_they_allow() {
    let doc = import(
        "<workbook><datasources><datasource name='Parameters'>
        <column caption='Metric' datatype='integer' name='[P1]' param-domain-type='list' value='1'>
          <calculation class='tableau' formula='1' />
          <members><member alias='Sales' value='1' /><member value='2' /></members></column>
        <column caption='Top' datatype='integer' name='[P2]' param-domain-type='range' value='5'>
          <calculation class='tableau' formula='5' /><range granularity='5' max='20' min='5' /></column>
        </datasource></datasources></workbook>",
    );
    let attributes = |name| descend(&doc["root"], name).unwrap()["attributes"].clone();
    assert_eq!(
        attributes("[P1]")["options"],
        json!([{"value": "1", "label": "Sales"}, {"value": "2", "label": ""}])
    );
    assert_eq!(
        attributes("[P2]")["range"],
        json!({"min": "5", "max": "20", "step": "5"})
    );
}

#[test]
fn versioned_zone_attributes_and_texts_are_read() {
    let doc = import(
        "<workbook><dashboards><dashboard name='Main'><size maxwidth='1400' maxheight='800'/><zones>
          <zone id='1' _.fcp.SetMembershipControl.false...type='text' _.fcp.SetMembershipControl.true...type-v2='text'>
            <formatted-text><run>First\u{fffc}</run><run>\u{c6}&#10;</run><run>Second</run></formatted-text></zone>
        </zones></dashboard></dashboards></workbook>",
    );
    let dashboard = descend(&doc["root"], "Main").unwrap();
    assert_eq!(
        dashboard["attributes"]["size"],
        json!({"width": "1400", "height": "800"})
    );
    let zone = &dashboard["children"][1]["attributes"];
    assert_eq!(zone["type-v2"], "text");
    assert_eq!(zone["text_content"], "First\nSecond");
}

#[test]
fn quick_filter_cards_keep_the_mode_they_were_shown_in() {
    let doc = import(
        "<workbook><dashboards><dashboard name='Main'><zones>
          <zone id='1' type-v2='filter' mode='dropdown' param='[ds].[none:Region:nk]' x='10' y='20' w='300' h='40'/>
          <zone id='2' type='filter' mode='Radiolist' param='[ds].[yr:Order Date:ok]'/>
          <zone id='3' type-v2='filter' param='[ds].[none:Department:nk]'/>
          <zone id='4' type-v2='paramctrl' mode='slider' param='[Parameters].[Target]'/>
          <zone id='5' type-v2='text' mode='dropdown'><formatted-text><run>Note</run></formatted-text></zone>
        </zones></dashboard></dashboards></workbook>",
    );
    let dashboard = descend(&doc["root"], "Main").unwrap();
    let controls = dashboard["attributes"]["controls"].as_array().unwrap();
    assert_eq!(controls.len(), 4);
    let bare = json!({"x": 0.0, "y": 0.0, "width": 0.0, "height": 0.0, "z_index": 0, "layout_mode": "tiled"});
    assert_eq!(
        controls[0],
        json!({
            "field": "none:Region:nk",
            "title": "none:Region:nk",
            "type": "filter",
            "layout": {"x": 10.0, "y": 20.0, "width": 300.0, "height": 40.0, "z_index": 0, "layout_mode": "tiled"},
            "datasource": "ds",
            "mode": "dropdown",
        })
    );
    assert_eq!(controls[1]["field"], "none:Order Date (year):ok");
    assert_eq!(controls[1]["mode"], "radiolist");
    assert_eq!(
        controls[2],
        json!({"field": "none:Department:nk", "title": "none:Department:nk", "type": "filter", "layout": bare, "datasource": "ds"})
    );
    assert_eq!(
        controls[3],
        json!({"parameter": "Target", "title": "Target", "type": "paramctrl", "layout": bare, "mode": "slider"})
    );
}

#[test]
fn blended_sheets_keep_the_owner_of_every_pill_and_their_links() {
    let doc = import(
        "<workbook><datasources><datasource name='Sales'>
            <column name='[Order Date]' datatype='date' role='dimension' type='ordinal'/></datasource>
          <datasource name='Targets'>
            <column name='[Order Date]' datatype='date' role='dimension' type='ordinal'/></datasource></datasources>
        <datasource-relationships><datasource-relationship source='Sales' target='Targets'><column-mapping>
          <map key='[Sales].[none:Region:nk]' value='[Targets].[none:Zone:nk]'/>
          <map key='[Sales].[tmn:Order Date:ok]' value='[Targets].[tmn:Order Date:ok]'/>
        </column-mapping></datasource-relationship></datasource-relationships>
        <worksheets>
          <worksheet name='Blended'><table><view><datasources><datasource name='Sales'/><datasource name='Targets'/></datasources>
            <datasource-dependencies datasource='Targets'>
              <column-instance column='[Zone]' derivation='None' name='[none:Zone:nk]' type='nominal'/>
              <column-instance column='[Amount]' derivation='Sum' name='[sum:Amount:qk]' type='quantitative'/>
            </datasource-dependencies><datasource-dependencies datasource='Sales'/></view>
            <panes><pane><mark class='Text'/><encodings><text column='[Targets].[sum:Amount:qk]'/></encodings></pane></panes>
            <rows>[Sales].[none:Region:nk]</rows><cols>[Sales].[sum:Amount:qk]</cols></table></worksheet>
          <worksheet name='Single'><table><view><datasource-dependencies datasource='Sales'/></view>
            <rows>[Sales].[none:Region:nk]</rows></table></worksheet>
        </worksheets></workbook>",
    );
    let sheet = |name: &str| descend(&doc["root"], name).unwrap()["attributes"].clone();
    let blended = sheet("Blended");
    assert_eq!(blended["rows"], json!(["none:Region:nk"]));
    assert_eq!(blended["columns"], json!(["sum:Amount:qk"]));
    assert_eq!(
        blended["encodings"]["text"],
        json!(["[Targets].[sum:Amount:qk]"])
    );
    assert_eq!(
        blended["blend"],
        json!({"primary":"Sales","unplaced":["[Targets].[none:Zone:nk]"]})
    );
    assert!(sheet("Single").get("blend").is_none());
    let links = &doc["root"]["attributes"]["blend_links"];
    assert_eq!(links[0]["source"], "Sales");
    assert_eq!(links[0]["target"], "Targets");
    assert_eq!(
        links[0]["fields"],
        json!([
            ["[Sales].[none:Region:nk]", "[Targets].[none:Zone:nk]"],
            [
                "[Sales].[none:Order Date (month start):ok]",
                "[Targets].[none:Order Date (month start):ok]"
            ]
        ])
    );
    let targets = descend(&doc["root"], "Targets").unwrap();
    assert!(descend(targets, "[Order Date (month start)]").is_some());
    assert!(
        doc["root"]["attributes"]
            .get("unrecognized_elements")
            .is_none()
    );
}

const LISTED: &str = "<workbook><datasources><datasource name='Sales'>
            <column name='[Region]' datatype='string' role='dimension' type='nominal'><aliases><alias key='&quot;Intensive&quot;' value='ICU'/><alias key='%null%' value='None'/></aliases></column></datasource>
          <datasource name='Targets'><connection><metadata-records>
            <metadata-record class='column'><local-name>[Region]</local-name><local-type>string</local-type></metadata-record>
            <metadata-record class='column'><local-name>[Zone]</local-name><local-type>integer</local-type></metadata-record>
            <metadata-record class='column'><local-name>[Zone Code]</local-name><local-type>string</local-type></metadata-record><metadata-record class='column'><local-name>[Amount]</local-name><local-type>integer</local-type></metadata-record>
          </metadata-records></connection><column name='[Zone Code]' caption='Code' datatype='string' role='dimension' type='nominal'/></datasource></datasources>
        <datasource-relationships><datasource-relationship source='Sales' target='Targets'><column-mapping>
          <map key='[Sales].[none:Area:nk]' value='[Targets].[none:Zone:nk]'/><map key='[Sales].[none:Area Code:nk]' value='[Targets].[none:Zone Code:nk]'/>
        </column-mapping></datasource-relationship></datasource-relationships>
        <worksheets><worksheet name='Blended'><table><view><datasources><datasource name='Sales'/><datasource name='Targets'/></datasources>
            <datasource-dependencies datasource='Targets'><column-instance column='[Amount]' derivation='Sum' name='[sum:Amount:qk]' type='quantitative'/></datasource-dependencies>
            <datasource-dependencies datasource='Sales'/>
            <filter class='categorical' column='[Sales].[my:Order Date:ok]'><groupfilter function='member' member='201612'/></filter>
            <filter class='categorical' column='[Sales].[mdy:Order Date:ok]'><groupfilter function='member' member='20161205'/></filter>
            <filter class='categorical' column='[Sales].[yr:Order Date:ok]'><groupfilter function='member' member='2016'/></filter></view>
            <rows>[Sales].[none:Region:nk]</rows><cols>[Targets].[sum:Amount:qk]</cols></table></worksheet></worksheets></workbook>";

#[test]
fn blended_sources_keep_their_aliases_and_the_link_columns_they_only_list() {
    let doc = import(LISTED);
    let region = descend(descend(&doc["root"], "Sales").unwrap(), "[Region]").unwrap();
    assert_eq!(
        region["attributes"]["aliases"],
        json!([["Intensive", "ICU"]])
    );
    let targets = descend(&doc["root"], "Targets").unwrap();
    for (name, datatype) in [("[Region]", "string"), ("[Zone]", "integer")] {
        let column = descend(targets, name).unwrap();
        assert_eq!(column["attributes"]["datatype"], datatype);
        assert_eq!(column["attributes"]["role"], "dimension");
    }
    assert!(descend(targets, "[Amount]").is_none());
    let declared = targets["children"].as_array().unwrap().iter();
    assert_eq!(declared.filter(|c| c["name"] == "[Zone Code]").count(), 1);
}

#[test]
fn month_and_day_members_become_dates() {
    let doc = import(LISTED);
    let sheet = descend(&doc["root"], "Blended").unwrap();
    let values: Vec<_> = sheet["children"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|node| node["kind"] == "filter")
        .map(|node| node["attributes"]["values"].clone())
        .collect();
    assert_eq!(
        values,
        [json!(["2016-12-01"]), json!(["2016-12-05"]), json!([2016])]
    );
}

fn sheet_attributes(table: &str) -> Value {
    let doc = import(&format!(
        "<workbook><worksheets><worksheet name='W'><table>{table}</table></worksheet></worksheets></workbook>"
    ));
    doc["root"]["children"][0]["attributes"].clone()
}

#[test]
fn sheets_keep_the_order_set_by_hand() {
    let sorted = |buckets: &str| {
        let sheet = sheet_attributes(&format!(
            "<view><manual-sort column='[ds].[none:Risk:nk]' direction='ASC'><dictionary>{buckets}</dictionary></manual-sort></view>"
        ));
        sheet["sorts"][0]["values"].clone()
    };
    assert_eq!(
        sorted("<bucket>&quot;Low&quot;</bucket><bucket>%null%</bucket>"),
        json!(["\"Low\"", "%null%"])
    );
    assert_eq!(sorted(&"<bucket>1</bucket>".repeat(41)), json!([]));
}

#[test]
fn sheet_titles_drop_run_markers_and_name_their_sheet_and_page() {
    let doc = import(
        "<workbook><worksheets><worksheet name='Trend'><layout-options><title><formatted-text>
        <run>&lt;</run>
        <run>Sheet Name</run>
        <run>&gt;, &lt;Page Name&gt;</run>
        <run>\u{c6}&#10;</run><run>\u{c6} </run><run>\u{c6}r\u{f8}</run></formatted-text></title></layout-options>
        <table><view/><pages><column>[ds].[yr:Day:ok]</column></pages></table></worksheet></worksheets></workbook>",
    );
    assert_eq!(
        doc["root"]["children"][0]["attributes"]["title"],
        "Trend, [ds].[yr:Day:ok]\n \u{c6}r\u{f8}"
    );
    assert_eq!(
        doc["root"]["children"][0]["attributes"]["encodings"],
        json!({"pages": ["yr:Day:ok"]})
    );
}

#[test]
fn worksheets_keep_their_reference_lines() {
    let line = |attributes: &str, value: &str| {
        format!(
            "<reference-line axis-column='[ds].[sum:Sales:qk]' {attributes} value-column='{value}'/>"
        )
    };
    let sales = "[ds].[sum:Sales:qk]";
    let band = "<reference-line axis-column='[ds].[sum:Sales:qk]' formula='average' scope='per-cell' value-column='[ds].[sum:Goal:qk]'><reference-line-value/></reference-line>";
    let sheet = sheet_attributes(&format!(
        "<style><style-rule element='refline'><format attr='stroke-color' value='#112233'/><format attr='line-pattern-only' id='a' value='dotted'/>\
         <format attr='line-visibility' id='b' value='off'/><format attr='stroke-color' id='c' value='#00000000'/></style-rule></style>\
         <panes><pane>{}{}{}{}{}{}{band}</pane></panes>",
        line(
            "formula='average' id='a' label='Avg: &lt;Value&gt;' label-type='custom' scope='per-table'",
            sales
        ),
        line(
            "formula='constant' id='b' label-type='automatic' paired-id='c' scope='per-pane' value='975.0'",
            sales
        ),
        line(
            "formula='constant' id='c' label-type='none' scope='per-pane' value='#2016-12-15#'",
            sales
        ),
        line(
            "formula='median' label-type='automatic' scope='per-cell'",
            "[Parameters].[Parameter 1]"
        ),
        line(
            "formula='total' label-type='value' scope='per-table'",
            "[ds].[sum:Goal:qk]"
        ),
        line(
            "boxplot-whisker-type='standard' formula='quantiles' scope='per-cell'",
            sales
        ),
    ));
    let sales = "sum:Sales:qk";
    let color = "#112233";
    assert_eq!(
        sheet["reference_lines"],
        json!([
            {"axis": sales, "value": sales, "formula": "average", "scope": "table", "label": "Avg: <Value>", "color": color, "style": "dotted"},
            {"axis": sales, "value": sales, "formula": "constant", "constant": 975.0, "scope": "pane", "label": "<Value>", "color": color, "hidden": true, "paired": true},
            {"axis": sales, "value": sales, "formula": "constant", "constant": "#2016-12-15#", "scope": "pane", "hidden": true},
            {"axis": sales, "parameter": "[Parameter 1]", "formula": "median", "scope": "cell", "label": "<Computation>", "color": color},
            {"axis": sales, "value": "sum:Goal:qk", "formula": "total", "scope": "table", "label": "<Value>", "color": color},
            {"axis": sales, "value": sales, "scope": "cell", "band": true, "boxplot": true, "color": color},
            {"axis": sales, "value": "sum:Goal:qk", "scope": "cell", "band": true, "color": color},
        ])
    );
    assert_eq!(sheet["panes"]["layers"][0]["target"], "sum:Goal:qk");
    let lined = sheet_attributes(&format!(
        "<panes><pane>{}</pane></panes>",
        line("formula='average' scope='per-table'", "[ds].[sum:Goal:qk]")
    ));
    assert!(lined.get("panes").is_none());
    let many = "<reference-line formula='average'/>".repeat(70);
    let many = sheet_attributes(&format!("<panes><pane>{many}</pane></panes>"));
    let kept = many["reference_lines"].as_array().unwrap();
    assert_eq!((kept.len(), &kept[64]), (65, &json!({})));
}

#[test]
fn worksheets_keep_how_their_marks_are_layered() {
    let layered = sheet_attributes(
        "<style><style-rule element='axis'><encoding attr='space' fold='true' scope='rows'/></style-rule></style>\
         <panes><pane y-axis-name='[ds].[sum:Sales:qk]'><view><breakdown value='off'/></view><mark class='Bar'/>\
         <encodings><color column='[ds].[none:Region:nk]'/></encodings>\
         <reference-line axis-column='[ds].[sum:Sales:qk]' value-column='[ds].[sum:Goal:qk]'/></pane>\
         <pane y-axis-name='[ds].[sum:Cost:qk]'><mark class='Circle'/>\
         <reference-line axis-column='[ds].[sum:Cost:qk]' boxplot-whisker-type='standard' value-column='[ds].[sum:Cost:qk]'/></pane></panes>",
    );
    assert_eq!(
        layered["panes"],
        json!({
            "layers": [
                {"mark": "Bar", "axis": "sum:Sales:qk", "encodings": {"color": ["none:Region:nk"]}, "apart": true, "target": "sum:Goal:qk"},
                {"mark": "Circle", "axis": "sum:Cost:qk", "boxplot": true},
            ],
            "dual": true,
        })
    );
    let synchronized = sheet_attributes(
        "<style><style-rule element='axis'><encoding attr='space' fold='true' scope='rows' synchronized='true'/></style-rule></style>\
         <panes><pane/></panes>",
    );
    assert_eq!(
        synchronized["panes"],
        json!({"dual": true, "synchronized": true})
    );
    let plain = sheet_attributes("<panes><pane><mark class='Bar'/></pane></panes>");
    assert!(plain.get("panes").is_none());
    let shares = sheet_attributes(
        "<view><datasource-dependencies datasource='ds'><column-instance column='[Sales]' name='[pcto:sum:Sales:qk]'>\
         <table-calc ordering-field='[ds].[Region]' ordering-type='Field' type='PctTotal'/></column-instance></datasource-dependencies></view>",
    );
    let binned = sheet_attributes(
        "<view><datasource-dependencies datasource='ds'><column name='[Sales (bin)]'><calculation class='bin' formula='[Sales]'/></column>\
         <column name='[Sales]'/></datasource-dependencies></view>",
    );
    assert_eq!(binned["panes"], json!({"bins": ["Sales (bin)"]}));
    assert_eq!(
        shares["panes"],
        json!({"shares": [{"pill": "pcto:sum:Sales:qk", "field": "Region"}]})
    );
}

#[test]
fn layer_summaries_stay_small_and_name_viz_extensions() {
    let many = sheet_attributes(&format!("<panes>{}</panes>", "<pane/>".repeat(65)));
    assert!(many.get("panes").is_none());
    let long = sheet_attributes(&format!(
        "<panes><pane y-axis-name='[ds].[{}]'/><pane/></panes>",
        "a".repeat(1025)
    ));
    assert_eq!(
        long["panes"],
        json!({"layers": [{"mark": "automatic"}, {"mark": "automatic"}]})
    );
    let flow = sheet_attributes(
        "<panes><pane><_.fcp.VizExtensions.true...add-in add-in-id='com.example.sankey'/></pane></panes>",
    );
    assert_eq!(
        flow["panes"]["layers"][0]["extension"],
        "com.example.sankey"
    );
    let pie = sheet_attributes(
        "<panes><pane><encodings><wedge-size column='[ds].[sum:Sales:qk]'/></encodings></pane></panes>",
    );
    assert_eq!(pie["encodings"]["wedge-size"], json!(["sum:Sales:qk"]));
}

#[test]
fn filters_on_several_fields_keep_every_field_and_empty_members() {
    let doc = import(
        r#"<workbook><worksheets><worksheet name='Pair'><table><view><filter class='categorical' column='[ds].[Action (City,Month)]'><groupfilter function='reorder-dimensionality'><groupfilter function='crossjoin'><groupfilter function='member' level='[City]' member='&quot;Bedford&quot;'/><groupfilter function='union'><groupfilter function='member' level='[tmn:Day:ok]' member='#2020-01-01#'/><groupfilter function='member' level='[tmn:Day:ok]' member='#2020-02-01#'/></groupfilter></groupfilter></groupfilter></filter></view></table></worksheet><worksheet name='Tuples'><table><view><filter class='categorical' column='[ds].[Action (City,State)]'><groupfilter function='union'><groupfilter function='crossjoin'><groupfilter function='member' level='[City]' member='&quot;A&quot;'/><groupfilter function='member' level='[State]' member='&quot;B&quot;'/></groupfilter><groupfilter function='crossjoin'><groupfilter function='member' level='[City]' member='&quot;C&quot;'/><groupfilter function='member' level='[State]' member='&quot;D&quot;'/></groupfilter></groupfilter></filter></view></table></worksheet><worksheet name='All'><table><view><filter class='categorical' column='[ds].[Action (City,State)]'><groupfilter function='crossjoin'><groupfilter function='level-members' level='[City]'/><groupfilter function='level-members' level='[State]'/></groupfilter></filter></view></table></worksheet><worksheet name='Empty'><table><view><filter class='categorical' column='[ds].[Year]'><groupfilter function='except'><groupfilter function='level-members' level='[Year]'/><groupfilter function='member' level='[Year]' member='%null%'/></groupfilter></filter><filter class='categorical' column='[ds].[Name]'><groupfilter function='union'><groupfilter function='member' level='[Name]' member='&quot;A&quot;'/><groupfilter function='member' level='[Name]' member='%null%'/></groupfilter></filter></view></table></worksheet></worksheets></workbook>"#,
    );
    let read = |sheet: &str| -> Value {
        descend(&doc["root"], sheet).unwrap()["children"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|node| node["kind"] == "filter")
            .map(|node| {
                let attrs = &node["attributes"];
                json!([
                    node["name"],
                    attrs["operator"],
                    attrs["values"],
                    attrs["manual_reason"]
                ])
            })
            .collect()
    };
    assert_eq!(
        read("Pair"),
        json!([
            ["[ds].[City]", "eq", ["Bedford"], null],
            [
                "[ds].[none:Day (month start):ok]",
                "in",
                ["2020-01-01", "2020-02-01"],
                null
            ]
        ])
    );
    assert_eq!(
        read("Tuples"),
        json!([[
            "[ds].[Action (City,State)]",
            null,
            null,
            "filters that combine the members of several fields in other ways than all of them are not applied"
        ]])
    );
    assert_eq!(
        read("All"),
        json!([["[ds].[Action (City,State)]", null, null, null]])
    );
    assert_eq!(
        read("Empty"),
        json!([
            ["[ds].[Year]", "ne", [null], null],
            ["[ds].[Name]", "in", ["A", null], null]
        ])
    );
}

fn formulas(doc: &Value) -> Value {
    descend(&doc["root"], "ds").unwrap()["children"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|node| node["kind"] == "calculation")
        .map(|node| {
            let attrs = &node["attributes"];
            json!([node["name"], attrs["caption"], attrs["formula"]])
        })
        .collect()
}

const SHARES: &str = r#"<workbook><datasources><datasource name='ds' caption='Orders'><column name='[Sales]' caption='Revenue' datatype='real' role='measure' type='quantitative'/><column name='[Region]' datatype='string' role='dimension' type='nominal'/><column name='[Kind]' datatype='string' role='dimension' type='nominal'/><column caption='Orders' datatype='table' name='[__tableau_internal_object_id__].[Orders_1]' role='measure' type='quantitative'/></datasource></datasources><worksheets><worksheet name='Share'><table><view><datasources><datasource name='ds'/></datasources><datasource-dependencies datasource='ds'><column-instance column='[Region]' derivation='None' name='[none:Region:nk]' pivot='key' type='nominal'/><column-instance column='[Sales]' derivation='Sum' name='[pcto:sum:Sales:qk]' pivot='key' type='quantitative'><table-calc ordering-type='Columns' type='PctTotal'/></column-instance></datasource-dependencies></view><rows>[ds].[none:Region:nk]</rows><cols>[ds].[pcto:sum:Sales:qk]</cols></table></worksheet><worksheet name='Split'><table><view><datasources><datasource name='ds'/></datasources><datasource-dependencies datasource='ds'><column-instance column='[Sales]' derivation='Sum' name='[pcto:sum:Sales:qk]' pivot='key' type='quantitative'><table-calc ordering-type='Columns' type='PctTotal'/></column-instance></datasource-dependencies></view><panes><pane><encodings><color column='[ds].[none:Kind:nk]'/></encodings></pane></panes><rows>[ds].[none:Region:nk]</rows><cols>[ds].[pcto:sum:Sales:qk]</cols></table></worksheet><worksheet name='Count'><table><view><datasources><datasource name='ds'/></datasources></view><rows>[ds].[none:Region:nk]</rows><cols>[ds].[__tableau_internal_object_id__].[cnt:Orders_1:qk]</cols></table></worksheet></worksheets></workbook>"#;

#[test]
fn percents_of_the_total_and_row_counts_become_measures() {
    let doc = import(SHARES);
    assert_eq!(
        formulas(&doc),
        json!([
            ["[Orders_1]", "Count of Orders", "1"],
            [
                "[Sales (sum share over Region)]",
                "% of Total Revenue",
                "SUM([Sales]) / {EXCLUDE [Region] : SUM([Sales])}"
            ],
            [
                "[Sales (sum % of total along Region every Kind)]",
                "% of Total Revenue",
                "{ALONG [Region] EVERY [Kind] : SUM([Sales]) / TOTAL(SUM([Sales]))\n}"
            ]
        ])
    );
    let sheet = |name: &str| descend(&doc["root"], name).unwrap()["attributes"].clone();
    assert_eq!(
        sheet("Share")["panes"]["totals"],
        json!([{"pill": "pcto:sum:Sales:qk", "measure": "Sales (sum share over Region)"}])
    );
    assert_eq!(
        sheet("Split")["panes"],
        json!({"along": [{"pill": "pcto:sum:Sales:qk", "measure": "Sales (sum % of total along Region every Kind)"}]})
    );
    assert_eq!(sheet("Count")["columns"], json!(["usr:Orders_1:qk"]));
    let filter = "<filter class='quantitative' column='[ds].[pcto:sum:Sales:qk]' included-values='in-range'><min>0.1</min></filter></view><rows>[ds].[none:Region:nk]</rows><cols>[ds].[pcto:sum:Sales:qk]</cols>";
    let plain = "</view><rows>[ds].[none:Region:nk]</rows><cols>[ds].[pcto:sum:Sales:qk]</cols>";
    let doc = import(&SHARES.replacen(plain, filter, 1));
    let panes = &descend(&doc["root"], "Share").unwrap()["attributes"]["panes"];
    assert_eq!(
        panes["totals"][0]["measure"],
        "Sales (sum share over Region)"
    );
    assert_eq!(
        panes["along"],
        json!([{"pill": "pcto:sum:Sales:qk", "measure": "Sales (sum % of total along Region)"}])
    );
}

fn table_book(shelves: [&str; 3], instances: &str, more: &str) -> Value {
    let [rows, columns, marks] = shelves;
    import(&format!(
        r#"<workbook><datasources><datasource name='ds'><column name='[Sales]' caption='Revenue' datatype='real' role='measure' type='quantitative'/><column name='[Region]' datatype='string' role='dimension' type='nominal'/><column name='[Kind]' datatype='string' role='dimension' type='nominal'/><column name='[Day]' caption='Order Date' datatype='date' role='dimension' type='ordinal'/><column name='[Calc]' caption='Named' datatype='real' role='measure' type='quantitative'><calculation class='tableau' formula='SUM([Sales])'/></column></datasource></datasources><worksheets><worksheet name='Table'><table><view><datasources><datasource name='ds'/></datasources><datasource-dependencies datasource='ds'>{instances}</datasource-dependencies></view>{more}<panes><pane><encodings>{marks}</encodings></pane></panes><rows>{rows}</rows><cols>{columns}</cols></table></worksheet></worksheets></workbook>"#
    ))
}

fn instance(pill: &str, calculation: &str) -> String {
    format!(
        "<column-instance column='[Sales]' derivation='Sum' name='[{pill}]' pivot='key' type='quantitative'>{calculation}</column-instance>"
    )
}

fn along_of(doc: &Value) -> Value {
    descend(&doc["root"], "Table").unwrap()["attributes"]["panes"]["along"].clone()
}

const RUNNING: &str = "cum:sum:Sales:qk:3";
const SHOWN: &str = "<text column='[ds].[cum:sum:Sales:qk:3]'/>";

#[test]
fn lines_address_existing_quarters_unless_the_domain_is_filled() {
    let shelves = ["[ds].[none:Region:nk]", "[ds].[tqr:Day:qk]", SHOWN];
    let calc = instance(
        RUNNING,
        "<table-calc aggregation='Sum' type='CumTotal' ordering-type='Rows'/>",
    );
    let doc = table_book(shelves, &calc, "");
    assert_eq!(
        formulas(&doc).as_array().unwrap().last().unwrap()[2],
        "{ALONG [Day (quarter start)] : RUNNING_SUM(SUM([Sales]))\n}"
    );
    let filled = "<show-full-range><column>[ds].[Day]</column></show-full-range>";
    assert_eq!(
        along_of(&table_book(shelves, &calc, filled))[0]["reason"],
        "dates"
    );
}

#[test]
fn quick_table_calculations_become_measures_with_their_own_formula() {
    let previous = "LOOKUP(ZN(SUM([Sales])), -1)";
    let change = format!("ZN(SUM([Sales])) - {previous}");
    for (attributes, body, label, caption) in [
        (
            "aggregation='Sum' type='CumTotal'/>",
            "RUNNING_SUM(SUM([Sales]))".to_owned(),
            "running sum",
            "Running total of Revenue",
        ),
        (
            "diff-options='Relative' type='Difference'><address><value>-1</value></address></table-calc>",
            change.clone(),
            "difference -1",
            "Difference in Revenue",
        ),
        (
            "diff-options='Relative' type='PctDiff'><address><value>-1</value></address></table-calc>",
            format!("({change}) / ABS({previous})"),
            "% difference -1",
            "% Difference in Revenue",
        ),
        (
            "rank-options='Unique,Descending' type='Rank'/>",
            "RANK_UNIQUE(SUM([Sales]), 'desc')".to_owned(),
            "unique rank desc",
            "Rank of Revenue",
        ),
        (
            "aggregation='Avg' from='-2' to='0' type='WindowTotal' window-options='IncludeCurrent'/>",
            "WINDOW_AVG(SUM([Sales]), -2, 0)".to_owned(),
            "window avg -2 to 0",
            "Moving calculation of Revenue",
        ),
    ] {
        let prefix = match label {
            "running sum" => "cum",
            "difference -1" => "diff",
            "% difference -1" => "pcdf",
            "unique rank desc" => "rank",
            _ => "win",
        };
        let pill = format!("{prefix}:sum:Sales:qk:3");
        let doc = table_book(
            [
                "[ds].[none:Region:nk]",
                "",
                &format!("<text column='[ds].[{pill}]'/>"),
            ],
            &instance(
                &pill,
                &format!("<table-calc ordering-type='Columns' {attributes}"),
            ),
            "",
        );
        let name = format!("Sales (sum {label} along Region)");
        assert_eq!(along_of(&doc), json!([{"pill": pill, "measure": name}]));
        assert_eq!(
            formulas(&doc)[1],
            json!([
                format!("[{name}]"),
                caption,
                format!("{{ALONG [Region] : {body}\n}}")
            ])
        );
    }
}

#[test]
fn a_table_calculation_runs_along_the_dimensions_it_addresses() {
    let (region, kind) = ("[ds].[none:Region:nk]", "[ds].[none:Kind:nk]");
    let both = format!("({region} / {kind})");
    let color = format!("<color column='{kind}'/>{SHOWN}");
    for (shelves, ordering, scope) in [
        (
            [both.as_str(), "", SHOWN],
            "ordering-type='Columns'/>",
            "[Region], [Kind]",
        ),
        (
            [both.as_str(), "", SHOWN],
            "ordering-type='ColumnInPane'/>",
            "[Kind]",
        ),
        (
            [region, kind, SHOWN],
            "ordering-type='Rows'/>",
            "[Kind] EVERY [Region]",
        ),
        (
            [region, kind, SHOWN],
            "ordering-field='[ds].[Region]' ordering-type='Field'/>",
            "[Region] EVERY [Kind]",
        ),
        (
            [region, "", color.as_str()],
            "ordering-type='Rows'/>",
            "[Kind]",
        ),
        (
            [both.as_str(), "", SHOWN],
            "ordering-type='Field'><order field='[ds].[none:Kind:nk]'/><order field='[ds].[none:Region:nk]'/></table-calc>",
            "[Kind], [Region]",
        ),
        (
            [both.as_str(), "", SHOWN],
            "level-address='[ds].[none:Region:nk]' ordering-type='Field'><order field='[ds].[none:Region:nk]'/><order field='[ds].[none:Kind:nk]'/></table-calc>",
            "[Region] EVERY [Kind]",
        ),
        (
            ["", "([ds].[yr:Day:ok] / [ds].[qr:Day:ok])", SHOWN],
            "ordering-field='[ds].[yr:Day:ok]' ordering-type='Field'/>",
            "YEAR([Day])",
        ),
        (
            ["", "([ds].[yr:Day:ok] / [ds].[qr:Day:ok])", SHOWN],
            "ordering-field='[ds].[Day]' ordering-type='Field'/>",
            "YEAR([Day]), [Day (quarter)]",
        ),
    ] {
        let calculation = format!("<table-calc aggregation='Sum' type='CumTotal' {ordering}");
        let doc = table_book(shelves, &instance(RUNNING, &calculation), "");
        let found = formulas(&doc);
        let found = found.as_array().unwrap().last().unwrap()[2].clone();
        assert_eq!(
            found,
            format!("{{ALONG {scope} : RUNNING_SUM(SUM([Sales]))\n}}"),
            "{ordering}"
        );
    }
}

#[test]
fn a_calculated_field_keeps_its_table_functions_and_its_direction() {
    let filtered = |formula: &str, filter: &str| {
        let column = format!(
            "<column name='[Calc]' caption='Named' datatype='real' role='measure' type='quantitative'><calculation class='tableau' formula='{formula}'/></column><column-instance column='[Calc]' derivation='User' name='[usr:Calc:qk]' pivot='key' type='quantitative'><table-calc ordering-type='Columns'/></column-instance>"
        );
        let shelves = [
            "[ds].[none:Region:nk]",
            "",
            "<text column='[ds].[usr:Calc:qk]'/>",
        ];
        table_book(shelves, &column, filter)
    };
    let calculated = |formula: &str| filtered(formula, "");
    let doc = calculated("SUM([Sales]) - LOOKUP(SUM([Sales]), -1)");
    assert_eq!(
        along_of(&doc),
        json!([{"pill": "usr:Calc:qk", "measure": "Calc (table along Region)"}])
    );
    assert_eq!(
        formulas(&doc)[1],
        json!([
            "[Calc (table along Region)]",
            "Named",
            "{ALONG [Region] : SUM([Sales]) - LOOKUP(SUM([Sales]), -1)\n}"
        ])
    );
    assert_eq!(
        along_of(&calculated("WINDOW_SUM(SUM([Sales]))")),
        Value::Null
    );
    let filter = "<filter class='quantitative' column='[ds].[usr:Calc:qk]' included-values='in-range'><min>5</min></filter>";
    assert_eq!(
        along_of(&filtered("WINDOW_SUM(SUM([Sales]))", filter)),
        json!([{"pill": "usr:Calc:qk", "measure": "Calc (table along Region)"}])
    );
    assert_eq!(
        formulas(&calculated("PREVIOUS_VALUE(0) + SUM([Sales])"))[1][2],
        "{ALONG [Region] : IF RUNNING_COUNT(SUM([Sales])) = INDEX() THEN 0 + RUNNING_SUM(SUM([Sales])) END\n}"
    );
    assert_eq!(
        formulas(&calculated("SUM([Sales]) * PREVIOUS_VALUE(1)"))[1][2],
        "{ALONG [Region] : IF RUNNING_COUNT(SUM([Sales])) = INDEX() THEN 1 * RUNNING_PRODUCT(SUM([Sales])) END\n}"
    );
    for (formula, reason) in [
        ("MAX(PREVIOUS_VALUE(0), SUM([Sales]))", "recursive"),
        ("WINDOW_STDEV(SUM([Sales]))", "function"),
    ] {
        assert_eq!(
            along_of(&calculated(formula)),
            json!([{"pill": "usr:Calc:qk", "reason": reason}])
        );
    }
}

#[test]
fn a_table_calculation_that_cannot_be_exact_keeps_its_reason() {
    let region = "[ds].[none:Region:nk]";
    let filled = "<show-full-range><column>[ds].[Day]</column></show-full-range>";
    let names = "<text column='[ds].[Multiple Values]'/>";
    let names = format!("{names}{SHOWN}");
    for (shelves, ordering, more, reason) in [
        (
            [region, "", SHOWN],
            "ordering-type='Rows'/>",
            "",
            "direction",
        ),
        (
            [region, "[ds].[:Measure Names]", names.as_str()],
            "ordering-type='Rows'/>",
            "",
            "names",
        ),
        (
            [region, "", SHOWN],
            "ordering-type='Columns'><sort direction='DESC'/></table-calc>",
            "",
            "sorted",
        ),
        (
            ["[ds].[tqr:Day:ok]", "", SHOWN],
            "ordering-type='Columns'/>",
            filled,
            "dates",
        ),
    ] {
        let calculation = format!("<table-calc aggregation='Sum' type='CumTotal' {ordering}");
        let doc = table_book(shelves, &instance(RUNNING, &calculation), more);
        assert_eq!(
            along_of(&doc),
            json!([{"pill": RUNNING, "reason": reason}]),
            "{ordering}"
        );
        assert!(!formulas(&doc).to_string().contains("ALONG"), "{ordering}");
    }
}

#[test]
fn only_used_tables_are_counted_and_related_tables_are_not_one_table() {
    let returns = "<column caption='Returns' datatype='table' name='[__tableau_internal_object_id__].[Returns_2]' role='measure' type='quantitative'/></datasource></datasources>";
    let doc = import(&SHARES.replace("</datasource></datasources>", returns));
    let found = formulas(&doc);
    assert_eq!(
        found[0],
        json!(["[Orders_1]", "Count of Orders", "COUNT_ROWS()"])
    );
    assert_eq!(found[1][0], "[Sales (sum share over Region)]");
    assert_eq!(found.as_array().unwrap().len(), 3);
}

#[test]
fn data_sources_name_the_extract_they_use_and_the_columns_it_records() {
    let read = |xml: &str| import(xml)["root"]["children"][0]["attributes"].clone();
    let both = r#"<workbook><datasources><datasource name='D'><connection class='federated'><named-connections><named-connection name='h'><connection class='hyper' dbname='Data/a.hyper'/></named-connection></named-connections></connection><extract enabled='true'><connection class='hyper' dbname='Data/b.hyper'><relation type='collection'><relation name='M_1' type='table'/><relation name='S_2' type='table'/></relation><metadata-records><metadata-record class='column'><remote-name>Name</remote-name><local-name>[Name]</local-name><parent-name>[S_2]</parent-name></metadata-record><metadata-record class='column'><remote-name>Cost [USD]</remote-name><local-name>[Cost [USD]]]</local-name><parent-name>[M_1]</parent-name></metadata-record></metadata-records></connection></extract></datasource></datasources></workbook>"#;
    let found = read(both);
    assert_eq!(
        found["packaged_files"],
        json!(["Data/a.hyper", "Data/b.hyper"])
    );
    assert_eq!(found["extract_files"], json!(["Data/b.hyper"]));
    assert_eq!(
        found["extract_column_bindings"]["Data/b.hyper"],
        json!({"Name": "[S_2].[Name]", "Cost [USD": "[M_1].[Cost [USD]]]"})
    );
    let paused = read(&both.replace("enabled='true'", "enabled='false'"));
    assert_eq!(paused["extract_files"], json!(["Data/a.hyper"]));

    let one = read(&both.replace("Data/a.hyper", "/tmp/a.hyper"));
    assert!(one.get("extract_files").is_none());
    let mapped = read(&both.replace(
        "<metadata-records>",
        "<cols><map key='[Name]' value='[M_1].[Name]'/></cols><metadata-records>",
    ));
    assert_eq!(
        mapped["extract_column_bindings"]["Data/b.hyper"],
        json!({"Name": "[M_1].[Name]"})
    );
    for other in [
        both.replace("type='collection'", "type='join'"),
        both.replace("[Cost [USD]]]", "[Name]"),
    ] {
        assert!(read(&other).get("extract_column_bindings").is_none());
    }
}

#[test]
fn sets_with_fixed_members_can_be_shown_as_in_or_out() {
    let doc = import(
        r#"<workbook><datasources><datasource name='ds'><column name='[Region]' datatype='string' role='dimension'/><group name='[Listed]' caption='Listed set'><groupfilter function='union'><groupfilter function='member' level='[none:Region:nk]' member='&quot;O&apos;Neil \&quot;A\&quot;&quot;'/><groupfilter function='member' level='[none:Region:nk]' member='%null%'/></groupfilter></group><group name='[Empty]' caption='Empty set'><groupfilter function='empty-level' member='[none:Region:nk]'/></group><group name='[Others]' caption='Others set'><groupfilter function='except'><groupfilter function='level-members' level='[none:Region:nk]'/><groupfilter function='union'><groupfilter function='member' level='[none:Region:nk]' member='&quot;East&quot;'/><groupfilter function='member' level='[none:Region:nk]' member='&quot;West&quot;'/></groupfilter></groupfilter></group><group name='[All]' caption='All set'><groupfilter function='level-members' level='[none:Region:nk]'/></group><group name='[Unused]' caption='Unused set'><groupfilter function='member' level='[none:Region:nk]' member='&quot;East&quot;'/></group><group name='[Dated]' caption='Dated set'><groupfilter function='member' level='[yr:Day:ok]' member='2020'/></group><group name='[Large]' caption='Large set'><groupfilter function='filter' expression='SUM([n]) &gt; [Parameters].[limit]'><groupfilter function='level-members' level='[none:Region:nk]'/></groupfilter></group></datasource></datasources><worksheets><worksheet name='W'><table><view><datasources><datasource name='ds'/></datasources><filter class='categorical' column='[ds].[io:Listed:nk]'><groupfilter function='member' level='[io:Listed:nk]' member='true'/></filter></view><panes><pane><encodings><color column='[ds].[io:Empty:nk]'/><shape column='[ds].[io:Large:nk]'/><lod column='[ds].[io:Dated:nk]'/><size column='[ds].[io:All:nk]'/></encodings></pane></panes><rows>[ds].[io:Others:nk]</rows></table></worksheet></worksheets></workbook>"#,
    );
    let source = &doc["root"]["children"][0]["children"];
    let named = |name: &str| {
        source
            .as_array()
            .unwrap()
            .iter()
            .find(|column| column["name"] == name)
    };
    for name in ["Listed", "Empty", "Others", "All"] {
        let set = named(&format!("[{name}]")).unwrap();
        assert_eq!(
            (&set["kind"], &set["origin_tag"]),
            (&json!("parameter"), &json!("set"))
        );
        let values = named(&format!("[{name} (In/Out)]")).unwrap();
        assert_eq!(values["kind"], "calculation");
        assert_eq!(values["attributes"]["formula"], format!("[{name}]"));
        assert_eq!(values["attributes"]["datatype"], "boolean");
        assert_eq!(
            values["attributes"]["caption"],
            format!("In/Out({name} set)")
        );
    }
    let members = |name: &str| named(name).unwrap()["attributes"]["default_members"].clone();
    assert_eq!(members("[Listed]"), json!(["O'Neil \"A\"", null]));
    assert_eq!(members("[Empty]"), json!([]));
    assert_eq!(members("[Others]"), json!(["East", "West"]));
    assert_eq!(named("[Large]").unwrap()["kind"], "calculation");
    for name in ["Unused", "Dated", "Large"] {
        assert!(named(&format!("[{name} (In/Out)]")).is_none(), "{name}");
    }
    let sheet = doc["root"]["children"][1].to_string();
    for (pill, is_kept) in [
        ("io:Listed (In/Out):nk", true),
        ("io:Empty (In/Out):nk", true),
        ("io:Others (In/Out):nk", true),
        ("io:All (In/Out):nk", true),
        ("io:Large:nk", true),
        ("io:Large (In/Out):nk", false),
        ("io:Dated (In/Out):nk", false),
    ] {
        assert_eq!(sheet.contains(pill), is_kept, "{pill}");
    }
}

#[test]
fn filters_are_read_in_full_or_reported() {
    let cases = [
        (
            "[ds].[none:Region:nk]",
            "<groupfilter function='level-members' level='[none:Region:nk]'/>",
            json!([null, null, null]),
        ),
        (
            "[ds].[none:Region:nk]",
            "<groupfilter function='union'><groupfilter function='level-members' level='[none:Region:nk]'/><groupfilter function='member' level='[none:Region:nk]' member='&quot;A&quot;'/></groupfilter>",
            json!([null, null, null]),
        ),
        (
            "[ds].[none:Region:nk]",
            "<groupfilter function='intersect'><groupfilter function='union'><groupfilter function='member' level='[none:Region:nk]' member='&quot;A&quot;'/><groupfilter function='member' level='[none:Region:nk]' member='&quot;B&quot;'/></groupfilter><groupfilter function='union'><groupfilter function='member' level='[none:Region:nk]' member='&quot;B&quot;'/><groupfilter function='member' level='[none:Region:nk]' member='&quot;C&quot;'/></groupfilter></groupfilter>",
            json!(["eq", ["B"], null]),
        ),
        (
            "[ds].[none:Region:nk]",
            "<groupfilter function='intersection'><groupfilter function='except'><groupfilter function='level-members' level='[none:Region:nk]'/><groupfilter function='member' level='[none:Region:nk]' member='&quot;A&quot;'/></groupfilter><groupfilter function='union'><groupfilter function='member' level='[none:Region:nk]' member='&quot;A&quot;'/><groupfilter function='member' level='[none:Region:nk]' member='&quot;B&quot;'/><groupfilter function='member' level='[none:Region:nk]' member='&quot;C&quot;'/></groupfilter></groupfilter>",
            json!(["in", ["B", "C"], null]),
        ),
        (
            "[ds].[none:Region:nk]",
            "<groupfilter function='except'><groupfilter function='union'><groupfilter function='member' level='[none:Region:nk]' member='&quot;A&quot;'/><groupfilter function='member' level='[none:Region:nk]' member='&quot;B&quot;'/></groupfilter><groupfilter function='member' level='[none:Region:nk]' member='&quot;A&quot;'/></groupfilter>",
            json!(["eq", ["B"], null]),
        ),
        (
            "[ds].[none:Region:nk]",
            "<groupfilter function='union'><groupfilter function='except'><groupfilter function='level-members' level='[none:Region:nk]'/><groupfilter function='union'><groupfilter function='member' level='[none:Region:nk]' member='&quot;A&quot;'/><groupfilter function='member' level='[none:Region:nk]' member='&quot;B&quot;'/></groupfilter></groupfilter><groupfilter function='member' level='[none:Region:nk]' member='&quot;A&quot;'/></groupfilter>",
            json!(["ne", ["B"], null]),
        ),
        (
            "[ds].[none:Region:nk]",
            "<groupfilter function='intersect'><groupfilter function='member' level='[none:Region:nk]' member='&quot;A&quot;'/><groupfilter function='member' level='[none:Region:nk]' member='&quot;B&quot;'/></groupfilter>",
            json!([null, null, "filters that keep no member are not applied"]),
        ),
        (
            "[ds].[none:Region:nk]",
            "<groupfilter function='range' from='&quot;A&quot;' level='[none:Region:nk]' to='&quot;M&quot;'/>",
            json!([
                null,
                null,
                "filters on a range of text values are not applied"
            ]),
        ),
        (
            "[ds].[none:Region:nk]",
            "<groupfilter function='union'><groupfilter function='member' level='[none:Region:nk]' member='&quot;C&quot;'/><groupfilter function='range' from='&quot;A&quot;' level='[none:Region:nk]' to='&quot;B&quot;'/></groupfilter>",
            json!([
                null,
                null,
                "filters on a range of text values are not applied"
            ]),
        ),
        (
            "[ds].[none:Region:nk]",
            "<groupfilter function='range' from='&quot;A&quot;' level='[none:Region:nk]' to='&quot;A&quot;'/>",
            json!(["eq", ["A"], null]),
        ),
        (
            "[ds].[none:Units:ok]",
            "<groupfilter function='range' from='2' level='[none:Units:ok]' to='7'/>",
            json!(["between", [2, 7], null]),
        ),
        (
            "[ds].[yr:Day:ok]",
            "<groupfilter function='range' from='2019' level='[yr:Day:ok]' to='2021'/>",
            json!(["in", [2019, 2020, 2021], null]),
        ),
        (
            "[ds].[yr:Day:ok]",
            "<groupfilter function='except'><groupfilter function='level-members' level='[yr:Day:ok]'/><groupfilter function='range' from='2019' level='[yr:Day:ok]' to='2020'/></groupfilter>",
            json!(["not_in", [2019, 2020], null]),
        ),
        (
            "[ds].[tmn:Day:ok]",
            "<groupfilter function='range' from='#2020-01-01#' level='[tmn:Day:ok]' to='#2020-03-01#'/>",
            json!(["between", ["2020-01-01", "2020-03-01"], null]),
        ),
        (
            "[ds].[none:Region:nk]",
            "<groupfilter function='filter' expression='SUM([Sales]) &gt; 100'><groupfilter function='level-members' level='[none:Region:nk]'/></groupfilter>",
            json!([
                null,
                null,
                "filters that keep the members that meet a condition are not applied"
            ]),
        ),
        (
            "[ds].[none:Region:nk]",
            "<groupfilter function='filter' expression='SUM([Sales]) &gt; 100'><groupfilter function='union'><groupfilter function='member' level='[none:Region:nk]' member='&quot;A&quot;'/><groupfilter function='member' level='[none:Region:nk]' member='&quot;B&quot;'/></groupfilter></groupfilter>",
            json!([
                null,
                null,
                "filters that combine lists, ranges and conditions in this way are not applied"
            ]),
        ),
        (
            "[ds].[none:Region:nk]",
            "<groupfilter function='filter' expression='CONTAINS([Region], &quot;x&quot;)'><groupfilter function='member' level='[none:Region:nk]' member='&quot;A&quot;'/></groupfilter>",
            json!([
                null,
                null,
                "filters that combine lists, ranges and conditions in this way are not applied"
            ]),
        ),
        (
            "[ds].[none:Region:nk]",
            "<groupfilter function='filter' expression='CONTAINS([Region], &quot;x&quot;)'><groupfilter function='level-members' level='[none:Region:nk]'/></groupfilter>",
            json!(["contains", ["x"], null]),
        ),
        (
            "[ds].[none:Region:nk]",
            "<groupfilter function='end' count='5' end='top' units='records'><groupfilter function='order' direction='DESC' expression='SUM([Sales])'><groupfilter function='union'><groupfilter function='member' level='[none:Region:nk]' member='&quot;A&quot;'/><groupfilter function='member' level='[none:Region:nk]' member='&quot;B&quot;'/></groupfilter></groupfilter></groupfilter>",
            json!([
                null,
                null,
                "filters that combine lists, ranges and conditions in this way are not applied"
            ]),
        ),
        (
            "[ds].[none:Region:nk]",
            "<groupfilter function='end' count='5' end='top' units='records'><groupfilter function='order' direction='DESC' expression='SUM([Sales])'><groupfilter function='level-members' level='[none:Region:nk]'/></groupfilter></groupfilter>",
            json!([null, null, "top_n execution pending"]),
        ),
        (
            "[ds].[none:Region:nk]",
            "<groupfilter function='union'><groupfilter function='member' level='[none:Region:nk]' member='&quot;A&quot;'/><groupfilter function='member' level='[none:City:nk]' member='&quot;x&quot;'/></groupfilter>",
            json!([
                null,
                null,
                "filters that combine lists, ranges and conditions in this way are not applied"
            ]),
        ),
    ];
    let read = |owner: &str, column: &str, groups: &str| {
        let filter = format!("<filter class='categorical' column='{column}'>{groups}</filter>");
        let doc = import(&match owner {
            "datasource" => {
                format!(
                    "<workbook><datasources><datasource name='ds'>{filter}</datasource></datasources></workbook>"
                )
            }
            _ => format!(
                "<workbook><worksheets><worksheet name='W'>{filter}</worksheet></worksheets></workbook>"
            ),
        });
        doc["root"]["children"][0]["children"][0]["attributes"].clone()
    };
    for (column, groups, expected) in cases {
        let attrs = read("worksheet", column, groups);
        assert_eq!(
            json!([attrs["operator"], attrs["values"], attrs["manual_reason"]]),
            expected,
            "{groups}"
        );
        let is_ranked =
            groups.contains("'end'") && attrs["manual_reason"] == "top_n execution pending";
        assert_eq!(attrs["top_n"].is_object(), is_ranked, "{groups}");
    }
    let text = "<groupfilter function='range' from='&quot;A&quot;' to='&quot;M&quot;'/>";
    let owned = read("datasource", "[Region]", text);
    assert!(owned["operator"].is_null() && owned["manual_reason"].is_null());
}

#[test]
fn ranges_without_limits_still_drop_empty_values() {
    let doc = import(
        "<workbook><datasources><datasource name='ds'><column name='[Sales]' datatype='real' role='measure'/></datasource></datasources><worksheets><worksheet name='W'><table><view><filter class='quantitative' column='[ds].[none:Sales:qk]' included-values='in-range'/><filter class='quantitative' column='[ds].[sum:Sales:qk]' included-values='in-range'/></view></table></worksheet></worksheets></workbook>",
    );
    let filters = &descend(&doc["root"], "W").unwrap()["children"];
    assert_eq!(filters[0]["name"], "[ds].[none:Sales (not empty):nk]");
    assert_eq!(filters[0]["attributes"]["values"], json!([true]));
    assert_eq!(filters[1]["attributes"]["operator"], "is_not_null");
}

#[test]
fn every_data_source_keeps_its_own_week_start() {
    let source = |name: &str, options: &str| {
        format!(
            "<datasource name='{name}'>{options}<column name='[Day]' datatype='date'/></datasource>"
        )
    };
    let doc = import(&format!(
        "<workbook><datasources>{}{}{}</datasources><worksheets><worksheet name='W'><table><view/><rows>[a].[twk:Day:ok]</rows><cols/></table></worksheet></worksheets></workbook>",
        source("a", "<date-options start-of-week='monday'/>"),
        source("b", "<date-options start-of-week='Sunday'/>"),
        source("c", "")
    ));
    for (name, declared, used) in [
        ("a", json!("monday"), "monday"),
        ("b", json!("sunday"), "sunday"),
        ("c", Value::Null, "sunday"),
    ] {
        let source = descend(&doc["root"], name).unwrap();
        assert_eq!(source["attributes"]["week_start"], declared);
        assert_eq!(
            descend(source, "[Day (week start)]").unwrap()["attributes"]["formula"],
            format!("DATETRUNC('week', [Day], '{used}')")
        );
    }
}

const STYLED: &str = "<workbook><preferences><color-palette name='Brand' type='regular'><color>#abcdef</color><color>#123456</color></color-palette><color-palette type='regular'><color>#ffffff</color></color-palette></preferences><style><style-rule element='all'><format attr='font-family' value='Arial'/></style-rule></style><worksheets><worksheet name='W'><layout-options><title><formatted-text><run bold='true' fontalignment='1' fontcolor='#dc561b'>&lt;Sheet Name&gt;</run><run>&#10;</run><run>more</run></formatted-text></title></layout-options><table><view/><style><style-rule element='mark'><encoding attr='color' field='[ds].[none:Region:nk]' palette='Brand' type='palette'><map to='#ff0000'><bucket>&quot;East&quot;</bucket><bucket>%null%</bucket></map></encoding><encoding attr='color' field='[ds].[sum:Sales:qk]' type='interpolated'/></style-rule><style-rule element='axis'><format attr='display' class='0' field='[ds].[sum:Sales:qk]' scope='rows' value='false'/><format attr='title' class='0' field='[ds].[sum:Sales:qk]' scope='rows' value=''/></style-rule><style-rule element='worksheet'><format attr='font-size' value='14'/><format attr='font-size' scope='rows' value='9'/></style-rule></style><panes><pane y-axis-name='[ds].[sum:Sales:qk]'><style><style-rule element='mark'><format attr='mark-color' value='#59a14f'/></style-rule></style></pane></panes></table></worksheet><worksheet name='Plain'><table><view/></table></worksheet></worksheets><dashboards><dashboard name='D'><layout-options><title><formatted-text><run>&lt;Sheet Name&gt;</run></formatted-text></title></layout-options><zones><zone id='1' name='Root' type-v2='layout-basic'><zone id='2' name='Note' type-v2='text'><formatted-text><run fontsize='20'>Note</run></formatted-text><zone-style><format attr='border-color' value='#000000'/><format attr='border-style' value='solid'/><format attr='border-width' value='2'/><format attr='margin' value='4'/><format attr='margin-top' value='0'/><format attr='background-color' value='#dfedeb'/></zone-style></zone><zone id='3' name='Bare' type-v2='text'><zone-style><format attr='border-color' value='#000000'/><format attr='border-style' value='none'/><format attr='border-width' value='2'/></zone-style></zone><zone-style><format attr='background-color' value='#f0f0f0ff'/></zone-style></zone></zones></dashboard></dashboards></workbook>";

#[test]
fn styles_the_workbook_declares_reach_the_source() {
    let doc = import(STYLED);
    let root = &doc["root"];
    assert_eq!(
        root["attributes"]["palettes"],
        json!([{"name": "Brand", "colors": ["#ABCDEF", "#123456"]}])
    );
    assert_eq!(
        root["attributes"]["style"],
        json!({"all": {"font_family": "Arial"}})
    );
    let sheet = &descend(root, "W").unwrap()["attributes"];
    assert_eq!(
        sheet["title_runs"],
        json!([
            {"bold": true, "color": "#DC561B", "align": "center", "text": "W"},
            {"text": "\nmore"},
        ])
    );
    assert_eq!(
        sheet["style"],
        json!({
            "worksheet": {"font_size_pt": 14.0},
            "axis": {"[ds].[sum:Sales:qk]": {"show": false, "title": ""}},
            "color_encodings": [{
                "field": "[ds].[none:Region:nk]",
                "type": "palette",
                "palette": "Brand",
                "map": {"East": "#FF0000"},
            }],
            "pane_colors": {"[ds].[sum:Sales:qk]": "#59A14F"},
        })
    );
    let dashboard = &descend(root, "D").unwrap()["attributes"];
    assert_eq!(dashboard["title_runs"], json!([{"text": "D"}]));
    assert_eq!(
        dashboard["style"],
        json!({"dashboard": {"background_color": "#F0F0F0"}})
    );
    let note = &descend(root, "Note").unwrap()["attributes"];
    assert_eq!(
        note["text_runs"],
        json!([{"font_size_pt": 20.0, "text": "Note"}])
    );
    assert_eq!(
        note["zone_style"],
        json!({
            "background_color": "#DFEDEB",
            "border_width_px": 2.0,
            "border_color": "#000000",
            "margin": [0.0, 4.0, 4.0, 4.0],
        })
    );
}

const TURNED: &str = "<workbook><worksheets><worksheet name='W'><table><view/><style><style-rule element='axis'><encoding attr='space' class='0' field='[ds].[sum:Rank:qk]' field-type='quantitative' reverse='true' scope='rows' type='space'/><encoding attr='space' class='1' field='[ds].[sum:Rank:qk]' fold='true' reverse='true' scope='rows' type='space'/><encoding attr='space' class='0' field='[ds].[sum:Sales:qk]' reverse='false' scope='cols' type='space'/><encoding attr='space' class='0' field='[ds].[sum:Both:qk]' reverse='true' scope='cols' type='space'/><encoding attr='space' class='0' field='[ds].[sum:Both:qk]' reverse='true' scope='rows' type='space'/></style-rule><style-rule element='mark'><encoding attr='color' field='[ds].[sum:Sales:qk]' reverse='true' type='interpolated'/></style-rule></style><panes>PANES</panes></table></worksheet></worksheets></workbook>";

#[test]
fn reversed_axes_and_line_types_reach_the_source() {
    let pane = |axis: &str, mark: &str, shape: &str| {
        let shape = match shape {
            "" => String::new(),
            shape => format!("<format attr='line-interpolation' value='{shape}'/>"),
        };
        format!(
            "<pane{axis}><mark class='{mark}'/><style><style-rule element='mark'>{shape}</style-rule></style></pane>"
        )
    };
    let (left, right) = (" y-axis-name='[ds].[a]'", " y-axis-name='[ds].[b]'");
    for (panes, expected) in [
        (pane("", "Line", "step"), json!("step")),
        (pane("", "Automatic", "step"), json!("step")),
        (pane("", "Area", "Other"), json!("other")),
        (pane("", "Line", "linear"), Value::Null),
        (pane("", "Line", ""), Value::Null),
        (pane("", "Bar", "step"), Value::Null),
        (
            pane("", "Line", "step") + &pane(left, "Bar", "step") + &pane(right, "Line", ""),
            Value::Null,
        ),
        (
            pane("", "Automatic", "") + &pane(left, "Bar", "") + &pane(right, "Line", "step"),
            json!("step"),
        ),
        (
            pane(left, "Line", "") + &pane(right, "Line", "step"),
            json!("mixed"),
        ),
    ] {
        let doc = import(&TURNED.replace("PANES", &panes));
        let style = &descend(&doc["root"], "W").unwrap()["attributes"]["style"];
        assert_eq!(style["line_interpolation"], expected, "{panes}");
        assert_eq!(
            style["axis"],
            json!({
                "[ds].[sum:Rank:qk]": {"reversed": "rows", "reversed_second": true},
                "[ds].[sum:Both:qk]": {"reversed": ""},
            })
        );
    }
}

const RANGED: &str = "<workbook><worksheets><worksheet name='W'><table><view/><style><style-rule element='axis'><encoding attr='space' class='0' field='[ds].[sum:Rank:qk]' include-zero='false' type='space'/><encoding attr='space' class='0' field='[ds].[sum:Sales:qk]' range-type='fixed' min='700.0' max='1200.0' type='space'/><encoding attr='space' class='0' field='[ds].[tdy:Day:qk]' range-type='fixed' min='#2020-01-01#' type='space'/><encoding attr='space' class='1' field='[ds].[sum:Both:qk]' include-zero='false' type='space'/><encoding attr='space' class='0' field='[ds].[sum:Open:qk]' range-type='independent' min='1' type='space'/></style-rule><style-rule element='label'><format attr='text-format' field='[ds].[sum:Sales:qk]' value='c&quot;$&quot;#,##0,K'/><format attr='text-format' class='1' field='[ds].[sum:Both:qk]' value='n0'/><format attr='text-format' value='n0'/><format attr='text-align' field='[ds].[sum:Rank:qk]' value='right'/></style-rule></style><panes>PANES</panes></table></worksheet></worksheets></workbook>";

#[test]
fn axis_ranges_and_mark_labels_reach_the_source() {
    let pane = |axis: &str, labels: &str| {
        let labels = match labels {
            "" => String::new(),
            labels => format!("<format attr='mark-labels-show' value='{labels}'/>"),
        };
        format!(
            "<pane{axis}><mark class='Line'/><style><style-rule element='mark'>{labels}</style-rule></style></pane>"
        )
    };
    let (left, right) = (" y-axis-name='[ds].[a]'", " y-axis-name='[ds].[b]'");
    for (panes, expected) in [
        (pane("", "true"), json!("all")),
        (pane("", "false"), Value::Null),
        (pane("", ""), Value::Null),
        (
            pane("", "") + &pane(left, "true") + &pane(right, "true"),
            json!("all"),
        ),
        (
            pane("", "true") + &pane(left, "true") + &pane(right, ""),
            json!("some"),
        ),
    ] {
        let doc = import(&RANGED.replace("PANES", &panes));
        let style = &descend(&doc["root"], "W").unwrap()["attributes"]["style"];
        assert_eq!(style["mark_labels"], expected, "{panes}");
        assert_eq!(
            style["axis"],
            json!({
                "[ds].[sum:Rank:qk]": {"include_zero": false},
                "[ds].[sum:Sales:qk]": {"start": 700.0, "end": 1200.0, "format": "c\"$\"#,##0,K"},
                "[ds].[sum:Open:qk]": {"independent": true},
            })
        );
    }
}

const SPECIAL: &str = "<workbook><worksheets><worksheet name='W'><table><view/><style><style-rule element='axis'><encoding attr='space' class='0' field='[ds].[sum:Zero:qk]' include-zero='false' type='space'/></style-rule><style-rule element='table'><format attr='omit-on-special' value='true'/><format attr='omit-on-special' field='[ds].[sum:Zero:qk]' value='false'/><format attr='break-on-special' field='[ds].[sum:Zero:qk]' value='false'/><format attr='omit-on-special' field='[ds].[sum:Join:qk]' value='true'/><format attr='break-on-special' field='[ds].[sum:Join:qk]' value='false'/><format attr='omit-on-special' field='[ds].[sum:Gap:qk]' value='true'/><format attr='break-on-special' field='[ds].[sum:Gap:qk]' value='true'/><format attr='show-null-value-warning' field='[ds].[sum:Gap:qk]' value='false'/><format attr='omit-on-special' field='[ds].[sum:Count:qk]' value='true'/><format attr='break-on-special' field='[ds].[sum:Count:qk]' value='true'/><format attr='show-null-value-warning' field='[ds].[sum:Count:qk]' value='true'/></style-rule></style><panes/></table></worksheet></worksheets></workbook>";

#[test]
fn the_way_to_draw_missing_values_reaches_the_source() {
    let doc = import(SPECIAL);
    let style = &descend(&doc["root"], "W").unwrap()["attributes"]["style"];
    assert_eq!(
        style["axis"],
        json!({
            "[ds].[sum:Zero:qk]": {"include_zero": false, "missing": "zero"},
            "[ds].[sum:Join:qk]": {"missing": "connect"},
            "[ds].[sum:Gap:qk]": {"missing": "break"},
            "[ds].[sum:Count:qk]": {"missing": "count"},
        })
    );
}

#[test]
fn sources_without_styles_stay_without_them() {
    let doc = import(STYLED);
    let plain = &descend(&doc["root"], "Plain").unwrap()["attributes"];
    assert!(plain.get("style").is_none() && plain.get("title_runs").is_none());
    let bare = &descend(&doc["root"], "Bare").unwrap()["attributes"];
    assert!(bare.get("zone_style").is_none() && bare.get("text_runs").is_none());
}

#[test]
fn bins_group_their_values_by_the_saved_size() {
    for (size, expected) in [
        ("size='2' peg='0'", "FLOOR([n] / 2) * 2"),
        (
            "size='0.5' peg='-1.5'",
            "FLOOR(([n] - (-1.5)) / 0.5) * 0.5 + (-1.5)",
        ),
        (
            "size-parameter='[Parameters].[P]'",
            "FLOOR([n] / [Parameters].[P]) * [Parameters].[P]",
        ),
        ("size='x'", "[n]"),
    ] {
        let doc = import(&format!(
            "<workbook><datasources><datasource name='S'><column name='[n (bin)]' datatype='integer' role='dimension'>\
             <calculation class='bin' formula='[n]' {size}/></column></datasource></datasources></workbook>"
        ));
        let bin = descend(&doc["root"], "[n (bin)]").unwrap();
        assert_eq!(bin["attributes"]["formula"], expected);
    }
}
