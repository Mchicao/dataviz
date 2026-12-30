use dataviz_tableau_formula::execute_bytes;
use pbip_exporter::model::PROTOCOL;
use pbip_exporter::process_request;
use serde_json::{Value, json};

const COLUMNS: [(&str, &str); 8] = [
    ("d", "date"),
    ("e", "date"),
    ("t", "datetime"),
    ("u", "datetime"),
    ("n", "decimal"),
    ("k", "integer"),
    ("s", "string"),
    ("b", "boolean"),
];

fn typed(node: &mut Value) {
    if node["kind"] == "field_ref" {
        let found = COLUMNS.iter().find(|(name, _)| node["name"] == *name);
        node["data_type"] = json!(found.map_or("unknown", |(_, kind)| *kind));
    }
    for child in node["children"].as_array_mut().unwrap() {
        typed(child);
    }
}

fn parsed(formula: &str) -> Value {
    let request = json!({"protocol": dataviz_tableau_formula::PROTOCOL, "formula": formula});
    let answer: Value =
        serde_json::from_slice(&execute_bytes(&serde_json::to_vec(&request).unwrap())).unwrap();
    assert_eq!(answer["status"], "ok", "{formula}");
    let mut expression = answer["expression"].clone();
    typed(&mut expression);
    expression
}

#[test]
fn text_dates_check_the_rendered_value_before_accepting_a_date() {
    let (table, notes) = exported(&[
        ("Start".into(), parsed("DATE([s] + ', 2020')")),
        ("Stamp".into(), parsed("DATETIME([s])")),
        ("Written".into(), parsed("DATEPARSE('MM/dd/yyyy',[s])")),
    ]);
    assert!(!notes.iter().any(|n| n.contains("BLANK")), "{notes:?}");
    for part in [
        "d-MMM, yyyy",
        "MM/dd/yyyy",
        "yyyy-MM-dd HH:nn:ss",
        "EXACT(LOWER(FORMAT",
        "IFERROR(",
    ] {
        assert!(table.contains(part), "{part}");
    }
    assert!(!table.contains("DATEVALUE("));
    assert!(!table.contains("GENERATESERIES"));
    assert_eq!(table.matches("VAR __mon =").count(), 4);
    assert_eq!(table.matches("TRIM(__source)").count(), 4);
    assert!(table.contains("dd-MMM, yyyy"));
    assert!(table.contains("__dt >= DATE(1900, 3, 1)"));
    let (strict, _) = exported(&[("Strict".into(), parsed("DATEPARSE('d-MMM, yyyy',[s])"))]);
    assert!(!strict.contains("TRIM("));
    assert!(!strict.contains("dd-MMM, yyyy"));
}

fn on_one_line(name: &str, expression: &Value) -> String {
    let request = json!({
        "protocol": PROTOCOL,
        "operation": "expression_to_dax",
        "default_entity": "T",
        "expression": expression,
    });
    let answer = process_request(&serde_json::to_vec(&request).unwrap()).unwrap();
    format!("\n\tcolumn '{name}' = {}", answer["dax"].as_str().unwrap())
}

fn exported(expressions: &[(String, Value)]) -> (String, Vec<String>) {
    let mut fields: Vec<Value> = COLUMNS
        .iter()
        .map(|(name, kind)| json!({"name": name, "data_type": kind}))
        .collect();
    for (name, expression) in expressions {
        fields.push(json!({"name": name, "data_type": "decimal", "expression": expression}));
    }
    let names: Vec<&str> = COLUMNS.iter().map(|(name, _)| *name).collect();
    let request = json!({
        "protocol": PROTOCOL,
        "operation": "build_project",
        "model": {
            "schema_version": "2.0.0",
            "name": "m",
            "entities": [{"name": "T", "fields": fields}],
        },
        "datasets": {"T": {"name": "T", "columns": names, "rows": []}},
    });
    let output = process_request(&serde_json::to_vec(&request).unwrap()).unwrap();
    let mut table = output["project"]["files"]
        .as_array()
        .unwrap()
        .iter()
        .find(|file| file["relative_path"] == "m.SemanticModel/definition/tables/T.tmdl")
        .unwrap()["content"]
        .as_str()
        .unwrap()
        .to_owned();
    for (name, expression) in expressions {
        table.push_str(&on_one_line(name, expression));
    }
    let notes = output["project"]["approximations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|note| note["detail"].as_str().unwrap().to_owned())
        .collect();
    (table, notes)
}

fn assert_exports(cases: &[(&str, &str)]) -> Vec<String> {
    let expressions: Vec<(String, Value)> = cases
        .iter()
        .enumerate()
        .map(|(index, (formula, _))| (format!("Case {index}"), parsed(formula)))
        .collect();
    let (table, notes) = exported(&expressions);
    for (index, (formula, expected)) in cases.iter().enumerate() {
        let declaration = format!("\tcolumn 'Case {index}' = {expected}");
        assert!(
            table.lines().any(|line| line == declaration),
            "{formula}: missing {declaration:?} in\n{table}"
        );
    }
    notes
}

#[test]
fn dates_are_moved_by_whole_units() {
    let notes = assert_exports(&[
        (
            "DATEADD('day', 3, [d])",
            "IF(ISBLANK('T'[d]), BLANK(), 'T'[d] + 3)",
        ),
        (
            "DATEADD('day', -3, [t])",
            "IF(ISBLANK('T'[t]), BLANK(), 'T'[t] + -3)",
        ),
        (
            "DATEADD('week', 2, [t])",
            "IF(ISBLANK('T'[t]), BLANK(), 'T'[t] + 7 * 2)",
        ),
        (
            "DATEADD('month', 1, [d])",
            "IF(ISBLANK('T'[d]), BLANK(), EDATE('T'[d], 1))",
        ),
        (
            "DATEADD('month', 1, [t])",
            "IF(ISBLANK('T'[t]), BLANK(), EDATE(DATE(YEAR('T'[t]), MONTH('T'[t]), DAY('T'[t])), 1) + ('T'[t] - DATE(YEAR('T'[t]), MONTH('T'[t]), DAY('T'[t]))))",
        ),
        (
            "DATEADD('quarter', 1, [d])",
            "(VAR __count0 = (1 * 3) RETURN IF(ISBLANK('T'[d]) || ISBLANK(__count0), BLANK(), EDATE('T'[d], __count0)))",
        ),
        (
            "DATEADD('year', [k], [d])",
            "(VAR __count0 = ('T'[k] * 12) RETURN IF(ISBLANK('T'[d]) || ISBLANK(__count0), BLANK(), EDATE('T'[d], __count0)))",
        ),
        (
            "DATEADD('day', [n], [d])",
            "IF(ISBLANK('T'[d]) || ISBLANK('T'[n]), BLANK(), 'T'[d] + TRUNC('T'[n]))",
        ),
        (
            "DATEADD('hour', 5, [t])",
            "IF(ISBLANK('T'[t]), BLANK(), 'T'[t] + 5 / 24)",
        ),
        (
            "DATEADD('month', 1, #2024-01-31#)",
            "(EDATE(DATE(2024, 1, 31), 1))",
        ),
        (
            "DATEADD('day', 1, DATEADD('day', 2, [d]))",
            "(VAR __date0 = IF(ISBLANK('T'[d]), BLANK(), 'T'[d] + 2) RETURN IF(ISBLANK(__date0), BLANK(), __date0 + 1))",
        ),
    ]);
    assert!(
        !notes.iter().any(|note| note.contains("date_add")),
        "{notes:?}"
    );
}

#[test]
fn dates_are_truncated_without_inventing_a_day_for_blanks() {
    assert_exports(&[
        (
            "DATETRUNC('year', [d])",
            "IF(ISBLANK('T'[d]), BLANK(), DATE(YEAR('T'[d]), 1, 1))",
        ),
        (
            "DATETRUNC('quarter', [t])",
            "IF(ISBLANK('T'[t]), BLANK(), DATE(YEAR('T'[t]), (QUARTER('T'[t]) - 1) * 3 + 1, 1))",
        ),
        (
            "DATETRUNC('month', [t])",
            "IF(ISBLANK('T'[t]), BLANK(), DATE(YEAR('T'[t]), MONTH('T'[t]), 1))",
        ),
        (
            "DATETRUNC('week', [t])",
            "IF(ISBLANK('T'[t]), BLANK(), DATE(YEAR('T'[t]), MONTH('T'[t]), DAY('T'[t])) - WEEKDAY('T'[t], 1) + 1)",
        ),
        (
            "DATETRUNC('week', [d], 'monday')",
            "IF(ISBLANK('T'[d]), BLANK(), DATE(YEAR('T'[d]), MONTH('T'[d]), DAY('T'[d])) - WEEKDAY('T'[d], 2) + 1)",
        ),
        (
            "DATETRUNC('day', [t])",
            "IF(ISBLANK('T'[t]), BLANK(), DATE(YEAR('T'[t]), MONTH('T'[t]), DAY('T'[t])))",
        ),
    ]);
}

#[test]
fn date_parts_of_a_blank_stay_blank() {
    assert_exports(&[
        (
            "DATEPART('year', [t])",
            "IF(ISBLANK('T'[t]), BLANK(), YEAR('T'[t]))",
        ),
        (
            "DATEPART('quarter', [t])",
            "IF(ISBLANK('T'[t]), BLANK(), QUARTER('T'[t]))",
        ),
        (
            "DATEPART('month', [t])",
            "IF(ISBLANK('T'[t]), BLANK(), MONTH('T'[t]))",
        ),
        (
            "DATEPART('day', [t])",
            "IF(ISBLANK('T'[t]), BLANK(), DAY('T'[t]))",
        ),
        (
            "DATEPART('hour', [t])",
            "IF(ISBLANK('T'[t]), BLANK(), HOUR('T'[t]))",
        ),
        (
            "DATEPART('minute', [t])",
            "IF(ISBLANK('T'[t]), BLANK(), MINUTE('T'[t]))",
        ),
        (
            "DATEPART('second', [t])",
            "IF(ISBLANK('T'[t]), BLANK(), SECOND('T'[t]))",
        ),
        ("YEAR([d])", "IF(ISBLANK('T'[d]), BLANK(), YEAR('T'[d]))"),
        ("YEAR(#2024-01-31#)", "YEAR(DATE(2024, 1, 31))"),
        (
            "MONTH(DATEADD('day', 1, [d]))",
            "(VAR __date0 = IF(ISBLANK('T'[d]), BLANK(), 'T'[d] + 1) RETURN IF(ISBLANK(__date0), BLANK(), MONTH(__date0)))",
        ),
    ]);
}

#[test]
fn text_of_a_blank_stays_blank() {
    assert_exports(&[
        (
            "STR([n])",
            "IF(ISBLANK('T'[n]), BLANK(), FORMAT('T'[n], \"\"))",
        ),
        ("STR(5)", "FORMAT(5, \"\")"),
        (
            "STR(YEAR([d]))",
            "(VAR __value0 = IF(ISBLANK('T'[d]), BLANK(), YEAR('T'[d])) RETURN IF(ISBLANK(__value0), BLANK(), FORMAT(__value0, \"\")))",
        ),
        (
            "ISNULL(STR([n]))",
            "ISBLANK(IF(ISBLANK('T'[n]), BLANK(), FORMAT('T'[n], \"\")))",
        ),
    ]);
}

#[test]
fn date_differences_count_the_units_tableau_counts() {
    let week = |column: &str| {
        format!(
            "IF(ISBLANK('T'[{column}]), BLANK(), DATE(YEAR('T'[{column}]), MONTH('T'[{column}]), DAY('T'[{column}])) - WEEKDAY('T'[{column}], 1) + 1)"
        )
    };
    let weeks = format!(
        "(VAR __value0 = DIVIDE((VAR __start2 = {} VAR __end2 = {} RETURN IF(ISBLANK(__start2) || ISBLANK(__end2), BLANK(), DATEDIFF(__start2, __end2, DAY))), 7) RETURN IF(ISBLANK(__value0), BLANK(), TRUNC(__value0)))",
        week("d"),
        week("t")
    );
    let notes = assert_exports(&[
        (
            "DATEDIFF('day', [d], [t])",
            "IF(ISBLANK('T'[d]) || ISBLANK('T'[t]), BLANK(), DATEDIFF('T'[d], 'T'[t], DAY))",
        ),
        ("DATEDIFF('week', [d], [t])", weeks.as_str()),
        (
            "DATEDIFF('month', [d], [e])",
            "IF(ISBLANK('T'[d]) || ISBLANK('T'[e]), BLANK(), DATEDIFF('T'[d], 'T'[e], MONTH))",
        ),
        (
            "DATEDIFF('quarter', [t], [u])",
            "IF(ISBLANK('T'[t]) || ISBLANK('T'[u]), BLANK(), DATEDIFF('T'[t], 'T'[u], QUARTER))",
        ),
        (
            "DATEDIFF('year', #2024-01-31#, [t])",
            "IF(ISBLANK('T'[t]), BLANK(), DATEDIFF(DATE(2024, 1, 31), 'T'[t], YEAR))",
        ),
        (
            "DATEPART('weekday', [t])",
            "IF(ISBLANK('T'[t]), BLANK(), WEEKDAY('T'[t], 1))",
        ),
        (
            "YEAR([d]) + 1",
            "(VAR __left0 = IF(ISBLANK('T'[d]), BLANK(), YEAR('T'[d])) RETURN IF(ISBLANK(__left0), BLANK(), __left0 + 1))",
        ),
        (
            "(YEAR([e]) - YEAR([d])) * 12 + (MONTH([e]) - MONTH([t]))",
            "(VAR __left0 = (IF(ISBLANK('T'[d]) || ISBLANK('T'[e]), BLANK(), DATEDIFF('T'[d], 'T'[e], YEAR)) * 12) VAR __right0 = (VAR __left1 = IF(ISBLANK('T'[e]), BLANK(), MONTH('T'[e])) VAR __right1 = IF(ISBLANK('T'[t]), BLANK(), MONTH('T'[t])) RETURN IF(ISBLANK(__left1) || ISBLANK(__right1), BLANK(), __left1 - __right1)) RETURN IF(ISBLANK(__left0) || ISBLANK(__right0), BLANK(), __left0 + __right0))",
        ),
    ]);
    assert!(
        !notes.iter().any(|note| note.contains("date_diff")),
        "{notes:?}"
    );
}

#[test]
fn elapsed_days_between_moments_are_floored_instead_of_counting_midnights() {
    let (table, _) = exported(&[
        (
            "Moments".to_owned(),
            json!({"kind": "func", "name": "date_diff", "children": [
                {"kind": "field_ref", "name": "t", "data_type": "datetime"},
                {"kind": "field_ref", "name": "u", "data_type": "datetime"},
            ]}),
        ),
        (
            "Dates".to_owned(),
            json!({"kind": "func", "name": "date_diff", "children": [
                {"kind": "field_ref", "name": "d", "data_type": "date"},
                {"kind": "field_ref", "name": "e", "data_type": "date"},
            ]}),
        ),
    ]);
    for declaration in [
        "\tcolumn 'Moments' = IF(ISBLANK('T'[t]) || ISBLANK('T'[u]), BLANK(), INT(ROUND('T'[u] - 'T'[t], 8)))",
        "\tcolumn 'Dates' = IF(ISBLANK('T'[d]) || ISBLANK('T'[e]), BLANK(), DATEDIFF('T'[d], 'T'[e], DAY))",
    ] {
        assert!(
            table.lines().any(|line| line == declaration),
            "missing {declaration:?} in\n{table}"
        );
    }
}

#[test]
fn int_truncates_numbers_and_rounds_text() {
    let residue = ('0'..='9').fold("__digits0".to_owned(), |inner, digit| {
        format!("SUBSTITUTE({inner}, \"{digit}\", \"\")")
    });
    let text = format!(
        "(VAR __text0 = TRIM('T'[s]) VAR __size0 = IF(LEFT(__text0, 1) IN {{\"-\", \"+\"}}, MID(__text0, 2, LEN(__text0)), __text0) VAR __dot0 = FIND(\".\", __size0 & \".\") VAR __whole0 = LEFT(__size0, __dot0 - 1) VAR __rest0 = MID(__size0, __dot0 + 1, LEN(__size0) + 1) VAR __digits0 = __whole0 & __rest0 RETURN IF(__digits0 = \"\" || {residue} <> \"\", BLANK(), IF(LEFT(__text0, 1) = \"-\", -1, 1) * (VALUE(\"0\" & __whole0) + IF(LEFT(__rest0, 1) >= \"5\", 1, 0))))"
    );
    let notes = assert_exports(&[
        ("INT([n])", "IF(ISBLANK('T'[n]), BLANK(), TRUNC('T'[n]))"),
        ("INT(-1.9)", "(TRUNC(-1.9))"),
        ("INT(NULL)", "BLANK()"),
        (
            "INT([n] / [k])",
            "(VAR __value0 = DIVIDE('T'[n], 'T'[k]) RETURN IF(ISBLANK(__value0), BLANK(), TRUNC(__value0)))",
        ),
        (
            "INT(ISNULL([n]))",
            "(VAR __value0 = ISBLANK('T'[n]) RETURN IF(ISBLANK(__value0), BLANK(), IF(__value0, 1, 0)))",
        ),
        ("INT([b])", "IF(ISBLANK('T'[b]), BLANK(), IF('T'[b], 1, 0))"),
        ("INT([s])", text.as_str()),
    ]);
    let exponents = "to_integer de texto: la notación exponencial se exporta como BLANK";
    assert!(
        notes.iter().any(|note| note.contains(exponents)),
        "{notes:?}"
    );
}

#[test]
fn conditional_remainder_keeps_truncation_and_a_blank_fallback() {
    let formula = "IF INT([n]) % 5 != 0 THEN [n] END";
    let (table, notes) = exported(&[("Filtered".into(), parsed(formula))]);
    assert_eq!(notes, exported(&[]).1);
    for part in [
        "TRUNC('T'[n])",
        "SIGN(__dividend",
        "MOD(ABS(__dividend",
        "ABS(5)",
        ", 'T'[n], BLANK())",
    ] {
        assert!(table.contains(part), "{table}");
    }
}

#[test]
fn conversions_without_a_faithful_form_stay_out_with_a_note() {
    for (formula, name) in [
        ("DATEPART('year', [s])", "year"),
        ("DATETRUNC('month', [s])", "date_trunc"),
        ("INT([unlisted])", "to_integer"),
        ("INT([d])", "to_integer"),
        ("DATEADD('hour', 1, [d])", "date_add"),
        ("DATEADD('day', 1, [s])", "date_add"),
        ("DATEDIFF('year', [s], [d])", "date_diff"),
    ] {
        let notes = assert_exports(&[(formula, "BLANK()")]);
        let expected = format!("{name} no tiene equivalente DAX nativo; se emite BLANK explícito");
        assert!(
            notes.iter().any(|note| note.contains(&expected)),
            "{formula}: {notes:?}"
        );
    }
}

fn field(name: &str, kind: &str) -> Value {
    json!({"kind": "field_ref", "name": name, "data_type": kind})
}

fn literal(value: Value) -> Value {
    json!({"kind": "literal", "value": value})
}

fn joined(op: &str, left: &Value, right: &Value) -> Value {
    json!({"kind": "binary", "op": op, "children": [left, right]})
}

fn negated(inner: &Value) -> Value {
    json!({"kind": "unary", "op": "not", "children": [inner]})
}

fn chosen(test: &Value, yes: &Value, no: &Value) -> Value {
    json!({"kind": "conditional", "children": [test, yes, no]})
}

fn assert_declared(cases: Vec<(Value, &str)>) {
    let (expressions, expected): (Vec<_>, Vec<_>) = cases
        .into_iter()
        .enumerate()
        .map(|(index, (source, expected))| ((format!("Case {index}"), source), expected))
        .unzip();
    let (table, _) = exported(&expressions);
    for ((name, _), expected) in expressions.iter().zip(expected) {
        let declaration = format!("\tcolumn '{name}' = {expected}");
        assert!(
            table.lines().any(|line| line == declaration),
            "missing {declaration:?} in\n{table}"
        );
    }
}

#[test]
fn null_checks_around_operands_keep_the_converted_shapes() {
    let null = literal(Value::Null);
    let (start, end) = (field("d", "date"), field("e", "date"));
    let number = field("n", "decimal");
    let either = joined(
        "or",
        &joined("eq", &start, &null),
        &joined("eq", &end, &null),
    );
    let days = parsed("DATEDIFF('day', [d], [e])");
    let compared = joined("gt", &days, &literal(json!(5)));
    let larger = joined("gt", &number, &literal(json!(2)));
    let tested = chosen(&joined("eq", &number, &null), &null, &larger);
    assert_declared(vec![
        (
            chosen(&either, &null, &compared),
            "IF((ISBLANK('T'[d]) || ISBLANK('T'[e])), BLANK(), (IF(ISBLANK('T'[d]) || ISBLANK('T'[e]), BLANK(), DATEDIFF('T'[d], 'T'[e], DAY)) > 5))",
        ),
        (
            json!({"kind": "func", "name": "to_integer", "children": [tested]}),
            "(VAR __value0 = IF(ISBLANK('T'[n]), BLANK(), ('T'[n] > 2)) RETURN IF(ISBLANK(__value0), BLANK(), IF(__value0, 1, 0)))",
        ),
    ]);
}

#[test]
fn operators_treat_blanks_zeros_and_case_like_the_engine() {
    let (number, whole, words) = (
        field("n", "decimal"),
        field("k", "integer"),
        field("s", "string"),
    );
    let west = literal(json!("west"));
    let mut folded = joined("eq", &words, &west);
    folded["data_type"] = json!("string");
    let counted = json!({"kind": "agg", "name": "count", "children": [whole]});
    let blank = |child: &Value| json!({"kind": "func", "name": "is_blank", "children": [child]});
    assert_declared(vec![
        (
            joined("mod", &number, &whole),
            "IF(ISBLANK('T'[n]) || ISBLANK('T'[k]), BLANK(), IF('T'[k] = 0, BLANK(), SIGN('T'[n]) * MOD(ABS('T'[n]), ABS('T'[k]))))",
        ),
        (joined("div", &number, &whole), "DIVIDE('T'[n], 'T'[k])"),
        (
            joined("sub", &number, &whole),
            "IF(ISBLANK('T'[n]) || ISBLANK('T'[k]), BLANK(), 'T'[n] - 'T'[k])",
        ),
        (joined("mul", &number, &whole), "('T'[n] * 'T'[k])"),
        (
            joined("concat", &words, &west),
            "IF(ISBLANK('T'[s]), BLANK(), 'T'[s] & \"west\")",
        ),
        (joined("eq", &number, &literal(json!(0))), "('T'[n] == 0)"),
        (
            joined("ne", &number, &literal(json!(0))),
            "NOT ('T'[n] == 0)",
        ),
        (joined("eq", &number, &literal(json!(5))), "('T'[n] = 5)"),
        (
            joined("eq", &counted, &literal(json!(0))),
            "(COUNT('T'[k]) = 0)",
        ),
        (joined("eq", &words, &west), "EXACT('T'[s], \"west\")"),
        (joined("ne", &words, &west), "NOT EXACT('T'[s], \"west\")"),
        (
            joined("eq", &words, &literal(json!(""))),
            "('T'[s] == \"\")",
        ),
        (folded, "('T'[s] = \"west\")"),
        (
            joined("lt", &number, &literal(json!(100))),
            "IF(ISBLANK('T'[n]), BLANK(), 'T'[n] < 100)",
        ),
        (
            joined("gt", &literal(json!(100)), &number),
            "IF(ISBLANK('T'[n]), BLANK(), 100 > 'T'[n])",
        ),
        (joined("lt", &literal(json!(0)), &number), "(0 < 'T'[n])"),
        (blank(&words), "('T'[s] = \"\")"),
        (blank(&number), "ISBLANK('T'[n])"),
    ]);
}

#[test]
fn calculated_text_uses_delimiter_positions_and_reports_unsupported_formulas() {
    let call = |name: &str, pattern: &str, last: Value| {
        json!({"kind":"func","name":name,
        "children":[field("s","string"),literal(json!(pattern)),literal(last)]})
    };
    let (table, notes) = exported(&[
        (
            "Capture".into(),
            call("regexp_extract", r"([^\|]*)\|([^\|]*)\|([^\|]*)", json!(1)),
        ),
        ("Keep".into(), call("regexp_replace", r"[^\|]", json!(""))),
        ("Part".into(), call("split", "::", json!(2))),
        ("Other".into(), call("regexp_extract", "(.*)", json!(1))),
        (
            "Frozen".into(),
            json!({"kind":"set_membership","name":"S","entity":"s","value":["a"]}),
        ),
        (
            "Cast".into(),
            json!({"kind":"func","name":"cast","children":[field("n","decimal")]}),
        ),
    ]);
    assert!(table.contains("VAR __sep0 = \"|\""));
    assert!(table.contains("ISBLANK(__src0) || __pos0_2 = 0, BLANK(), MID(__src0, 1,"));
    assert!(table.contains("REPT(\"|\", LEN(__src0) - LEN(SUBSTITUTE(__src0, \"|\", \"\")))"));
    assert!(table.contains("VAR __sep0 = \"::\""));
    assert!(table.contains("MID(__src0, __pos0_1 + LEN(__sep0),"));
    assert!(!table.contains("PATHITEM"));
    assert!(table.contains("column 'Other' = BLANK()"));
    assert!(table.contains("column 'Cast' = 'T'[n]"));
    assert!(notes.iter().any(|n| n.contains("regexp_extract")));
    assert!(
        notes
            .iter()
            .any(|n| n.contains("exported with an approximate formula"))
    );
    assert!(
        notes
            .iter()
            .any(|n| n.contains("exported with a blank in its formula"))
    );
}

#[test]
fn values_outside_a_set_are_false_instead_of_unknown() {
    let set = |members: Value| json!({"kind": "set_membership", "name": "S", "entity": "s", "value": members});
    assert_declared(vec![
        (set(json!(["E"])), "IF([s] IN {\"E\"}, TRUE(), FALSE())"),
        (
            negated(&set(json!(["E"]))),
            "NOT IF([s] IN {\"E\"}, TRUE(), FALSE())",
        ),
        (set(json!([])), "FALSE()"),
        (negated(&set(json!([]))), "NOT FALSE()"),
    ]);
}

fn keeps_case_variants(expression: &Value) -> bool {
    let request = json!({
        "protocol": PROTOCOL,
        "operation": "build_project",
        "model": {
            "schema_version": "2.0.0",
            "name": "m",
            "entities": [{"name": "T", "fields": [
                {"name": "s", "data_type": "string"},
                {"name": "Label", "data_type": "string", "expression": expression},
            ]}],
        },
        "datasets": {"T": {"name": "T", "columns": ["s"], "rows": [["Ab"], ["AB"], ["x"], [null]]}},
        "presentation": {
            "schema_version": "1.0.0",
            "pages": [{"page_id": "p", "name": "Page", "visuals": [{
                "visual_id": "v",
                "intent": "table",
                "bindings": [{"binding_id": "b", "field_name": "Label", "role": "x_axis"}],
            }]}],
        },
    });
    let output = process_request(&serde_json::to_vec(&request).unwrap()).unwrap();
    output["project"]["files"]
        .as_array()
        .unwrap()
        .iter()
        .any(|file| {
            file["content"]
                .as_str()
                .unwrap()
                .contains("PBI_Bridge_CaseOriginal = \"Label\"")
        })
}

#[test]
fn calculated_text_keeps_case_variants_behind_three_valued_conditions() {
    let formula = "IF [s] <> 'x' THEN [s] ELSE 'other' END";
    assert!(keeps_case_variants(&parsed(formula)), "{formula}");
    let source = field("s", "string");
    let other = literal(json!("other"));
    let null = literal(Value::Null);
    let (yes, no) = (literal(json!(true)), literal(json!(false)));
    let present = joined("ne", &source, &null);
    let different = joined("ne", &source, &literal(json!("x")));
    assert!(keeps_case_variants(&chosen(
        &joined("and", &present, &different),
        &source,
        &other
    )));
    for (test, holds) in [
        (joined("and", &yes, &yes), true),
        (joined("and", &yes, &null), false),
        (joined("and", &null, &no), false),
        (joined("or", &null, &yes), true),
        (joined("or", &no, &null), false),
        (joined("or", &no, &no), false),
        (negated(&no), true),
        (negated(&yes), false),
        (negated(&null), true),
        (negated(&joined("and", &null, &no)), true),
        (null.clone(), false),
    ] {
        assert_eq!(
            keeps_case_variants(&chosen(&test, &source, &other)),
            holds,
            "{test}"
        );
        assert_eq!(
            keeps_case_variants(&chosen(&test, &other, &source)),
            !holds,
            "{test}"
        );
    }
}

fn translated(expression: &Value) -> Value {
    let request = json!({"protocol":PROTOCOL,"operation":"expression_to_dax","default_entity":"T","expression":expression});
    process_request(&serde_json::to_vec(&request).unwrap()).unwrap()
}

#[test]
fn conditions_without_a_column_are_not_written_as_filters() {
    let amount = json!({"kind":"agg","name":"sum","children":[field("n","decimal")]});
    let chosen = json!({"kind":"binary","op":"eq","children":[
        {"kind":"parameter_ref","name":"p"}, literal(json!(1))
    ]});
    let positive =
        json!({"kind":"binary","op":"gt","children":[field("n","decimal"),literal(json!(0))]});
    for (conditions, expected) in [
        (vec![literal(json!(true))], "SUM('T'[n])"),
        (vec![chosen.clone()], "IF(([p] = 1), SUM('T'[n]), BLANK())"),
        (
            vec![positive.clone(), literal(json!(true))],
            "CALCULATE(SUM('T'[n]), ('T'[n] > 0))",
        ),
        (
            vec![chosen, positive],
            "IF(([p] = 1), CALCULATE(SUM('T'[n]), ('T'[n] > 0)), BLANK())",
        ),
    ] {
        let mut children = vec![amount.clone()];
        children.extend(conditions.iter().cloned());
        let modified = json!({"kind":"modify","children":children});
        assert_eq!(translated(&modified)["dax"], expected);
        if let [condition] = conditions.as_slice() {
            let filtered =
                json!({"kind":"agg","name":"sum","children":[field("n","decimal"),condition]});
            assert_eq!(translated(&filtered)["dax"], expected);
        }
    }
}

#[test]
fn grain_and_lookup_respect_the_query_context() {
    let amount = json!({"kind":"agg","name":"sum","children":[field("n","decimal")]});
    let finer = json!({"kind":"lod","name":"include","children":[amount,field("s","string")]});
    for (expr, expected, warned) in [
        (
            json!({"kind":"lod","name":"exclude","children":[amount]}),
            "SUM('T'[n])",
            false,
        ),
        (
            json!({"kind":"agg","name":"avg","children":[finer]}),
            "AVERAGEX(SUMMARIZE('T', 'T'[s]), CALCULATE(SUM('T'[n])))",
            false,
        ),
        (
            json!({"kind":"window","name":"lookup","children":[amount]}),
            "SUM('T'[n])",
            false,
        ),
        (
            json!({"kind":"window","name":"lookup","children":[amount,literal(json!(1))]}),
            "BLANK()",
            true,
        ),
        (
            json!({"kind":"modify","name":"sum_values","children":[amount,field("s","string")]}),
            "SUMX(VALUES('T'[s]), CALCULATE(SUM('T'[n])))",
            false,
        ),
        (
            json!({"kind":"modify","name":"sum_values","children":[{"kind":"measure_ref","name":"m"},field("s","string")]}),
            "SUMX(VALUES('T'[s]), [m])",
            false,
        ),
    ] {
        let output = translated(&expr);
        assert_eq!(output["dax"], expected);
        assert_eq!(!output["notes"].as_array().unwrap().is_empty(), warned);
    }
}

#[test]
fn rounding_settles_ties_like_the_viewer() {
    let rounded = |kind: &str, op: &str, digits: Value| {
        let mut children =
            vec![json!({"kind": "field_ref", "entity": "T", "name": "n", "data_type": kind})];
        if !digits.is_null() {
            children.push(json!({"kind": "literal", "value": digits}));
        }
        let request = json!({
            "protocol": PROTOCOL,
            "operation": "expression_to_dax",
            "default_entity": "T",
            "expression": {"kind": "func", "name": "round", "op": op, "children": children},
        });
        let output = process_request(&serde_json::to_vec(&request).unwrap()).unwrap();
        output["dax"].as_str().unwrap().to_owned()
    };
    let even = |scaled: &str, restored: &str| {
        format!(
            "IF(ISBLANK('T'[n]), BLANK(), (VAR __scaled0 = {scaled} RETURN IF(ABS(__scaled0) >= 4503599627370496, 'T'[n], VAR __whole0 = INT(__scaled0) VAR __rest0 = __scaled0 - __whole0 RETURN (__whole0 + IF(__rest0 > 0.5 || (__rest0 = 0.5 && MOD(__whole0, 2) = 1), 1, 0)){restored})))"
        )
    };
    assert_eq!(
        rounded("decimal", "", json!(2)),
        even("'T'[n] * 100", " / 100")
    );
    assert_eq!(
        rounded("decimal", "", json!(-1)),
        even("'T'[n] / 10", " * 10")
    );
    assert_eq!(rounded("decimal", "", json!(null)), even("'T'[n]", ""));
    assert_eq!(rounded("decimal", "away", json!(2)), "ROUND('T'[n], 2)");
    assert_eq!(rounded("integer", "", json!(2)), "ROUND('T'[n], 2)");
    assert_eq!(
        rounded("integer", "", json!(-1)),
        even("'T'[n] / 10", " * 10")
    );
}

#[test]
fn a_count_that_skips_repeated_values_keeps_doing_so_in_dax() {
    for (distinct, expected) in [
        (true, "DISTINCTCOUNTNOBLANK('T'[s])"),
        (false, "COUNT('T'[s])"),
    ] {
        let request = json!({
            "protocol": PROTOCOL,
            "operation": "expression_to_dax",
            "default_entity": "T",
            "expression": {"kind": "agg", "name": "count", "distinct": distinct,
                "children": [{"kind": "field_ref", "entity": "T", "name": "s"}]},
        });
        let output = process_request(&serde_json::to_vec(&request).unwrap()).unwrap();
        assert_eq!(output["dax"], expected);
    }
}

fn modified(name: &str, entity: &str, op: &str, children: Vec<Value>) -> Value {
    json!({"kind": "modify", "name": name, "entity": entity, "op": op, "children": children})
}

fn column(table: &str, name: &str) -> Value {
    json!({"kind": "field_ref", "name": name, "entity": table})
}

fn last_with_value(rows: &Value) -> Value {
    let null = literal(Value::Null);
    let sales = json!({"kind": "measure_ref", "name": "Sales"});
    let year = column("Years", "Year");
    let over = |name: &str, shown: Value| {
        let shown = chosen(&joined("eq", &sales, &null), &null, &shown);
        modified(name, "", "", vec![shown, rows.clone()])
    };
    let last = over(
        "max_values",
        modified("row_value", "", "", vec![year.clone()]),
    );
    let found = over("sum_values", literal(json!(1)));
    let nothing = chosen(
        &joined("eq", &found, &null),
        &literal(json!(false)),
        &modified("unavailable", "", "", vec![null.clone()]),
    );
    let test = chosen(
        &joined("eq", &last, &null),
        &nothing,
        &joined("eq", &year, &last),
    );
    modified("replace_filter", "", "", vec![sales.clone(), test])
}

#[test]
fn filters_from_other_tables_and_last_rows_with_a_value_are_written() {
    let sales = json!({"kind": "measure_ref", "name": "Sales"});
    let year = column("Years", "Year");
    let among = modified(
        "among_values",
        "",
        "",
        vec![year.clone(), column("Shown", "Year")],
    );
    let filtered = modified("is_filtered", "", "", vec![year.clone()]);
    let crossed = modified("is_cross_filtered", "", "", vec![year.clone()]);
    let unavailable = modified("unavailable", "", "", vec![literal(Value::Null)]);
    let every = modified("table_values", "", "all", vec![year.clone()]);
    for (formula, expected) in [
        (
            modified("replace_filter", "", "", vec![sales.clone(), among]),
            "CALCULATE([Sales], TREATAS(VALUES('Shown'[Year]), 'Years'[Year]))".to_owned(),
        ),
        (
            chosen(&filtered, &unavailable, &sales),
            "IF(ISFILTERED('Years'[Year]), ERROR(\"This value has no exact result for blank or undefined arguments\"), [Sales])".to_owned(),
        ),
        (
            chosen(&crossed, &literal(json!(1)), &sales),
            "IF(ISCROSSFILTERED('Years'[Year]), 1, [Sales])".to_owned(),
        ),
        (last_with_value(&every), last_text("ALL")),
        (last_with_value(&year), last_text("VALUES")),
    ] {
        assert_eq!(on_one_line("x", &formula), format!("\n\tcolumn 'x' = {expected}"));
    }
}

fn last_text(rows: &str) -> String {
    let rows = format!("{rows}('Years'[Year])");
    format!(
        "(VAR __year_1 = MAXX({rows}, (VAR __row0x0 = 'Years'[Year] RETURN CALCULATE(IF(ISBLANK([Sales]), BLANK(), __row0x0)))) RETURN (VAR __outer0x0 = SUMX({rows}, CALCULATE(IF(ISBLANK([Sales]), BLANK(), 1))) RETURN CALCULATE([Sales], FILTER(ALL('Years'[Year]), IF(ISBLANK(__year_1), IF(ISBLANK(__outer0x0), FALSE, ERROR(\"This value has no exact result for blank or undefined arguments\")), ('Years'[Year] == __year_1))))))"
    )
}
