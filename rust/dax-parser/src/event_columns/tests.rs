use super::*;
use serde_json::json;

fn execute(request: Value) -> Value {
    serde_json::from_slice(&run(&serde_json::to_vec(&request).unwrap())).unwrap()
}

#[test]
fn resolves_forward_references_and_returns_request_order() {
    let response = execute(json!({
        "table":"Tasks", "columns":["n","key","boss","unit","job","opened","closed"],
        "today":null,
        "rows":[
            [12,"kid","MAIN","X","child","1970-01-01T12:00:00Z","1970-01-01T18:00:00Z"],
            [7,"main",null,"Y","root","1970-01-01T00:00:00",null]
        ],
        "calculated":[
            {"name":"root","expression":"PATHITEM([route], 1, INTEGER)"},
            {"name":"route","expression":"Path([code], [parent])"},
            {"name":"parent","expression":"LOOKUPVALUE([code],[key],[boss])"},
            {"name":"code","expression":"FORMAT('Tasks'[n], \"000\")"},
            {"name":"display","expression":"VAR _a = UNICHAR(160) VAR _b = REPT(_a, [levels] * 4) RETURN [code] & _b & [unit] & \": \" & [job]"},
            {"name":"levels","expression":"PATHLENGTH([route])"},
            {"name":"elapsed","expression":"IF(ISBLANK([closed]), BLANK(), ([closed] - [opened]) * 86400000)"},
            {"name":"finish","expression":"[closed]*86400000"}
        ]
    }));
    let pad = "\u{a0}".repeat(4);
    assert_eq!(
        response,
        json!({
            "columns":["root","route","parent","code","display","levels","elapsed","finish"],
            "rows":[
                [7,"007|012","007","012",format!("012{pad}{pad}X: child"),2,21600000.0,2209226400000.0],
                [7,"007",null,"007",format!("007{pad}Y: root"),1,null,null]
            ]
        })
    );
}

#[test]
fn mixed_row_and_hierarchy_dependencies_are_atomic_and_bounded() {
    let mut request = json!({
        "table":"Tasks", "columns":["id","parent"], "rows":[[2,1],[1,null]],
        "today":"2026-08-15",
        "calculated":[
            {"name":"score","expression":"[levels] + COALESCE([boss], 0)"},
            {"name":"levels","expression":"PATHLENGTH([route])"},
            {"name":"route","expression":"PATH([code], [boss])"},
            {"name":"boss","expression":"LOOKUPVALUE('Tasks'[code], Tasks[id], [parent])"},
            {"name":"code","expression":"[id] + YEAR(TODAY())"}
        ]
    });
    assert_eq!(
        execute(request.clone()),
        json!({
            "columns":["score","levels","route","boss","code"],
            "rows":[[2029,2,"2027|2028",2027,2028],[1,1,"2027",null,2027]]
        })
    );
    for expression in ["[score] + 1", "SUM([id])", "Other[id]", "1 / 0"] {
        request["calculated"][4]["expression"] = json!(expression);
        assert_eq!(execute(request.clone()), json!({"error":"unsupported"}));
    }
    request["calculated"][4]["expression"] = json!(format!("{}[id]", " ".repeat(4096)));
    request["rows"] = json!([]);
    assert_eq!(execute(request), json!({"error":"unsupported"}));
}

#[test]
fn distinct_groups_dense_ties_and_comment_boundaries() {
    let request = json!({
        "table":"Runs","columns":["time","group","path"],"today":"2026-01-20",
        "rows":[
            ["1970-01-01T12:00:00.000000000",8,"02-End"],
            ["1970-01-01T00:00:00",8,"01-Begin"],
            ["1970-01-01T12:00:00+00:00",9,"01-End"],
            ["1970-01-01T12:00:00Z",9,"01-End"]
        ],
        "calculated":[
            {"name":"offset","expression":"VAR _id = [group]\n RETURN [ms] - CALCULATE(MIN('Runs'[MS]), FILTER(ALL(Runs), [group] = _id))"},
            {"name":"pos","expression":"RANKX(Runs,[ms] & [path],[ms] & [path],ASC,Dense) // discarded\n// [other]"},
            {"name":"ms","expression":"[time] * 86400000"}
        ]
    });
    assert_eq!(
        execute(request)["rows"],
        json!([
            [43200000.0, 3, 2209204800000.0],
            [0.0, 1, 2209161600000.0],
            [0.0, 2, 2209204800000.0],
            [0.0, 2, 2209204800000.0]
        ])
    );
}

#[test]
fn invalid_shapes_references_and_graphs_fail_atomically() {
    let mut request = json!({
        "table":"T","columns":["n","p"],"rows":[[1,null]],
        "calculated":[{"name":"x","expression":"PATH([n],[p])"}]
    });
    let unsupported = json!({"error":"unsupported"});
    assert_eq!(
        execute(
            json!({"table":"T","columns":["n"],"rows":[[2]],"calculated":[["x","PATHLENGTH([n])"]]})
        ),
        unsupported
    );
    assert_eq!(
        execute(json!(["T",["n"],[["001"]],[{"name":"x","expression":"PATHLENGTH([n])"}],null])),
        unsupported
    );
    for rows in [
        json!([[1]]),
        json!([[1, null, 3]]),
        json!([[1, null], [1, 2]]),
        json!([[1, 2], [2, 1]]),
        json!([[1, 2]]),
        json!([[1, {}]]),
        json!([[1, []]]),
        json!([["A|B", null]]),
    ] {
        request["rows"] = rows;
        assert_eq!(execute(request.clone()), unsupported);
    }
    request["rows"] = json!([]);
    for expr in [
        "PATH([n],[x])",
        "PATH([n],[missing])",
        "PATH([n],[p]) + 0",
        "PATH(Other[n],[p])",
        "RANKX(T,[n]&[p],[p]&[n],ASC,Dense)",
        "RANKX(Other,[n]&[p],[n]&[p],ASC,Dense)",
        "IF(ISBLANK([p]),BLANK(),([n]-[p])*86400000)",
        "VAR _g=[n] RETURN [p]-CALCULATE(MIN([p]),FILTER(ALL(T),[n]=_other))",
    ] {
        request["calculated"][0]["expression"] = json!(expr);
        assert_eq!(execute(request.clone()), unsupported);
    }
    request["calculated"] = json!([
        {"name":"x","expression":"PATHLENGTH([y])"},
        {"name":"y","expression":"PATHLENGTH([x])"}
    ]);
    assert_eq!(execute(request.clone()), unsupported);
    request["calculated"] = json!([{"name":"N","expression":"PATHLENGTH([p])"}]);
    assert_eq!(execute(request.clone()), unsupported);
    request["calculated"] = json!([{"name":"x","expression":"PATHLENGTH([n])"}]);
    request["columns"] = json!(["N", "n"]);
    assert_eq!(execute(request), unsupported);
}

#[test]
fn rejects_bad_dates_and_excessive_resources() {
    let unsupported = json!({"error":"unsupported"});
    let mut request = json!({
        "table":"T","columns":["n"],"rows":[["2025-02-29T00:00:00"]],
        "calculated":[{"name":"x","expression":"[n] * 86400000"}]
    });
    assert_eq!(execute(request.clone()), unsupported);
    request["rows"] = json!([]);
    request["calculated"][0]["expression"] = json!(format!("{}[n] * 86400000", " ".repeat(4096)));
    assert_eq!(execute(request), unsupported);
    assert_eq!(run(&vec![b' '; BYTES + 1]), br#"{"error":"unsupported"}"#);
    let rows = (0..=DEPTH)
        .map(|i| json!([i, i.checked_sub(1)]))
        .collect::<Vec<_>>();
    assert_eq!(
        execute(json!({
            "table":"T","columns":["n","p"],"rows":rows,
            "calculated":[{"name":"x","expression":"PATH([n],[p])"}]
        })),
        unsupported
    );
}
