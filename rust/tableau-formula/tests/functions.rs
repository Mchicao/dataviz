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
fn dates_texts_and_row_extremes_have_neutral_shapes() {
    for (formula, expected) in [
        ("[d] >= #2018-05-01#", "ge(d,date:2018-05-01)"),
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
        ("STARTSWITH([t],'ab')", r#"eq(substring(t,0,2),"ab")"#),
        ("RIGHT([t],3)", "substring(t,sub(length(t),3),3)"),
        ("MID([t],2,4)", "substring(t,1,4)"),
        ("'n: ' + STR([n])", r#"concat("n: ",to_string(n))"#),
        ("[a] + [b]", "add(a,b)"),
        ("1 + IF [a] THEN 2 ELSE 3 END", "add(1,if(a,2,3))"),
        ("MAX([a],[b])", "if(ge(a,b),a,if(lt(a,b),b,null))"),
        ("MAX([a])", "max(a)"),
        ("[a] == 1", "eq(a,1)"),
        ("NOT [a] = 1 AND [b]", "and(not(eq(a,1)),b)"),
        ("[a] = NOT [b]", "eq(a,not(b))"),
        (
            "NOT [a] IN ('x', 'y', 'z')",
            r#"not(or(or(eq(a,"x"),eq(a,"y")),eq(a,"z")))"#,
        ),
        ("DATE([d])", r#"date_trunc(d,"day")"#),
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
        "DATE('soon')",
        "[a] /* open",
    ] {
        assert_eq!(parse(formula), None, "{formula}");
    }
}

#[test]
fn comments_never_reach_into_texts_or_names() {
    for (formula, expected) in [
        ("/* a ] ' */ [a] /* b\n// c */ + 1 // d", "add(a,1)"),
        ("[a]/*x*/AND/*y*/[b]", "and(a,b)"),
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
        ("[a] IN (Null_Text)", "eq(a,Null_Text)"),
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
