use serde_json::{Value, json};

fn parse(formula: &str) -> Option<Value> {
    let request = json!({"protocol":dataviz_tableau_formula::PROTOCOL,"formula":formula});
    let reply = dataviz_tableau_formula::execute_bytes(&serde_json::to_vec(&request).unwrap());
    let reply: Value = serde_json::from_slice(&reply).unwrap();
    (reply["status"] == "ok").then(|| reply["expression"].clone())
}

fn shown(node: &Value) -> String {
    let children: Vec<_> = node["children"]
        .as_array()
        .unwrap()
        .iter()
        .map(shown)
        .collect();
    match node["kind"].as_str().unwrap() {
        "literal" if node["data_type"] == "unknown" => node["value"].to_string(),
        "literal" => format!("{}:{}", node["data_type"], node["value"]).replace('"', ""),
        "field_ref" => node["name"].as_str().unwrap().to_owned(),
        "conditional" => format!("if({})", children.join(",")),
        "binary" | "unary" => format!("{}({})", node["op"].as_str().unwrap(), children.join(",")),
        _ => format!("{}({})", node["name"].as_str().unwrap(), children.join(",")),
    }
}

#[test]
fn date_order_requires_a_locale_or_an_explicit_mask() {
    for locale in ["", "en", "en-GB", "fr_FR", "es"] {
        let req = json!({"protocol":dataviz_tableau_formula::PROTOCOL,"locale":locale,"formula":"DATEPARSE('d-MMM-yyyy',[s])"});
        let reply = dataviz_tableau_formula::execute_bytes(&serde_json::to_vec(&req).unwrap());
        let reply: Value = serde_json::from_slice(&reply).unwrap();
        if matches!(locale, "fr_FR" | "es") {
            assert_eq!(reply["code"], "unsupported_date_format");
        } else {
            assert_eq!(reply["status"], "ok");
        }
    }
    for (locale, mode) in [("en-US", "auto_mdy"), ("en_GB", "auto_dmy"), ("en", "auto")] {
        let req = json!({"protocol":dataviz_tableau_formula::PROTOCOL,"locale":locale,"formula":"DATE([s])"});
        let reply = dataviz_tableau_formula::execute_bytes(&serde_json::to_vec(&req).unwrap());
        let reply: Value = serde_json::from_slice(&reply).unwrap();
        assert_eq!(reply["expression"]["children"][1]["value"], mode);
    }
    let req =
        json!({"protocol":dataviz_tableau_formula::PROTOCOL,"formula":"DATEPARSE('yy-M-d',[s])"});
    let reply = dataviz_tableau_formula::execute_bytes(&serde_json::to_vec(&req).unwrap());
    let reply: Value = serde_json::from_slice(&reply).unwrap();
    assert_eq!(reply["code"], "unsupported_date_format");
}

#[test]
fn remainder_preserves_both_operands() {
    assert_eq!(shown(&parse("-7 % 5 + 1").unwrap()), "add(mod(-7,5),1)");
    let expression = parse("IF INT([Profit]) % 5 != 0 THEN [Profit] END").unwrap();
    assert_eq!(expression["kind"], "conditional");
    assert_eq!(expression["children"][1]["name"], "Profit");
    assert!(expression["children"][2]["value"].is_null());
}

#[test]
fn dates_texts_and_row_extremes_have_neutral_shapes() {
    for (formula, expected) in [
        (
            "[d] >= #2018-05-01#",
            "if(eq(d,null),null,ge(d,date:2018-05-01))",
        ),
        (
            "DATEDIFF('day',[d],TODAY())",
            r#"date_diff(date_trunc(d,"day"),date_trunc(today(),"day"))"#,
        ),
        (
            "DATEDIFF('month',[a],[b])",
            "add(mul(sub(year(b),year(a)),12),sub(month(b),month(a)))",
        ),
        (
            "DATEADD('quarter',2,[d])",
            r#"date_add(d,"months",mul(2,3))"#,
        ),
        ("DATEPART('hour',[d])", "hour(d)"),
        (
            "STARTSWITH([t],'ab')",
            r#"if(eq(t,null),null,eq(substring(t,0,2),"ab"))"#,
        ),
        ("RIGHT([t],3)", "substring(t,sub(length(t),3),3)"),
        ("MID([t],2,4)", "substring(t,1,4)"),
        ("'n: ' + STR([n])", r#"concat("n: ",to_string(n))"#),
        ("[a] + [b]", "add(a,b)"),
        ("1 + IF [a] THEN 2 ELSE 3 END", "add(1,if(a,2,3))"),
        ("MAX([a],[b])", "if(ge(a,b),a,if(lt(a,b),b,null))"),
        ("MAX([a])", "max(a)"),
        ("[a] == 1", "if(eq(a,null),null,eq(a,1))"),
        (
            "NOT [a] = 1 AND [b]",
            "if(and(and(ne(a,null),not(eq(a,1))),b),boolean:true,if(or(eq(a,1),and(ne(b,null),not(b))),boolean:false,null))",
        ),
        (
            "[a] = NOT [b]",
            "if(or(eq(a,null),eq(if(eq(b,null),null,not(b)),null)),null,eq(a,if(eq(b,null),null,not(b))))",
        ),
        (
            "NOT [a] IN ('x', 'y', 'z')",
            r#"if(eq(a,null),null,not(or(or(eq(a,"x"),eq(a,"y")),eq(a,"z"))))"#,
        ),
        ("DATE([d])", r#"parse_date(d,"auto")"#),
        ("DATETIME([s])", r#"parse_datetime(s,"auto")"#),
        (
            "DATEPARSE('MM/dd/yyyy',[s])",
            r#"parse_datetime(s,"MM/dd/yyyy")"#,
        ),
        ("{MAX([a])}", "fixed(max(a))"),
        ("{FIXED [b] : MAX([a])}", "fixed(max(a),b)"),
        ("{FIXED : MAX([a])}", "fixed(max(a))"),
        (
            "{ FIXED [b], MONTH([d]), YEAR([d]) : MAX([a]) }",
            "fixed(max(a),b,month(d),year(d))",
        ),
    ] {
        assert_eq!(
            parse(formula).as_ref().map(shown).as_deref(),
            Some(expected),
            "{formula}"
        );
    }
    for formula in [
        "#soon#",
        "SUM([a],[b])",
        "DATEDIFF('day',[a])",
        "#2018-05-01",
        "[a] IN ()",
        "[a] IN ('x', NULL)",
        "DATEPARSE([format], [d])",
        "[a] /* open",
    ] {
        assert_eq!(parse(formula), None, "{formula}");
    }
}

#[test]
fn conditions_keep_three_valued_logic() {
    for (formula, expected) in [
        ("IF [a] = 'x' THEN 1 END", r#"if(eq(a,"x"),1,null)"#),
        ("IF [a] > 5 THEN 1 END", "if(gt(a,5),1,null)"),
        (
            "IF [a] < 5 THEN 1 END",
            "if(and(ne(a,null),lt(a,5)),1,null)",
        ),
        (
            "IF 5 > [a] THEN 1 END",
            "if(and(ne(a,null),gt(5,a)),1,null)",
        ),
        (
            "IF [a] = 0 THEN 1 END",
            "if(and(ne(a,null),eq(a,0)),1,null)",
        ),
        (
            "IF [a] <> 'x' THEN 1 END",
            r#"if(and(ne(a,null),ne(a,"x")),1,null)"#,
        ),
        (
            "IF NOT [a] > 1 THEN 1 END",
            "if(and(ne(a,null),not(gt(a,1))),1,null)",
        ),
        (
            "IF NOT ([a] = 1 OR [b]) THEN 1 END",
            "if(and(and(ne(a,null),not(eq(a,1))),and(ne(b,null),not(b))),1,null)",
        ),
        (
            "IF [a] = [b] THEN 1 END",
            "if(and(ne(a,null),and(ne(b,null),eq(a,b))),1,null)",
        ),
        ("IF [a] = NULL THEN 1 END", "if(boolean:false,1,null)"),
        (
            "CASE [a] WHEN NULL THEN 1 ELSE 2 END",
            "if(boolean:false,1,2)",
        ),
        ("[a] = NULL", "null"),
        ("COUNT([a]) > 1", "gt(count(a),1)"),
        ("[Parameters].[P] = 1", "eq(P(),1)"),
        ("ISNULL([a]) OR [a] <> 1", "or(eq(a,null),ne(a,1))"),
        (
            "[a] < 5 AND NOT ISNULL([a])",
            "and(lt(a,5),not(eq(a,null)))",
        ),
        ("IIF([a] = 1, 2, 3)", "if(eq(a,null),null,if(eq(a,1),2,3))"),
        ("IIF([a] = NULL, 2, 3)", "null"),
        ("IIF([a], 2, 3, 4)", "if(eq(a,null),4,if(a,2,3))"),
        (
            "IIF([a] > 1 AND [b] = 2, 1, 2, 3)",
            "if(and(gt(a,1),eq(b,2)),1,if(or(and(ne(a,null),not(gt(a,1))),and(ne(b,null),not(eq(b,2)))),2,3))",
        ),
    ] {
        assert_eq!(
            parse(formula).as_ref().map(shown).as_deref(),
            Some(expected),
            "{formula}"
        );
    }
    for formula in ["IIF([a], 1)", "IIF([a], 1, 2, 3, 4)"] {
        assert_eq!(parse(formula), None, "{formula}");
    }
}

#[test]
fn comments_never_reach_into_texts_or_names() {
    for (formula, expected) in [
        ("/* a ] ' */ [a] /* b\n// c */ + 1 // d", "add(a,1)"),
        (
            "[a]/*x*/AND/*y*/[b]",
            "if(and(a,b),boolean:true,if(or(and(ne(a,null),not(a)),and(ne(b,null),not(b))),boolean:false,null))",
        ),
        ("[p] + '://' + \"/*\"", r#"concat(concat(p,"://"),"/*")"#),
        (r"'it\'s // ' + [a]", r#"concat("it's // ",a)"#),
        ("-[Gap // (copy)]", "neg(Gap // (copy))"),
        ("[[IN]] Deals /* 1] + 1", "add(IN]] Deals /* 1,1)"),
        ("'año' // ñ\n", r#""año""#),
    ] {
        assert_eq!(
            parse(formula).as_ref().map(shown).as_deref(),
            Some(expected),
            "{formula}"
        );
    }
}

#[test]
fn fields_without_brackets_are_read_unless_the_word_means_something_else() {
    for (formula, expected) in [
        ("SUM(Sales)", "sum(Sales)"),
        ("sum( Sales ) / SUM([Sales])", "div(sum(Sales),sum(Sales))"),
        ("SUM(Año)", "sum(Año)"),
        ("Índice + Total_2", "add(Índice,Total_2)"),
        (
            "{FIXED Región, Category : SUM(Sales)}",
            "fixed(sum(Sales),Región,Category)",
        ),
        (
            "IF Category = 'x' THEN Sales END",
            "if(eq(Category,\"x\"),Sales,null)",
        ),
        ("Order + Island", "add(Order,Island)"),
        ("Yearly", "Yearly"),
        (
            "[a] IN (Null_Text)",
            "if(or(eq(a,null),eq(Null_Text,null)),null,eq(a,Null_Text))",
        ),
    ] {
        assert_eq!(
            parse(formula).as_ref().map(shown).as_deref(),
            Some(expected),
            "{formula}"
        );
    }
    for formula in [
        "SUM(Sum)",
        "MAX(Date)",
        "SUM(year)",
        "SUM(Index)",
        "SUM(Rank_Dense)",
        "SUM(End)",
        "IF [a] THEN END",
        "SUM(Sales Amount)",
        "SUM(Sales.Amount)",
        "SUM(2Sales)",
        "[a] ORÓrden",
        "SUM(An\u{303}o)",
        "SUM(Año(1))",
        "Sales [a]",
    ] {
        assert_eq!(parse(formula), None, "{formula}");
    }
}

#[test]
fn long_chains_stay_shallow_and_keep_their_order() {
    let chain = |arms: usize| {
        let arms: Vec<_> = (0..arms)
            .map(|arm| format!("IF [f] = {arm} THEN 'g{arm}'"))
            .collect();
        format!("{} ELSE [f] END", arms.join(" ELSE"))
    };
    let short = parse(&chain(3)).unwrap();
    assert_eq!(short["kind"], "conditional");
    let long = parse(&chain(200)).unwrap();
    let options = long["children"].as_array().unwrap();
    assert_eq!(
        (long["name"].as_str(), options.len()),
        (Some("coalesce"), 201)
    );
    assert_eq!(shown(&options[199]), r#"if(eq(f,199),"g199",null)"#);
    assert_eq!(shown(&options[200]), "f");
}

#[test]
fn fields_of_another_source_need_that_source_to_be_known() {
    let parse = |sources: Value| {
        let request = json!({"protocol":dataviz_tableau_formula::PROTOCOL,
            "formula":"SUM([x]) / SUM([Targets].[Goal])","sources":sources});
        let reply = dataviz_tableau_formula::execute_bytes(&serde_json::to_vec(&request).unwrap());
        serde_json::from_slice::<Value>(&reply).unwrap()
    };
    let expression = parse(json!(["Targets"]))["expression"].clone();
    assert_eq!(shown(&expression), "div(sum(x),sum(Goal))");
    let operands = &expression["children"];
    assert_eq!(operands[0]["children"][0]["entity"], "");
    assert_eq!(operands[1]["children"][0]["entity"], "Targets");
    for sources in [json!(["Other"]), json!([]), json!([1])] {
        assert_eq!(parse(sources)["status"], "error");
    }
}

fn windows(node: &Value) -> String {
    let children: Vec<_> = node["children"]
        .as_array()
        .unwrap()
        .iter()
        .map(windows)
        .collect();
    let children = children.join(",");
    match node["kind"].as_str().unwrap() {
        "window" => format!("<{}>({children})", node["op"].as_str().unwrap()),
        "binary" => format!("{}({children})", node["op"].as_str().unwrap()),
        "field_ref" => node["name"].as_str().unwrap().to_owned(),
        "literal" => node["value"].to_string(),
        _ => format!("{}({children})", node["name"].as_str().unwrap()),
    }
}

#[test]
fn table_functions_read_their_frame_inside_an_addressed_scope() {
    for (body, expected) in [
        ("RUNNING_SUM(SUM([v]))", "<sum:*:0>(sum(v))"),
        ("RUNNING_PRODUCT(SUM([v]))", "<product:*:0>(sum(v))"),
        (
            "IF RUNNING_COUNT(SUM([v])) = INDEX() THEN 1 * RUNNING_PRODUCT(SUM([v])) END",
            "(and(ne(<count:*:0>(sum(v)),null),and(ne(<index>(),null),eq(<count:*:0>(sum(v)),<index>()))),mul(1,<product:*:0>(sum(v))),null)",
        ),
        ("LOOKUP(SUM([v]), 2)", "<lookup:2>(sum(v))"),
        ("RUNNING_AVG(SUM([v]))", "<avg:*:0>(sum(v))"),
        ("WINDOW_SUM(SUM([v]))", "<sum:*:*>(sum(v))"),
        ("WINDOW_AVG(SUM([v]), -2, 0)", "<avg:-2:0>(sum(v))"),
        ("WINDOW_MAX(SUM([v]), FIRST(), LAST())", "<max:*:*>(sum(v))"),
        ("WINDOW_MIN(SUM([v]), FIRST(), 0)", "<min:*:0>(sum(v))"),
        (
            "SUM([v]) - LOOKUP(SUM([v]), -1)",
            "sub(sum(v),<lookup:-1>(sum(v)))",
        ),
        ("LOOKUP(SUM([v]), FIRST())", "<lookup:first>(sum(v))"),
        ("RANK(SUM([v]))", "<rank:competition:desc>(sum(v))"),
        ("RANK_DENSE(SUM([v]), 'asc')", "<rank:dense:asc>(sum(v))"),
        ("RANK_PERCENTILE(SUM([v]))", "<rank:percentile:asc>(sum(v))"),
        ("INDEX() / SIZE()", "div(<index>(),<size>())"),
        ("SUM([v]) / TOTAL(SUM([v]))", "div(sum(v),<total>(sum(v)))"),
    ] {
        let node = parse(&format!("{{ALONG [d], YEAR([e]) EVERY [k] : {body}}}")).unwrap();
        assert_eq!(
            windows(&node),
            format!("<along:2>({expected},d,year(e),k)"),
            "{body}"
        );
    }
}

#[test]
fn table_functions_without_an_exact_frame_stay_unread() {
    for formula in [
        "{ALONG [d] : PREVIOUS_VALUE(0)}",
        "{ALONG [d] : WINDOW_STDEV(SUM([v]))}",
        "{ALONG [d] : WINDOW_SUM(SUM([v]), 1, -1)}",
        "{ALONG [d] : WINDOW_SUM(SUM([v]), [n], 0)}",
        "{ALONG [d] : LOOKUP(SUM([v]), [n])}",
        "{ALONG [d] : {ALONG [e] : INDEX()}}",
        "{ALONG : INDEX()}",
        "RUNNING_SUM(SUM([v]))",
    ] {
        assert!(parse(formula).is_none(), "{formula}");
    }
}
