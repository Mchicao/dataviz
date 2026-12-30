use std::collections::BTreeSet;

use serde_json::{Value, json};

use super::predicate::{
    Dialect, FieldResolver, Predicate, Translation, parse, to_expression, unsupported,
};
use super::{apply, powerbi, report, tableau, withhold_results};
use crate::source_ast::{SourceAst, SourceNode};

struct Fields;

impl FieldResolver for Fields {
    fn resolve(&self, _table: Option<&str>, name: &str, _depth: usize) -> Translation<Predicate> {
        let data_type = match name {
            "Region" | "Manager" => "string",
            "Units" => "integer",
            "Active" => "boolean",
            "Day" => "date",
            _ => return unsupported("missing"),
        };
        Ok(Predicate::Field {
            entity: "Sales".into(),
            name: name.into(),
            data_type: data_type.into(),
        })
    }
}

struct Viewer<'a> {
    email: &'a str,
    roles: &'a [&'a str],
    unassigned: &'a [&'a str],
}

fn evaluate(expression: &Value, row: &Value, viewer: &Viewer) -> Value {
    let args: Vec<Value> = expression["children"]
        .as_array()
        .unwrap()
        .iter()
        .map(|child| evaluate(child, row, viewer))
        .collect();
    let op = if expression["kind"] == "func" {
        expression["name"].as_str().unwrap()
    } else {
        expression["op"].as_str().unwrap()
    };
    match expression["kind"].as_str().unwrap() {
        "literal" => return expression["value"].clone(),
        "field_ref" => return row[expression["name"].as_str().unwrap()].clone(),
        "principal" => {
            let name = expression["name"].as_str().unwrap();
            if let Some(role) = name.strip_prefix("data_role_assigned:") {
                return json!(!viewer.unassigned.contains(&role));
            }
            return match name.strip_prefix("data_role:") {
                Some(role) => json!(viewer.roles.contains(&role)),
                None => json!(viewer.email),
            };
        }
        _ => {}
    }
    match (op, args.as_slice()) {
        ("and", [a, b]) if a == &json!(false) || b == &json!(false) => json!(false),
        ("or", [a, b]) if a == &json!(true) || b == &json!(true) => json!(true),
        (_, items) if items.iter().any(Value::is_null) => Value::Null,
        ("and", _) => json!(true),
        ("or", _) => json!(false),
        ("not", [a]) => json!(!a.as_bool().unwrap()),
        ("eq", [a, b]) => json!(a == b),
        ("ne", [a, b]) => json!(a != b),
        ("lt", [a, b]) => json!(a.as_f64() < b.as_f64()),
        ("gt", [a, b]) => json!(a.as_f64() > b.as_f64()),
        ("ge", [a, b]) => json!(a.as_f64() >= b.as_f64()),
        ("le", [a, b]) => json!(a.as_f64() <= b.as_f64()),
        ("lower", [a]) => json!(a.as_str().unwrap().to_lowercase()),
        ("upper", [a]) => json!(a.as_str().unwrap().to_uppercase()),
        ("contains", [a, b]) => json!(a.as_str().unwrap().contains(b.as_str().unwrap())),
        other => panic!("unexpected operation {other:?}"),
    }
}

fn visible(source: &str, dialect: Dialect, row: Value, email: &str, roles: &[&str]) -> bool {
    let predicate =
        parse(source, dialect, &Fields, 0).unwrap_or_else(|e| panic!("{source}: {}", e.0));
    let expression = to_expression(&predicate).unwrap_or_else(|e| panic!("{source}: {}", e.0));
    let viewer = Viewer {
        email,
        roles,
        unassigned: &[],
    };
    evaluate(&expression, &row, &viewer) == json!(true)
}

#[test]
fn tableau_policies_keep_their_meaning() {
    let see = |source: &str, row: Value, email: &str, roles: &[&str]| {
        visible(source, Dialect::Tableau, row, email, roles)
    };
    let mine = json!({"Manager": "Ana@Example.com", "Region": "West", "Units": 5});
    assert!(see(
        "[Manager] = USERNAME()",
        mine.clone(),
        "ana@example.com",
        &[]
    ));
    assert!(!see(
        "[Manager] = USERNAME()",
        mine.clone(),
        "bo@example.com",
        &[]
    ));
    assert!(!see(
        "[Manager] = USERNAME()",
        json!({"Manager": null}),
        "ana@example.com",
        &[]
    ));
    let mixed = "[Manager] = USERNAME() OR ISMEMBEROF('Admins')";
    assert!(see(mixed, mine.clone(), "bo@example.com", &["Admins"]));
    assert!(!see(mixed, mine.clone(), "bo@example.com", &["Others"]));
    let branches = "IF ISMEMBEROF('West') THEN [Region] = 'West' ELSEIF USERNAME() = 'bo@example.com' THEN TRUE ELSE FALSE END";
    assert!(see(branches, mine.clone(), "x@example.com", &["West"]));
    assert!(!see(
        branches,
        json!({"Region": "East"}),
        "x@example.com",
        &["West"]
    ));
    assert!(see(
        branches,
        json!({"Region": "East"}),
        "bo@example.com",
        &[]
    ));
    let labels = "(IF [Manager] = USERNAME() THEN 'Show' ELSE 'Hide' END) = 'Show'";
    assert!(see(labels, mine.clone(), "ana@example.com", &[]));
    assert!(!see(labels, mine.clone(), "bo@example.com", &[]));
    let case = "CASE USERNAME() WHEN 'ana@example.com' THEN [Region] = 'West' WHEN 'bo@example.com' THEN [Units] > 9 END";
    assert!(see(case, mine.clone(), "ana@example.com", &[]));
    assert!(!see(case, mine.clone(), "bo@example.com", &[]));
    assert!(!see(case, mine.clone(), "x@example.com", &[]));
    assert!(see(
        "ISCURRENTUSER(\"corp\\alice\")",
        mine.clone(),
        "x@example.com",
        &["corp\\alice"]
    ));
    assert!(see(
        "NOT [Region] IN ('East', 'North')",
        mine,
        "x@example.com",
        &[]
    ));
}

#[test]
fn dax_policies_ignore_case_like_power_bi() {
    let see =
        |source: &str, row: Value, email: &str| visible(source, Dialect::Dax, row, email, &[]);
    let west = json!({"Region": "West", "Manager": "Ana@Example.com", "Units": 3});
    assert!(see("[Region] = \"west\"", west.clone(), ""));
    assert!(!see("'Sales'[Region] <> \"west\"", west.clone(), ""));
    assert!(!see("NOT(Sales[Region] = \"WEST\")", west.clone(), ""));
    assert!(see(
        "= Sales[Region] IN { \"east\", \"WEST\" } && [Units] >= 3",
        west.clone(),
        ""
    ));
    assert!(see(
        "OR([Manager] = USERPRINCIPALNAME(), [Units] > 100)",
        west.clone(),
        "ana@example.com"
    ));
    assert!(!see(
        "LOWER([Manager]) = USERNAME()",
        west.clone(),
        "bo@example.com"
    ));
    assert!(see("CONTAINSSTRING([Region], \"ES\") -- note", west, ""));
}

#[test]
fn anything_uncertain_is_refused() {
    for (source, dialect) in [
        (
            "[Region] = LOOKUPVALUE(T[a], T[b], USERNAME())",
            Dialect::Dax,
        ),
        ("CUSTOMDATA() = \"x\"", Dialect::Dax),
        ("CONTAINSSTRING([Region], \"a*\")", Dialect::Dax),
        ("[Missing] = \"x\"", Dialect::Dax),
        ("[Region]", Dialect::Dax),
        ("[Region] = 5", Dialect::Dax),
        ("[Day] = \"2026-01-01\"", Dialect::Dax),
        ("[Region] = \"a\" extra", Dialect::Dax),
        ("FULLNAME() = [Manager]", Dialect::Tableau),
        ("USERATTRIBUTE('Region') = [Region]", Dialect::Tableau),
        ("ISNULL([Region])", Dialect::Tableau),
        ("NOT (IF [Active] THEN TRUE END)", Dialect::Tableau),
        ("NOT CONTAINS([Region], 'x')", Dialect::Tableau),
        ("[Region] = 'a' + 'b'", Dialect::Tableau),
        ("[Region] = 'open", Dialect::Tableau),
        ("", Dialect::Tableau),
    ] {
        let result = parse(source, dialect, &Fields, 0).and_then(|item| to_expression(&item));
        assert!(result.is_err(), "{source} was accepted: {result:?}");
    }
    let deep = format!("{}TRUE{}", "(".repeat(200), ")".repeat(200));
    assert!(parse(&deep, Dialect::Tableau, &Fields, 0).is_err());
}

fn model(entities: &[(&str, &[&str])]) -> Value {
    json!({
        "rls_intents": [],
        "entities": entities.iter().map(|(name, fields)| json!({
            "name": name,
            "fields": fields.iter().map(|field| json!({
                "name": field, "source_column": field, "data_type": "string", "expression": null
            })).collect::<Vec<_>>(),
        })).collect::<Vec<_>>(),
    })
}

const HEADER: &str = "<workbook xmlns:user='http://www.tableausoftware.com/xml/user'><datasources><datasource name='Sales' caption='Ventas'><connection><metadata-records><metadata-record class='column'><local-name>[Manager]</local-name><local-type>string</local-type></metadata-record></metadata-records></connection><column name='[Region]' datatype='string'/><column name='[Calculation_1]' caption='Is Me' datatype='boolean'><calculation formula='[Manager] = USERNAME()'/></column><column name='[Calculation_2]' datatype='boolean'><calculation formula='[Calculation_1] OR ISMEMBEROF(&quot;Admins&quot;)'/></column><column-instance name='[none:Calculation_2:nk]' column='[Calculation_2]' derivation='None'/>";

fn migrate(xml: &str) -> (Value, super::SecurityOutcome) {
    let mut model = model(&[("Sales", &["Region"])]);
    let plan = tableau::plan(xml, &model).unwrap();
    let outcome = apply(plan, &mut model).unwrap();
    (model, outcome)
}

fn sees(model: &Value, row: Value, email: &str, roles: &[&str]) -> bool {
    shows(
        model,
        row,
        &Viewer {
            email,
            roles,
            unassigned: &[],
        },
    )
}

fn shows(model: &Value, row: Value, viewer: &Viewer) -> bool {
    model["rls_intents"]
        .as_array()
        .unwrap()
        .iter()
        .all(|intent| evaluate(&intent["expression"], &row, viewer) == json!(true))
}

fn filtered_by(formula: &str) -> (Value, super::SecurityOutcome) {
    migrate(&format!(
        "{HEADER}<filter class='categorical' column='[Calculation_9]'><groupfilter function='member' level='[Calculation_9]' member='true'/></filter><column name='[Calculation_9]' datatype='boolean'><calculation formula='{formula}'/></column></datasource></datasources></workbook>"
    ))
}

#[test]
fn excluded_roles_hide_the_data_until_they_have_members() {
    let west = json!({"Region": "West"});
    for formula in [
        "NOT ISMEMBEROF(&quot;Blocked&quot;)",
        "IF ISMEMBEROF(&quot;Blocked&quot;) THEN FALSE ELSE TRUE END",
        "ISMEMBEROF(&quot;Blocked&quot;) = FALSE",
        "IF ISMEMBEROF(&quot;Blocked&quot;) THEN [Region] = &quot;East&quot; ELSE TRUE END",
    ] {
        let (model, outcome) = filtered_by(formula);
        assert_eq!(outcome.roles, BTreeSet::from(["Blocked".to_owned()]));
        let see = |roles: &[&str], unassigned: &[&str]| {
            shows(
                &model,
                west.clone(),
                &Viewer {
                    email: "x@example.com",
                    roles,
                    unassigned,
                },
            )
        };
        assert!(!see(&[], &["Blocked"]), "{formula}");
        assert!(see(&[], &[]), "{formula}");
        assert!(!see(&["Blocked"], &[]), "{formula}");
    }
    let (model, _) = filtered_by(
        "IF ISMEMBEROF(&quot;Admins&quot;) THEN TRUE ELSE [Region] = &quot;West&quot; END",
    );
    assert!(!model.to_string().contains("data_role_assigned:"));
    assert!(sees(&model, west, "x@example.com", &[]));
    assert!(!sees(
        &model,
        json!({"Region": "East"}),
        "x@example.com",
        &[]
    ));
    assert!(sees(
        &model,
        json!({"Region": "East"}),
        "x@example.com",
        &["Admins"]
    ));
}

#[test]
fn power_bi_roles_over_different_tables_do_not_combine() {
    let filter = |table: &str, value: &str| json!({"table": table, "filter_expression": format!("[Name] = \"{value}\"")});
    let source = roles(vec![
        (
            "West",
            json!({"table_permissions": [filter("Regions", "West")]}),
        ),
        (
            "East",
            json!({"table_permissions": [filter("Regions", "East")]}),
        ),
        (
            "Bikes",
            json!({"table_permissions": [filter("Products", "Bikes")]}),
        ),
        ("All", json!({"table_permissions": []})),
    ]);
    let mut model = model(&[("Regions", &["Name"]), ("Products", &["Name"])]);
    let outcome = apply(powerbi::plan(&source, &model), &mut model).unwrap();
    let rows = |table: &str, name: &str, roles: &[&str]| {
        let mut one = model.clone();
        one["rls_intents"]
            .as_array_mut()
            .unwrap()
            .retain(|intent| intent["entity"] == table);
        sees(&one, json!({"Name": name}), "x@example.com", roles)
    };
    assert!(rows("Regions", "West", &["West"]));
    assert!(rows("Products", "Cars", &["West"]));
    assert!(rows("Regions", "East", &["West", "East"]));
    assert!(!rows("Regions", "North", &["West", "East"]));
    for (table, name) in [
        ("Regions", "West"),
        ("Regions", "East"),
        ("Products", "Bikes"),
        ("Products", "Cars"),
    ] {
        assert!(!rows(table, name, &["West", "Bikes"]));
        assert!(rows(table, name, &["West", "Bikes", "All"]));
        assert!(!rows(table, name, &[]));
    }
    let warning = outcome
        .diagnostics
        .iter()
        .find(|entry| entry["code"] == "SECURITY_ROLES_CANNOT_COMBINE")
        .unwrap();
    assert!(
        warning["message"]
            .as_str()
            .unwrap()
            .ends_with("West + Bikes, East + Bikes.")
    );
}

#[test]
fn calculated_user_filters_become_policies() {
    let filter = "<filter class='categorical' column='[none:Calculation_2:nk]'><groupfilter function='member' level='[none:Calculation_2:nk]' member='true'/></filter>";
    for xml in [
        format!("{HEADER}{filter}</datasource></datasources></workbook>"),
        format!(
            "{HEADER}</datasource></datasources><worksheets><worksheet><table><view>{}</view></table></worksheet></worksheets></workbook>",
            filter.replace("[none", "[Sales].[none")
        ),
    ] {
        let (model, outcome) = migrate(&xml);
        assert_eq!(outcome.policies, 1);
        assert_eq!(outcome.roles, BTreeSet::from(["Admins".to_owned()]));
        let row = json!({"Manager": "ana@example.com"});
        assert!(sees(&model, row.clone(), "ana@example.com", &[]));
        assert!(sees(&model, row.clone(), "bo@example.com", &["Admins"]));
        assert!(!sees(&model, row, "bo@example.com", &[]));
        let fields = model["entities"][0]["fields"].as_array().unwrap();
        assert_eq!(fields.len(), 2);
        assert_eq!(fields[1]["name"], "Manager");
        assert_eq!(fields[1]["hidden"], true);
    }
    let (model, outcome) = migrate(&format!("{HEADER}</datasource></datasources></workbook>"));
    assert!(!outcome.is_active());
    assert_eq!(model["rls_intents"], json!([]));
}

#[test]
fn user_filter_sets_become_policies_only_when_used() {
    let set = "<group name='[Zone]' user:ui-builder='identity-set'><groupfilter function='union'><groupfilter function='filter' expression='ISCURRENTUSER(&quot;ana@example.com&quot;)'><groupfilter function='member' level='[Region]' member='&quot;West&quot;'/></groupfilter><groupfilter function='filter' expression='ISCURRENTUSER(&quot;bo&quot;)'><groupfilter function='level-members' level='[Region]'/></groupfilter></groupfilter></group>";
    let used = format!(
        "{HEADER}{set}<filter class='categorical' column='[Zone]'/></datasource></datasources></workbook>"
    );
    let (model, outcome) = migrate(&used);
    assert_eq!(outcome.policies, 1);
    let west = json!({"Region": "West"});
    let east = json!({"Region": "East"});
    assert!(sees(&model, west.clone(), "ana@example.com", &[]));
    assert!(!sees(&model, east.clone(), "ana@example.com", &[]));
    assert!(sees(&model, east, "x@example.com", &["bo"]));
    assert!(!sees(&model, west, "x@example.com", &[]));
    let (_, unused) = migrate(&format!(
        "{HEADER}{set}</datasource></datasources></workbook>"
    ));
    assert!(!unused.is_active());
    assert_eq!(unused.diagnostics[0]["code"], "SECURITY_POLICY_NOT_APPLIED");
}

#[test]
fn untranslatable_tableau_policies_hide_the_data() {
    let xml = format!(
        "{HEADER}<filter class='categorical' column='[Calculation_9]'><groupfilter function='member' level='[Calculation_9]' member='true'/></filter><column name='[Calculation_9]' datatype='boolean'><calculation formula='FULLNAME() = [Region]'/></column></datasource></datasources></workbook>"
    );
    let (model, outcome) = migrate(&xml);
    assert_eq!(
        outcome.diagnostics[0]["code"],
        "SECURITY_POLICY_REQUIRES_REVIEW"
    );
    assert!(!sees(
        &model,
        json!({"Region": "Ana"}),
        "ana@example.com",
        &["any"]
    ));
}

fn chained(steps: usize, growing: bool) -> String {
    let mut columns = String::from(
        "<column name='[Chain 0]' datatype='boolean'><calculation formula='ISMEMBEROF(&quot;Admins&quot;)'/></column>",
    );
    for step in 1..=steps {
        let previous = format!("[Chain {}]", step - 1);
        let formula = match growing {
            true => format!(
                "{previous} AND [Region] = &quot;a{step}&quot; OR {previous} AND [Region] = &quot;b{step}&quot;"
            ),
            false => format!("{previous} OR {previous}"),
        };
        columns.push_str(&format!(
            "<column name='[Chain {step}]' datatype='boolean'><calculation formula='{formula}'/></column>"
        ));
    }
    format!(
        "{HEADER}{columns}<filter class='categorical' column='[Chain {steps}]'><groupfilter function='member' level='[Chain {steps}]' member='true'/></filter></datasource></datasources></workbook>"
    )
}

fn review_of(outcome: &super::SecurityOutcome) -> Option<&Value> {
    outcome
        .diagnostics
        .iter()
        .find(|entry| entry["code"] == "SECURITY_POLICY_REQUIRES_REVIEW")
}

#[test]
fn a_calculation_is_translated_once_per_depth() {
    let (model, outcome) = migrate(&chained(30, false));
    assert_eq!(outcome.policies, 1);
    assert!(review_of(&outcome).is_none(), "{:?}", outcome.diagnostics);
    assert_eq!(outcome.roles, BTreeSet::from(["Admins".to_owned()]));
    let row = json!({"Region": "West"});
    assert!(sees(&model, row.clone(), "x@example.com", &["Admins"]));
    assert!(!sees(&model, row, "x@example.com", &[]));

    let (_, outcome) = migrate(&chained(34, false));
    let review = review_of(&outcome).unwrap();
    assert!(
        review["message"]
            .as_str()
            .unwrap()
            .contains("nested too deeply")
    );
}

#[test]
fn a_calculation_beyond_the_work_budget_hides_the_data() {
    let (model, outcome) = migrate(&chained(20, true));
    assert_eq!(outcome.policies, 1);
    assert!(outcome.roles.is_empty());
    let review = review_of(&outcome).unwrap();
    assert!(
        review["message"]
            .as_str()
            .unwrap()
            .contains("needs more work")
    );
    assert!(!sees(
        &model,
        json!({"Region": "West"}),
        "x@example.com",
        &["Admins"]
    ));
}

fn roles(children: Vec<(&str, Value)>) -> SourceAst {
    let node = |tag: &str, name: &str, attributes: Value, children| SourceNode {
        node_id: name.into(),
        kind: "filter".into(),
        origin_kind: "power_bi".into(),
        origin_tag: tag.into(),
        name: name.into(),
        attributes: attributes.as_object().cloned().unwrap_or_default(),
        raw_payload: None,
        children,
    };
    let children = children
        .into_iter()
        .map(|(name, attributes)| node("security_role", name, attributes, Vec::new()))
        .collect();
    SourceAst {
        origin_kind: "power_bi".into(),
        root: node("project", "root", json!({}), children),
        provenance: None,
        metadata: serde_json::Map::new(),
    }
}

#[test]
fn power_bi_roles_add_up_and_nobody_else_sees_data() {
    let source = roles(vec![
        (
            "West",
            json!({"model_permission": "read", "table_permissions": [{"table": "sales", "filter_expression": "[Region] = \"West\""}]}),
        ),
        (
            "Mine",
            json!({"model_permission": "read", "table_permissions": [{"table": "Sales", "filter_expression": "[Manager] = USERPRINCIPALNAME()"}]}),
        ),
        (
            "All",
            json!({"model_permission": "read", "table_permissions": []}),
        ),
        (
            "Odd",
            json!({"model_permission": "read", "table_permissions": [{"table": "Sales", "filter_expression": "HASONEVALUE([Region])"}]}),
        ),
    ]);
    let mut model = model(&[("Sales", &["Region", "Manager"]), ("Products", &["Name"])]);
    let outcome = apply(powerbi::plan(&source, &model), &mut model).unwrap();
    assert_eq!(outcome.policies, 2);
    let policy = |name: &str| {
        let mut one = model.clone();
        one["rls_intents"] = json!([model["rls_intents"]
            .as_array()
            .unwrap()
            .iter()
            .find(|intent| intent["entity"] == name)
            .unwrap()]);
        one
    };
    let sales = policy("Sales");
    let row = json!({"Region": "East", "Manager": "ana@example.com"});
    assert!(!sees(&sales, row.clone(), "x@example.com", &["West"]));
    assert!(sees(
        &sales,
        row.clone(),
        "ana@example.com",
        &["West", "Mine"]
    ));
    assert!(sees(&sales, row.clone(), "x@example.com", &["All"]));
    assert!(!sees(&sales, row.clone(), "x@example.com", &["Odd"]));
    assert!(!sees(&sales, row, "ana@example.com", &[]));
    let products = policy("Products");
    assert!(sees(&products, json!({}), "x@example.com", &["West"]));
    assert!(!sees(&products, json!({}), "x@example.com", &[]));
    assert!(
        outcome
            .diagnostics
            .iter()
            .any(|entry| entry["code"] == "SECURITY_POLICY_REQUIRES_REVIEW")
    );
}

#[test]
fn roles_over_missing_tables_or_hidden_columns_grant_nothing() {
    let source = roles(vec![
        (
            "Bridge",
            json!({"table_permissions": [{"table": "Users", "filter_expression": "[Email] = USERNAME()"}]}),
        ),
        ("Objects", json!({"object_permissions": true})),
        ("Closed", json!({"model_permission": "none"})),
    ]);
    let mut model = model(&[("Sales", &["Region"])]);
    apply(powerbi::plan(&source, &model), &mut model).unwrap();
    assert!(!sees(
        &model,
        json!({"Region": "West"}),
        "a@b.c",
        &["Bridge", "Objects", "Closed"]
    ));
}

#[test]
fn stored_results_never_carry_protected_values() {
    let mut results = json!({
        "forecast_models": {"a": {"values": [1]}},
        "visuals": {"a": {"measure:Sales": 9}, "b": {"status": "data_unavailable", "reason": "x"}},
        "diagnostics": [],
    });
    withhold_results(&mut results).unwrap();
    report(&mut results, &[json!({"code": "C"})]).unwrap();
    assert_eq!(results["forecast_models"], json!({}));
    assert_eq!(
        results["visuals"]["a"]["reason"],
        "requires_viewer_identity"
    );
    assert_eq!(results["visuals"]["b"]["reason"], "x");
    assert_eq!(results["diagnostics"], json!([{"code": "C"}]));
}

#[test]
fn renamed_columns_are_filtered_through_their_physical_source() {
    let source = roles(vec![(
        "West",
        json!({"table_permissions": [{"table": "Sales", "filter_expression": "[Zone] = \"West\""}]}),
    )]);
    let mut renamed = model(&[("Sales", &["Zone"])]);
    renamed["entities"][0]["fields"][0]["source_column"] = json!("region_code");
    apply(powerbi::plan(&source, &renamed), &mut renamed).unwrap();
    let fields = renamed["entities"][0]["fields"].as_array().unwrap();
    assert_eq!(fields[1]["name"], "region_code");
    assert_eq!(fields[1]["source_column"], "region_code");
    assert_eq!(fields[1]["hidden"], true);
    assert!(sees(
        &renamed,
        json!({"region_code": "West"}),
        "a@b.c",
        &["West"]
    ));
    assert!(!sees(
        &renamed,
        json!({"region_code": "East"}),
        "a@b.c",
        &["West"]
    ));

    let mut swapped = model(&[("Sales", &["Zone", "region_code"])]);
    swapped["entities"][0]["fields"][0]["source_column"] = json!("region_code");
    swapped["entities"][0]["fields"][1]["source_column"] = json!("Zone");
    let outcome = apply(powerbi::plan(&source, &swapped), &mut swapped).unwrap();
    assert_eq!(
        outcome.diagnostics[0]["code"],
        "SECURITY_POLICY_REQUIRES_REVIEW"
    );
    assert!(!sees(
        &swapped,
        json!({"region_code": "West", "Zone": "West"}),
        "a@b.c",
        &["West"]
    ));
}
