use super::{lookup_pair, style_literal};
use serde_json::{Value, json};
use std::collections::BTreeSet;

pub(super) fn hides_level(raw: Option<&Value>, reference: &Value) -> bool {
    raw.and_then(|raw| raw["visual"]["objects"]["subTotals"].as_array())
        .is_some_and(|entries| {
            entries.iter().any(|entry| {
                reference.is_string()
                    && entry["selector"]["metadata"] == *reference
                    && entry["properties"]["levelSubtotalEnabled"]["expr"]["Literal"]["Value"]
                        == "false"
            })
        })
}

fn levels(raw: &Value, axis: &str, roles: &[(String, String)], hidden: &BTreeSet<String>) -> Value {
    let (shown, by_level) = match axis {
        "row" => ("rowSubtotals", "perRowLevel"),
        _ => ("columnSubtotals", "perColumnLevel"),
    };
    if style_literal(raw, "subTotals", shown) == Some("false") {
        return json!([]);
    }
    let is_by_level = style_literal(raw, "subTotals", by_level) == Some("true");
    let prefix = format!("{axis}_");
    roles
        .iter()
        .filter(|(role, _)| role == axis || role.starts_with(&prefix))
        .enumerate()
        .filter(|(_, (role, _))| !(is_by_level && hidden.contains(role)))
        .map(|(level, _)| json!(level))
        .collect()
}

fn row_position(raw: &Value, rows: &Value) -> Option<&'static str> {
    let has_group_totals = rows.as_array().is_some_and(|levels| {
        levels
            .iter()
            .any(|level| level.as_u64().is_some_and(|n| n > 0))
    });
    if !has_group_totals {
        return None;
    }
    let position = |name| match style_literal(raw, "subTotals", name) {
        Some("'Top'") => Some("top"),
        Some("'Bottom'") => Some("bottom"),
        _ => None,
    };
    position("rowSubtotalsPositionV2").or_else(|| {
        if style_literal(raw, "general", "layout") == Some("'Tabular'") {
            return Some("bottom");
        }
        position("rowSubtotalsPosition").or(Some(
            if style_literal(raw, "rowHeaders", "stepped") == Some("false") {
                "bottom"
            } else {
                "top"
            },
        ))
    })
}

pub(super) fn totals(
    native: &str,
    raw: &Value,
    roles: &[(String, String)],
    hidden: &BTreeSet<String>,
) -> Option<Value> {
    if roles.is_empty() {
        return None;
    }
    match lookup_pair(&super::PBIR_VISUAL_KIND, native)? {
        "table" => {
            let is_hidden = style_literal(raw, "total", "totals") == Some("false");
            let rows = if is_hidden { json!([]) } else { json!([0]) };
            Some(json!({"rows": rows, "columns": []}))
        }
        "matrix" => {
            let rows = levels(raw, "row", roles, hidden);
            let position = row_position(raw, &rows);
            let mut shown = json!({"rows": rows, "columns": levels(raw, "column", roles, hidden)});
            if let Some(position) = position {
                shown["row_position"] = json!(position);
            }
            Some(shown)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roles(names: &[&str]) -> Vec<(String, String)> {
        let field = |name: &&str| ((*name).to_owned(), format!("field:{name}"));
        names.iter().map(field).collect()
    }

    #[test]
    fn a_report_decides_which_totals_are_shown() {
        let none = BTreeSet::new();
        let table = roles(&["value", "value_2"]);
        let shown = |style: Value| totals("tableEx", &json!({"pbix_style": style}), &table, &none);
        assert_eq!(shown(json!({})), Some(json!({"rows": [0], "columns": []})));
        assert_eq!(
            shown(json!({"total.totals": "false"})),
            Some(json!({"rows": [], "columns": []}))
        );
        assert_eq!(totals("barChart", &json!({}), &table, &none), None);
        assert_eq!(totals("tableEx", &json!({}), &[], &none), None);
    }

    #[test]
    fn a_matrix_level_can_hide_its_total() {
        let fields = roles(&["row", "row_2", "column", "value"]);
        let hidden = BTreeSet::from(["row".to_owned()]);
        let shown = |style: Value| {
            totals(
                "pivotTable",
                &json!({"pbix_style": style}),
                &fields,
                &hidden,
            )
            .unwrap()
        };
        assert_eq!(
            shown(json!({})),
            json!({"rows": [0, 1], "columns": [0], "row_position": "top"})
        );
        assert_eq!(
            shown(json!({"subTotals.perRowLevel": "true", "subTotals.columnSubtotals": "false"})),
            json!({"rows": [1], "columns": [], "row_position": "top"})
        );
        assert_eq!(
            shown(json!({"subTotals.rowSubtotals": "false"})),
            json!({"rows": [], "columns": [0]})
        );
        let off = json!({"expr": {"Literal": {"Value": "false"}}});
        let raw = json!({"visual": {"objects": {"subTotals": [
            {"properties": {"levelSubtotalEnabled": off}, "selector": {"metadata": "Geo.Country"}},
            {"properties": {"rowSubtotals": off}}
        ]}}});
        assert_eq!(
            totals("pivotTable", &raw, &fields, &hidden),
            Some(json!({"rows": [], "columns": [0]}))
        );
    }

    #[test]
    fn group_totals_follow_the_position_and_layout_of_the_matrix() {
        let none = BTreeSet::new();
        let nested = roles(&["row", "row_2", "value"]);
        let position = |style: Value, fields: &[(String, String)], hidden: &BTreeSet<String>| {
            let raw = json!({"pbix_style": style});
            totals("pivotTable", &raw, fields, hidden).unwrap()["row_position"].clone()
        };
        for (style, expected) in [
            (json!({}), json!("top")),
            (json!({"general.layout": "'Compact'"}), json!("top")),
            (json!({"general.layout": "'Tabular'"}), json!("bottom")),
            (json!({"rowHeaders.stepped": "false"}), json!("bottom")),
            (json!({"subTotals.rowSubtotals": "false"}), Value::Null),
            (
                json!({"subTotals.rowSubtotalsPosition": "'Bottom'"}),
                json!("bottom"),
            ),
            (
                json!({"subTotals.rowSubtotalsPosition": "'Top'", "general.layout": "'Tabular'"}),
                json!("bottom"),
            ),
            (
                json!({"subTotals.rowSubtotalsPositionV2": "'Top'", "general.layout": "'Tabular'"}),
                json!("top"),
            ),
            (
                json!({"subTotals.rowSubtotalsPosition": "'Top'", "subTotals.rowSubtotalsPositionV2": "'Bottom'"}),
                json!("bottom"),
            ),
        ] {
            assert_eq!(position(style.clone(), &nested, &none), expected, "{style}");
        }
        let flat = roles(&["row", "column", "column_2", "value"]);
        assert_eq!(position(json!({}), &flat, &none), Value::Null);
        let only_grand = BTreeSet::from(["row_2".to_owned()]);
        let by_level = json!({"subTotals.perRowLevel": "true"});
        assert_eq!(position(by_level, &nested, &only_grand), Value::Null);
    }

    #[test]
    fn a_level_is_named_by_its_query_reference() {
        let off = json!({"expr": {"Literal": {"Value": "false"}}});
        let raw = json!({"visual": {"objects": {"subTotals": [
            {"properties": {}},
            {"properties": {"levelSubtotalEnabled": off}, "selector": {"metadata": "Geo.Country"}}
        ]}}});
        assert!(hides_level(Some(&raw), &json!("Geo.Country")));
        assert!(!hides_level(Some(&raw), &json!("Geo.City")));
        assert!(!hides_level(Some(&raw), &Value::Null));
        assert!(!hides_level(None, &json!("Geo.Country")));
    }
}
