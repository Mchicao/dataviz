use crate::Result;
use serde_json::{Map, Value, json};

pub const MAX_INLINE_VALUES: usize = 8;
const MAX_FORMAT: usize = 256;
const REFERENCE: &str = "field:__inline_";

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RankedValue<'a> {
    pub position: usize,
    pub entity: &'a str,
    pub key: &'a str,
    pub column: Option<&'a str>,
    pub measure: &'a str,
    pub is_descending: bool,
    pub format: Option<&'a str>,
}

pub fn inline_reference(position: usize) -> String {
    format!("{REFERENCE}{position}")
}

fn inline_role(position: usize) -> String {
    match position {
        1 => "value".to_owned(),
        _ => format!("value_{position}"),
    }
}

fn node(kind: &str, name: &str, entity: &str, children: Vec<Value>) -> Value {
    json!({"kind":kind,"name":name,"entity":entity,"value":null,"data_type":"unknown","op":"","distinct":false,"children":children})
}

fn modify(name: &str, children: Vec<Value>) -> Value {
    node("modify", name, "", children)
}

fn literal(value: Value) -> Value {
    let mut literal = node("literal", "", "", vec![]);
    literal["value"] = value;
    literal
}

impl<'a> RankedValue<'a> {
    fn read(value: &'a Value) -> Option<Self> {
        let known = [
            "value_ref",
            "entity",
            "key",
            "column",
            "measure",
            "direction",
            "format_string",
        ];
        let entry = value.as_object()?;
        if entry.keys().any(|key| !known.contains(&key.as_str())) {
            return None;
        }
        let filled = |key: &str| {
            entry
                .get(key)?
                .as_str()
                .filter(|text| !text.trim().is_empty())
        };
        let optional = |key: &str| match entry.get(key) {
            None => Some(None),
            Some(_) => filled(key).map(Some),
        };
        let reference = filled("value_ref")?;
        let position = (1..=MAX_INLINE_VALUES).find(|at| inline_reference(*at) == reference)?;
        let key = filled("key")?;
        let format = optional("format_string")?;
        let column = optional("column")?;
        let is_consistent = column.is_none_or(|_| format.is_none())
            && format.is_none_or(|format| format.len() <= MAX_FORMAT);
        is_consistent.then_some(Self {
            position,
            entity: filled("entity")?,
            key,
            column,
            measure: filled("measure")?,
            is_descending: match filled("direction")? {
                "desc" => true,
                "asc" => false,
                _ => return None,
            },
            format,
        })
    }

    pub fn to_value(&self) -> Value {
        let mut out = Map::from_iter([
            (
                "value_ref".to_owned(),
                json!(inline_reference(self.position)),
            ),
            ("entity".to_owned(), json!(self.entity)),
            ("key".to_owned(), json!(self.key)),
        ]);
        if let Some(column) = self.column {
            out.insert("column".to_owned(), json!(column));
        }
        out.insert("measure".to_owned(), json!(self.measure));
        let direction = if self.is_descending { "desc" } else { "asc" };
        out.insert("direction".to_owned(), json!(direction));
        if let Some(format) = self.format {
            out.insert("format_string".to_owned(), json!(format));
        }
        Value::Object(out)
    }

    pub fn alias(&self) -> String {
        inline_reference(self.position)["field:".len()..].to_owned()
    }

    pub fn expression(&self) -> Value {
        let field = |name: &str| node("field_ref", name, self.entity, vec![]);
        let measure = node("measure_ref", self.measure, "", vec![]);
        let mut is_known = node(
            "binary",
            "",
            "",
            vec![measure.clone(), literal(Value::Null)],
        );
        is_known["op"] = json!("ne");
        let competing = modify(
            "filter_values",
            vec![modify("table_values", vec![field(self.key)]), is_known],
        );
        let order = if self.is_descending {
            modify("descending", vec![measure.clone()])
        } else {
            measure.clone()
        };
        let top = modify("top_values", vec![competing, literal(json!(1)), order]);
        let kept = modify("among_values", vec![field(self.key), top]);
        let shown = match self.column {
            None => measure,
            Some(column) => modify(
                "min_values",
                vec![
                    modify("row_value", vec![field(column)]),
                    modify("table_values", vec![field(column)]),
                ],
            ),
        };
        modify("add_filter", vec![shown, kept])
    }
}

pub fn ranked_values(properties: &Value) -> Result<Vec<RankedValue<'_>>> {
    let Some(entries) = properties.get("inline_values") else {
        return Ok(Vec::new());
    };
    let values = entries
        .as_array()
        .filter(|entries| (1..=MAX_INLINE_VALUES).contains(&entries.len()))
        .and_then(|entries| {
            entries
                .iter()
                .map(RankedValue::read)
                .collect::<Option<Vec<_>>>()
        })
        .filter(|values| {
            values
                .windows(2)
                .all(|pair| pair[0].position < pair[1].position)
        });
    values.ok_or_else(|| "inline values".into())
}

pub fn check_inline_values(visual: &Value) -> Result<()> {
    let ranked = ranked_values(&visual["properties"])?;
    let Some(last) = ranked.last() else {
        return Ok(());
    };
    let bindings = visual["bindings"].as_array().ok_or("bindings")?;
    let count = bindings.len() + ranked.len();
    let is_plain = bindings.iter().all(|binding| {
        binding["role"] == "value"
            && binding["aggregation"].is_null()
            && binding["sort_order"].is_null()
    });
    if visual["intent"] != "text_box"
        || count > MAX_INLINE_VALUES
        || last.position > count
        || !is_plain
    {
        return Err("inline values".into());
    }
    Ok(())
}

pub fn inline_roles(plain: &[String], ranked: &[RankedValue<'_>]) -> Vec<(String, String)> {
    let mut plain = plain.iter();
    (1..=plain.len() + ranked.len())
        .filter_map(|position| {
            let reference = if ranked.iter().any(|value| value.position == position) {
                inline_reference(position)
            } else {
                plain.next()?.clone()
            };
            Some((inline_role(position), reference))
        })
        .collect()
}
