use super::*;
use crate::compile::{ReportTheme, field_tokens, native_formatting};

fn display(entries: &[Value], bindings: &[(&str, Option<&str>)]) -> Option<Value> {
    let tokens = Tokens {
        tokens: field_tokens(&[("Sales".into(), "Qty".into())]),
        shadows: HashSet::new(),
        levels: HashMap::new(),
    };
    let roles: Vec<_> = bindings
        .iter()
        .map(|(name, _)| ("value".into(), (*name).into()))
        .collect();
    let aggregates: Vec<_> = bindings.iter().map(|(_, op)| *op).collect();
    cell_formats(
        entries,
        &tokens,
        &HashMap::from([("Total", "Sales")]),
        &roles,
        &aggregates,
    )
}

#[test]
fn normalized_rules_combine_without_changing_export() {
    let field =
        json!({"Measure":{"Expression":{"SourceRef":{"Entity":"Sales"}},"Property":"Total"}});
    let gradient = json!({
        "min":{"color":{"Literal":{"Value":"'#ffffff'"}}},
        "max":{"color":{"Literal":{"Value":"'#102030'"}}},
        "nullColoringStrategy":{"strategy":{"Literal":{"Value":"'asZero'"}}}
    });
    let rule = json!({"Input":{"SelectRef":{"ExpressionName":"q"}},"FillRule":{"linearGradient2":gradient}});
    let raw = json!({"visual":{
        "query":{"queryState":{"Values":{"projections":[{"field":field,"queryRef":"q","displayName":"Renamed"}]}}},
        "objects":{
            "columnFormatting":[{"selector":{"metadata":"q"},"properties":{"dataBars":{
                "positiveColor":solid_color("#112233"),"negativeColor":solid_color("#ffeedd"),
                "axisColor":solid_color("foreground"),"hideText":bool_literal(false),
                "reverseDirection":bool_literal(true),"totalMatchingOption":integer_literal(1)
            }}}],
            "values":[{"selector":{"metadata":"q","data":[{"dataViewWildcard":{"matchingOption":1}}]},
                "properties":{"backColor":{"solid":{"color":{"expr":{"FillRule":rule}}}}}}]
        }
    }});
    let mut entries = native_formatting(&raw, &HashMap::new(), &ReportTheme::default()).entries;
    let binding = [("measure:Total", None)];
    let expected = json!({"measure:Total":{
        "bars":{"positive":"#112233","negative":"#ffeedd","reverse":true},
        "scale":{"min":"#ffffff","max":"#102030","null_as_zero":true}
    }});
    assert_eq!(display(&entries, &binding), Some(expected.clone()));
    let mut totals = entries[1].clone();
    totals["selector"]["data"][0]["dataViewWildcard"]["matchingOption"] = json!(2);
    for rules in [
        [totals.clone(), entries[1].clone()],
        [entries[1].clone(), totals.clone()],
    ] {
        assert_eq!(
            display(&rules, &binding),
            Some(json!({"measure:Total":{"scale":expected["measure:Total"]["scale"]}}))
        );
    }
    assert_eq!(display(&[totals], &binding), None);
    let input =
        &mut entries[1]["properties"]["backColor"]["solid"]["color"]["expr"]["FillRule"]["Input"];
    assert_eq!(*input, json!({"SelectRef":{"Field":field}}));
    *input = field;
    assert_eq!(display(&entries, &binding), Some(expected));
    entries[1]["properties"]["backColor"]["solid"]["color"]["expr"]["FillRule"]["Input"]["Measure"]
        ["Property"] = json!("Other");
    entries[0]["properties"]["dataBars"]["hideText"] = bool_literal(true);
    assert_eq!(display(&entries, &binding), None);
}

#[test]
fn aggregates_require_one_exact_binding_and_default_limits() {
    let column = json!({"Column":{"Expression":{"SourceRef":{"Entity":"Sales"}},"Property":"Qty"}});
    let mut entries = [
        json!({"card":"columnFormatting","selector":{"field":{"Aggregation":{"Expression":column,"Function":0}}},
        "properties":{"dataBars":{"positiveColor":solid_color("#abcdef")}}}),
    ];
    let sum = ("field:Qty", Some("sum"));
    let avg = ("field:Qty", Some("avg"));
    assert_eq!(
        display(&entries, &[sum]),
        Some(json!({"field:Qty":{"bars":{"positive":"#abcdef"}}}))
    );
    assert_eq!(display(&entries, &[avg]), None);
    assert_eq!(display(&entries, &[sum, avg]), None);
    assert_eq!(
        display(&[entries[0].clone(), entries[0].clone()], &[sum]),
        None
    );
    entries[0]["properties"]["dataBars"]["min"] = integer_literal(2);
    assert_eq!(display(&entries, &[sum]), None);
    entries[0]["properties"]["dataBars"] = json!({"positiveColor":solid_color("#abc")});
    assert_eq!(display(&entries, &[sum]), None);
}
