use super::*;
use crate::compile::{ReportTheme, field_tokens, native_formatting};
use crate::pbir_format::literal_expr;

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

fn total(name: &str) -> Value {
    json!({"Measure":{"Expression":{"SourceRef":{"Entity":"Sales"}},"Property":name}})
}

fn share(name: &str, percent: f64) -> Value {
    let edge = |function: u64| {
        json!({"ScopedEval":{"Expression":{"Aggregation":{
            "Expression":{"ScopedEval":{"Expression":total(name),"Scope":[{"AllRolesRef":{}}]}},
            "Function":function
        }},"Scope":[]}})
    };
    json!({"RangePercent":{"Min":edge(3),"Max":edge(4),"Percent":percent}})
}

fn number(token: &str) -> Value {
    json!({"Literal":{"Value":token}})
}

fn compared(kind: u64, right: Value) -> Value {
    json!({"Comparison":{"ComparisonKind":kind,"Left":total("Total"),"Right":right}})
}

fn both(left: Value, right: Value) -> Value {
    json!({"And":{"Left":left,"Right":right}})
}

fn case(condition: Value, icon: &str) -> Value {
    json!({"Condition":condition,"Value":{"Literal":{"Value":format!("'{icon}'")}}})
}

fn icon_entry(cases: &[Value]) -> Value {
    json!({
        "card":"values",
        "selector":{"field":total("Total"),"data":[{"dataViewWildcard":{"matchingOption":1}}]},
        "properties":{"icon":{"kind":"Icon","value":{"expr":{"Conditional":{"Cases":cases}}}}}
    })
}

fn shown_icons(entries: &[Value]) -> Option<Value> {
    Some(display(entries, &[("measure:Total", None)])?["measure:Total"]["icons"].clone())
}

#[test]
fn icon_rules_keep_order_bounds_and_layout() {
    let mut entry = icon_entry(&[
        case(compared(2, share("Total", 0.75)), "SignalBarFull"),
        case(
            both(
                compared(2, share("Total", 0.6)),
                compared(3, share("Total", 0.8)),
            ),
            "Circle25",
        ),
        case(
            both(compared(4, number("100D")), compared(1, number("-2.5M"))),
            "Open",
        ),
        case(compared(3, number("5L")), "Low"),
    ]);
    let rules = json!([
        {"icon":"SignalBarFull","gte":{"percent":0.75}},
        {"icon":"Circle25","gte":{"percent":0.6},"lt":{"percent":0.8}},
        {"icon":"Open","gt":{"value":-2.5},"lte":{"value":100.0}},
        {"icon":"Low","lt":{"value":5.0}}
    ]);
    assert_eq!(
        shown_icons(&[entry.clone()]),
        Some(json!({"layout":"before","rules":rules}))
    );
    entry["properties"]["icon"]["verticalAlignment"] = literal_expr("'Middle'");
    for (native, layout) in [
        ("'Before'", "before"),
        ("'After'", "after"),
        ("'IconOnly'", "only"),
    ] {
        entry["properties"]["icon"]["layout"] = literal_expr(native);
        assert_eq!(
            shown_icons(&[entry.clone()]),
            Some(json!({"layout":layout,"rules":rules}))
        );
    }
    let selected = json!({"SelectRef":{"Field":total("Total")}});
    let mut referenced = icon_entry(&[case(compared(1, number("1D")), "Up")]);
    referenced["properties"]["icon"]["value"]["expr"]["Conditional"]["Cases"][0]["Condition"]["Comparison"]
        ["Left"] = selected;
    assert_eq!(
        shown_icons(&[referenced]),
        Some(json!({"layout":"before","rules":[{"icon":"Up","gt":{"value":1.0}}]}))
    );
}

#[test]
fn icons_share_an_entry_with_a_scale_and_follow_its_selector_rules() {
    let icons = icon_entry(&[case(compared(1, number("1D")), "Up")]);
    let gradient = json!({
        "min":{"color":{"Literal":{"Value":"'#ffffff'"}}},
        "max":{"color":{"Literal":{"Value":"'#102030'"}}}
    });
    let mut entry = icons.clone();
    entry["properties"]["backColor"] = json!({"solid":{"color":{"expr":{"FillRule":{
        "Input":total("Total"),"FillRule":{"linearGradient2":gradient}
    }}}}});
    let binding = [("measure:Total", None)];
    let scale = json!({"min":"#ffffff","max":"#102030"});
    let up = json!({"layout":"before","rules":[{"icon":"Up","gt":{"value":1.0}}]});
    assert_eq!(
        display(&[entry.clone()], &binding),
        Some(json!({"measure:Total":{"scale":scale,"icons":up}}))
    );
    assert_eq!(
        display(&[entry, icons.clone()], &binding),
        Some(json!({"measure:Total":{"scale":scale}}))
    );
    let mut totals = icons.clone();
    totals["selector"]["data"][0]["dataViewWildcard"]["matchingOption"] = json!(2);
    assert_eq!(shown_icons(&[totals.clone()]), None);
    assert_eq!(shown_icons(&[totals, icons]), Some(up));
}

#[test]
fn an_unsupported_icon_part_drops_the_whole_rule_set() {
    let good = case(compared(2, number("1D")), "Up");
    let mut other_left = good.clone();
    other_left["Condition"]["Comparison"]["Left"] = total("Other");
    let mut other_min = share("Total", 0.5);
    other_min["RangePercent"]["Min"] = share("Other", 0.5)["RangePercent"]["Min"].clone();
    let mut swapped = share("Total", 0.5);
    swapped["RangePercent"]["Max"] = swapped["RangePercent"]["Min"].clone();
    let mut scoped = share("Total", 0.5);
    scoped["RangePercent"]["Min"]["ScopedEval"]["Scope"] = json!([{"AllRolesRef":{}}]);
    let mut extra = good.clone();
    extra["Color"] = json!(1);
    let mut computed = good.clone();
    computed["Value"] = total("Total");
    for bad in [
        other_left,
        extra,
        computed,
        json!({}),
        json!(null),
        case(
            json!({"Not":{"Expression":compared(2, number("1D"))}}),
            "Up",
        ),
        case(compared(0, number("1D")), "Up"),
        case(compared(5, number("1D")), "Up"),
        case(compared(2, share("Other", 0.5)), "Up"),
        case(compared(2, other_min), "Up"),
        case(compared(2, swapped), "Up"),
        case(compared(2, scoped), "Up"),
        case(compared(2, share("Total", 1.5)), "Up"),
        case(compared(2, number("1")), "Up"),
        case(compared(2, number("'1'")), "Up"),
        case(compared(2, number("infD")), "Up"),
        case(compared(2, number("null")), "Up"),
        case(
            both(compared(1, number("1D")), compared(1, number("2D"))),
            "Up",
        ),
        case(
            both(compared(1, number("1D")), compared(2, number("2D"))),
            "Up",
        ),
        case(
            both(
                compared(1, number("1D")),
                both(compared(3, number("2D")), compared(4, number("2D"))),
            ),
            "Up",
        ),
        case(compared(2, number("1D")), "bad name"),
        case(compared(2, number("1D")), "https://example.com/a.svg"),
        case(compared(2, number("1D")), ""),
    ] {
        assert_eq!(
            shown_icons(&[icon_entry(&[good.clone(), bad.clone()])]),
            None,
            "{bad}"
        );
    }
    assert_eq!(shown_icons(&[icon_entry(&[])]), None);
    assert!(shown_icons(&[icon_entry(&vec![good.clone(); 16])]).is_some());
    assert_eq!(shown_icons(&[icon_entry(&vec![good.clone(); 17])]), None);
    for (key, value) in [
        ("kind", json!("Image")),
        ("layout", literal_expr("'Inside'")),
        ("layout", json!("Before")),
        ("verticalAlignment", literal_expr("'Diagonal'")),
        ("size", literal_expr("12D")),
        ("value", json!({"expr":total("Total")})),
        (
            "value",
            json!({"expr":{"Conditional":{"Cases":[good],"DefaultValue":number("'Up'")}}}),
        ),
    ] {
        let mut entry = icon_entry(std::slice::from_ref(&good));
        entry["properties"]["icon"][key] = value;
        assert_eq!(shown_icons(&[entry]), None, "{key}");
    }
}
