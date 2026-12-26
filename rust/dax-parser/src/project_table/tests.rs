use super::run;
use serde_json::{Value, json};

fn evaluate(request: &Value) -> Value {
    serde_json::from_slice(&run(&serde_json::to_vec(request).unwrap())).unwrap()
}

fn edges() -> Value {
    json!({
        "expression":r#"UNION(
            SELECTCOLUMNS(VALUES('Job log'),"key",[Code] & "-A","when",'Job log'[Opened],"span",BLANK()),
            SELECTCOLUMNS(FILTER(VALUES('Job log'),NOT(ISBLANK([Closed]))),
                "renamed",[Code] & "-B","when",[Closed],"span",[Elapsed]))"#,
        "source":{"table":"Job log","columns":["Code","Opened","Closed","Elapsed"],
            "rows":[["a","2026-01-01","2026-01-02",10],["b","2026-01-02",null,null],
                    ["b","2026-01-02",null,null]]},
        "max_rows":4,"calculated":[],"relationship":null
    })
}

#[test]
fn positional_union_preserves_duplicates_dates_and_branch_order() {
    assert_eq!(
        evaluate(&edges()),
        json!({
            "columns":["key","when","span"],
            "rows":[["a-A","2026-01-01",null],["b-A","2026-01-02",null],
                    ["b-A","2026-01-02",null],["a-B","2026-01-02",10]]
        })
    );
}

#[test]
fn large_unused_text_is_bounded_independently_of_projected_values() {
    let mut request = edges();
    let expected = evaluate(&request);
    request["source"]["columns"]
        .as_array_mut()
        .unwrap()
        .push(json!("Detail"));
    for row in request["source"]["rows"].as_array_mut().unwrap() {
        row.as_array_mut().unwrap().push(json!("x".repeat(65_536)));
    }
    assert_eq!(evaluate(&request), expected);
    request["source"]["rows"][0][4] = json!("x".repeat(65_537));
    assert_eq!(evaluate(&request), json!({"error":"unsupported"}));
    request["source"]["rows"][0][4] = json!("x".repeat(5772));
    request["expression"] = json!(r#"SELECTCOLUMNS('Job log',"text",[Detail])"#);
    assert_eq!(evaluate(&request), json!({"error":"unsupported"}));
}

fn summary() -> Value {
    json!({
        "expression":r#"VAR _jobs = ADDCOLUMNS(FILTER(Tasks,[Id]=[Group]),
            "Type",SWITCH(TRUE,[Phase]="Job" && [Kind]="Click","Click",
                [Phase]="Job" && [Kind]="Open","Open","Other"))
            RETURN SELECTCOLUMNS(_jobs,"Key",[Group],"Type",[Type],
                "Label",[Code] & " " & SWITCH([Type],
                    "Click","Selection: " & IF(LEFT([Title],4)="Run_",RIGHT([Title],LEN([Title])-4),[Title]),
                    "Open","Open: " & [Title],[Type]),
                "Sort",[Id]+IF([Kind]="Click",0,0.1))"#,
        "source":{"table":"Tasks","columns":["Id","Group","Phase","Kind","Code","Title","Begin","Finish"],
            "rows":[[1,1,"Job","Click","001","Run_Sales",10,70],
                    [2,1,"Engine","Read",null,null,20,30],
                    [3,3,"Job","Open","003","Summary",80,null],
                    [4,1,"Engine","Read",null,null,35,45],
                    [5,3,"Engine","Read",null,null,85,90],
                    [6,6,"Job","Other","006","",100,125],
                    [7,1,"UI","Draw",null,null,50,60]]},
        "relationship":["Key","Group"],"max_rows":3,
        "calculated":[
            {"name":"Remaining","expression":"[Full]-[Fetch]-COALESCE([Draw],0)"},
            {"name":"Fetch","expression":r#"CALCULATE(MAX(Tasks[Finish])-MIN(Tasks[Begin]),
                KEEPFILTERS(FILTER(Tasks,[Phase]="Engine" && [Kind]="Read")))"#},
            {"name":"Full","expression":"CALCULATE(VAR _a=MAX(Tasks[Finish]) VAR _b=MIN(Tasks[Begin])
                RETURN IF(ISBLANK(_a),BLANK(),_a-_b),KEEPFILTERS(FILTER(Tasks,[Id]=[Group])))"},
            {"name":"Draw","expression":r#"CALCULATE(MAX(Tasks[Finish])-MIN(Tasks[Begin]),
                KEEPFILTERS(FILTER(Tasks,[Phase]="UI" && [Kind]="Draw")))"#},
            {"name":"Wait","expression":r#"CALCULATE(MAX(Tasks[Finish])-MIN(Tasks[Begin]),
                KEEPFILTERS(FILTER(Tasks,[Phase]="IO" && [Kind]="Wait")))"#}
        ]
    })
}

#[test]
fn grouped_ranges_are_scoped_and_dependencies_can_appear_later() {
    assert_eq!(
        evaluate(&summary()),
        json!({
            "columns":["Key","Type","Label","Sort","Remaining","Fetch","Full","Draw","Wait"],
            "rows":[[1,"Click","001 Selection: Sales",1.0,25.0,25.0,60.0,10.0,null],
                [3,"Open","003 Open: Summary",3.1,-5.0,5.0,null,null,null],
                [6,"Other","006 Other",6.1,25.0,null,25.0,null,null]]
        })
    );
}

#[test]
fn rejects_bad_bindings_cycles_and_unscoped_aggregates() {
    let mut request = summary();
    for relation in [
        json!(null),
        json!(["Missing", "Group"]),
        json!(["Key", "Missing"]),
    ] {
        request["relationship"] = relation;
        assert_eq!(evaluate(&request), json!({"error":"unsupported"}));
    }
    let mut request = summary();
    request["calculated"][0]["expression"] = json!("[Remaining]-1");
    assert_eq!(evaluate(&request), json!({"error":"unsupported"}));
    let mut request = summary();
    request["calculated"][1]["expression"] =
        json!("CALCULATE(MAX(Tasks[Finish])-MIN(Tasks[Begin]))");
    assert_eq!(evaluate(&request), json!({"error":"unsupported"}));
}

#[test]
fn rejects_truncation_invalid_rows_and_unknown_syntax_even_without_data() {
    let mut request = edges();
    request["max_rows"] = json!(3);
    assert_eq!(evaluate(&request), json!({"error":"unsupported"}));
    request["source"]["rows"] = json!([[1]]);
    assert_eq!(evaluate(&request), json!({"error":"unsupported"}));
    request["source"]["rows"] = json!([]);
    for expression in [
        r#"SELECTCOLUMNS('Job log',"k",Other[Code])"#,
        r#"SELECTCOLUMNS('Job log',"k",UNKNOWN([Code]))"#,
        r#"SELECTCOLUMNS('Job log',"k",[Code],"K",[Opened])"#,
        r#"SELECTCOLUMNS('Job log',"k",[Code]) + 1"#,
        r#"UNION(SELECTCOLUMNS('Job log',"k",[Code]),SELECTCOLUMNS('Job log',"a",[Code],"b",[Closed]))"#,
    ] {
        request["expression"] = json!(expression);
        assert_eq!(evaluate(&request), json!({"error":"unsupported"}));
    }
}
