use std::collections::HashSet;

use serde::Serialize;
use serde_json::Value;

use crate::value::text;

const NAMED: usize = 5;
const MAX_CAPTION: usize = 120;
const SOURCE_PREFIXES: [&str; 5] = ["federated", "sqlproxy", "textscan", "excel-direct", "hyper"];
const NUMERIC_TYPES: [&str; 2] = ["integer", "decimal"];
const DATE_TYPES: [&str; 2] = ["date", "datetime"];
const IDENTIFIER_WORDS: [&str; 16] = [
    "id",
    "key",
    "code",
    "zip",
    "postal",
    "year",
    "quarter",
    "month",
    "week",
    "day",
    "codigo",
    "código",
    "año",
    "trimestre",
    "mes",
    "semana",
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Advice {
    pub code: &'static str,
    pub message: String,
}

struct Column<'a> {
    entity: &'a str,
    table: &'a str,
    name: &'a str,
    field: &'a Value,
    hidden: bool,
}

fn list<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    value
        .get(key)
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice)
}

fn flag(value: &Value, key: &str) -> bool {
    value.get(key).and_then(Value::as_bool).unwrap_or(false)
}

pub fn readable_label(item: &Value) -> &str {
    let name = text(item, "name");
    let source = name
        .split_once('.')
        .is_some_and(|(kind, _)| SOURCE_PREFIXES.contains(&kind));
    let caption = text(item, "description").trim();
    if (source || name.starts_with("Calculation_"))
        && (1..=MAX_CAPTION).contains(&caption.len())
        && !caption.contains('\n')
    {
        return caption;
    }
    name
}

fn columns(semantic: &Value) -> Vec<Column<'_>> {
    list(semantic, "entities")
        .iter()
        .flat_map(|entity| {
            list(entity, "fields").iter().map(move |field| Column {
                entity: text(entity, "name"),
                table: readable_label(entity),
                name: text(field, "name"),
                field,
                hidden: flag(entity, "hidden") || flag(field, "hidden"),
            })
        })
        .collect()
}

fn mention<'a>(value: &'a Value, found: &mut HashSet<&'a str>) {
    match value {
        Value::String(value) => {
            found.insert(value);
            for part in value.split('[').skip(1) {
                if let Some((name, _)) = part.split_once(']') {
                    found.insert(name);
                }
            }
        }
        Value::Array(items) => items.iter().for_each(|item| mention(item, found)),
        Value::Object(fields) => fields.values().for_each(|item| mention(item, found)),
        _ => {}
    }
}

fn mentions<'a>(
    semantic: &'a Value,
    presentation: &'a Value,
    interaction: &'a Value,
) -> HashSet<&'a str> {
    let mut found = HashSet::new();
    mention(presentation, &mut found);
    mention(interaction, &mut found);
    for section in ["relationships", "filters", "rls_intents", "parameters"] {
        mention(&semantic[section], &mut found);
    }
    for metric in list(semantic, "metrics") {
        mention(&metric["expression"], &mut found);
    }
    for entity in list(semantic, "entities") {
        for field in list(entity, "fields") {
            mention(&field["expression"], &mut found);
        }
    }
    found
}

fn related(semantic: &Value) -> HashSet<(&str, &str)> {
    list(semantic, "relationships")
        .iter()
        .flat_map(|relationship| {
            [("from_entity", "from_fields"), ("to_entity", "to_fields")]
                .into_iter()
                .flat_map(|(entity, fields)| {
                    list(relationship, fields)
                        .iter()
                        .filter_map(Value::as_str)
                        .map(|field| (text(relationship, entity), field))
                })
        })
        .collect()
}

fn identifies(name: &str) -> bool {
    name.ends_with("Id")
        || name.ends_with("ID")
        || name
            .to_lowercase()
            .split(|character: char| !character.is_alphanumeric())
            .any(|word| IDENTIFIER_WORDS.contains(&word))
}

fn undated_tables(columns: &[Column<'_>], related: &HashSet<(&str, &str)>) -> Vec<String> {
    let dates = || {
        columns.iter().filter(|column| {
            !column.hidden && DATE_TYPES.contains(&text(column.field, "data_type"))
        })
    };
    let linked: HashSet<&str> = dates()
        .filter(|column| related.contains(&(column.entity, column.name)))
        .map(|column| column.entity)
        .collect();
    let mut tables: Vec<String> = dates()
        .filter(|column| !linked.contains(column.entity))
        .map(|column| column.table.to_owned())
        .collect();
    tables.dedup();
    if tables.len() < 2 {
        tables.clear();
    }
    tables
}

pub fn review(semantic: &Value, presentation: &Value, interaction: &Value) -> Vec<Advice> {
    let columns = columns(semantic);
    let mentions = mentions(semantic, presentation, interaction);
    let related = related(semantic);
    let undescribed = |value: &Value| text(value, "description").trim().is_empty();
    let chosen = |keep: &dyn Fn(&Column<'_>) -> bool| -> Vec<String> {
        columns
            .iter()
            .filter(|column| keep(column))
            .map(|column| format!("{}.{}", column.table, readable_label(column.field)))
            .collect()
    };
    let unused = chosen(&|column| {
        !flag(column.field, "is_key")
            && !mentions.contains(column.name)
            && !mentions.contains(format!("{}.{}", column.entity, column.name).as_str())
    });
    let numeric = chosen(&|column| {
        !column.hidden
            && NUMERIC_TYPES.contains(&text(column.field, "data_type"))
            && !flag(column.field, "is_key")
            && !related.contains(&(column.entity, column.name))
            && !identifies(column.name)
    });
    let described = chosen(&|column| !column.hidden && undescribed(column.field));
    let measures: Vec<String> = list(semantic, "metrics")
        .iter()
        .filter(|metric| !flag(metric, "hidden") && undescribed(metric))
        .map(|metric| readable_label(metric).to_owned())
        .collect();
    [
        (
            "ADVICE_UNUSED_COLUMNS",
            unused,
            "Columns that no visual, measure, filter or relationship uses",
            "Hide or remove them.",
        ),
        (
            "ADVICE_NUMERIC_COLUMNS",
            numeric,
            "Visible numeric columns",
            "Create measures for their totals and hide the columns.",
        ),
        (
            "ADVICE_DATE_TABLE",
            undated_tables(&columns, &related),
            "Tables with dates and no shared calendar",
            "Relate their dates to one calendar table to filter them together.",
        ),
        (
            "ADVICE_COLUMN_DESCRIPTIONS",
            described,
            "Visible columns without a description",
            "Describe them so people and agents choose the right one.",
        ),
        (
            "ADVICE_MEASURE_DESCRIPTIONS",
            measures,
            "Measures without a description",
            "Describe what each one calculates.",
        ),
    ]
    .into_iter()
    .filter(|(_, names, ..)| !names.is_empty())
    .map(|(code, names, subject, action)| {
        let shown = names[..names.len().min(NAMED)].join(", ");
        let rest = match names.len().saturating_sub(NAMED) {
            0 => String::new(),
            rest => format!(" and {rest} more"),
        };
        Advice {
            code,
            message: format!("{subject} ({}): {shown}{rest}. {action}", names.len()),
        }
    })
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn codes(advice: &[Advice]) -> Vec<&str> {
        advice.iter().map(|advice| advice.code).collect()
    }

    #[test]
    fn a_blank_or_tidy_model_gets_no_advice() {
        assert!(review(&json!({}), &json!({}), &json!({})).is_empty());
        let tidy = json!({
            "entities": [{"name": "Sales", "fields": [
                {"name": "Amount", "data_type": "decimal", "hidden": true},
                {"name": "OrderId", "data_type": "integer", "is_key": true, "description": "Order."},
                {"name": "Fiscal Year", "data_type": "integer", "description": "Starts in July."}
            ]}],
            "metrics": [{"name": "Revenue", "description": "Net of returns.", "expression":
                {"kind": "agg", "children": [{"kind": "field_ref", "entity": "Sales", "name": "Amount"}]}}]
        });
        let page =
            json!({"pages": [{"visuals": [{"bindings": [{"field_name": "Sales.Fiscal Year"}]}]}]});
        assert_eq!(review(&tidy, &page, &json!({})), []);
    }

    #[test]
    fn each_rule_names_what_to_fix() {
        let semantic = json!({
            "entities": [
                {"name": "Sales", "fields": [
                    {"name": "Amount", "data_type": "decimal", "description": "Net."},
                    {"name": "Day", "data_type": "date", "description": "Order day."},
                    {"name": "Calculation_102907", "description": "Old", "data_type": "string", "hidden": true},
                    {"name": "Raw", "data_type": "string", "description": "Raw."}
                ]},
                {"name": "Returns", "fields": [
                    {"name": "Returned", "data_type": "datetime", "description": "Return time."},
                    {"name": "Reason", "data_type": "string"}
                ]}
            ],
            "metrics": [
                {"name": "Revenue", "expression": {"kind": "raw", "text": "SUM([Raw])"}},
                {"name": "Internal", "hidden": true}
            ]
        });
        let page = json!({"fields": ["Sales.Amount", "Day", "Returned", "Returns.Reason"]});
        let advice = review(&semantic, &page, &json!({}));
        assert_eq!(
            codes(&advice),
            [
                "ADVICE_UNUSED_COLUMNS",
                "ADVICE_NUMERIC_COLUMNS",
                "ADVICE_DATE_TABLE",
                "ADVICE_COLUMN_DESCRIPTIONS",
                "ADVICE_MEASURE_DESCRIPTIONS"
            ]
        );
        assert_eq!(
            advice[0].message,
            "Columns that no visual, measure, filter or relationship uses (1): Sales.Old. Hide or remove them."
        );
        assert!(advice[1].message.contains("(1): Sales.Amount."));
        assert!(advice[2].message.contains("(2): Sales, Returns."));
        assert!(advice[3].message.contains("(1): Returns.Reason."));
        assert!(advice[4].message.contains("(1): Revenue."));
    }

    #[test]
    fn a_shared_calendar_settles_the_dates_and_long_lists_are_shortened() {
        let fields: Vec<Value> = (0..8)
            .map(|index| json!({"name": format!("c{index}"), "data_type": "string"}))
            .collect();
        let semantic = json!({
            "entities": [
                {"name": "Sales", "fields": [{"name": "Day", "data_type": "date"}]},
                {"name": "Returns", "fields": [{"name": "Day", "data_type": "date"}]},
                {"name": "Calendar", "fields": [{"name": "Date", "data_type": "date", "is_key": true}]},
                {"name": "Wide", "fields": fields}
            ],
            "relationships": [
                {"from_entity": "Sales", "from_fields": ["Day"], "to_entity": "Calendar", "to_fields": ["Date"]},
                {"from_entity": "Returns", "from_fields": ["Day"], "to_entity": "Calendar", "to_fields": ["Date"]}
            ]
        });
        let advice = review(&semantic, &json!({}), &json!({}));
        assert_eq!(
            codes(&advice),
            ["ADVICE_UNUSED_COLUMNS", "ADVICE_COLUMN_DESCRIPTIONS"]
        );
        assert!(
            advice[0]
                .message
                .contains("(8): Wide.c0, Wide.c1, Wide.c2, Wide.c3, Wide.c4 and 3 more.")
        );
    }
}
