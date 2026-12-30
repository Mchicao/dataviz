use super::HierarchyColumns;
use super::background::{ReportTheme, resolve_theme_data_color};
use serde_json::{Map, Value, json};
use std::collections::HashMap;

const RULES: [(&str, &[&str]); 4] = [
    ("values", &["backColor", "fontColor", "icon", "webURL"]),
    ("rowHeaders", &["backColor", "fontColor", "icon", "webURL"]),
    ("columnFormatting", &["dataBars"]),
    ("dataPoint", &["fill"]),
];
const LINES: [&str; 8] = [
    "referenceLine",
    "xAxisReferenceLine",
    "y1AxisReferenceLine",
    "y2AxisReferenceLine",
    "trend",
    "ratioLine",
    "forecast",
    "error",
];
const COMPUTED: [&str; 5] = [
    "FillRule",
    "Conditional",
    "Measure",
    "Aggregation",
    "Column",
];
const SCALE_COLORS: [(&str, &str); 3] = [
    ("'minColor'", "minimum"),
    ("'midColor'", "center"),
    ("'maxColor'", "maximum"),
];

#[derive(Default)]
pub(super) struct Formatting {
    pub entries: Vec<Value>,
    pub is_partial: bool,
    pub ambiguous_fields: bool,
}

struct Source<'a> {
    fields: HashMap<&'a str, &'a Value>,
    levels: &'a HierarchyColumns,
    theme: &'a ReportTheme,
}

fn is_computed(value: &Value) -> bool {
    match value {
        Value::Object(map) => map
            .iter()
            .any(|(key, value)| COMPUTED.contains(&key.as_str()) || is_computed(value)),
        Value::Array(items) => items.iter().any(is_computed),
        _ => false,
    }
}

fn is_off(properties: &Map<String, Value>) -> bool {
    properties.is_empty()
        || ["show", "enabled"].iter().any(|key| {
            properties
                .get(*key)
                .is_some_and(|flag| flag["expr"]["Literal"]["Value"] == "false")
        })
}

impl Source<'_> {
    fn level(&self, level: &Value) -> Option<Value> {
        let hierarchy = &level["Expression"]["Hierarchy"];
        let key = vec![
            hierarchy["Expression"]["SourceRef"]["Entity"]
                .as_str()?
                .to_owned(),
            hierarchy["Hierarchy"].as_str()?.to_owned(),
            level["Level"].as_str()?.to_owned(),
        ];
        let (entity, field) = self.levels.get(&key)?.as_ref()?;
        Some(json!({"Column": {
            "Expression": {"SourceRef": {"Entity": entity}},
            "Property": field,
        }}))
    }

    fn portable(&self, value: &Value) -> Option<Value> {
        let map = match value {
            Value::Object(map) => map,
            Value::Array(items) => return items.iter().map(|item| self.portable(item)).collect(),
            scalar => return Some(scalar.clone()),
        };
        if let Some(shown) = map.get("SelectRef") {
            let field = self.fields.get(shown["ExpressionName"].as_str()?)?;
            return Some(json!({"SelectRef": {"Field": self.portable(field)?}}));
        }
        if let Some(level) = map.get("HierarchyLevel")
            && let Some(column) = self.level(level)
        {
            return Some(column);
        }
        let color = map
            .get("ThemeDataColor")
            .and_then(|color| resolve_theme_data_color(color, self.theme))
            .or_else(|| {
                let token = map.get("Literal")?["Value"].as_str()?;
                let (_, name) = SCALE_COLORS.iter().find(|(name, _)| *name == token)?;
                self.theme.color(name).map(str::to_owned)
            });
        if let Some(color) = color {
            return Some(json!({"Literal": {"Value": format!("'{color}'")}}));
        }
        map.iter()
            .map(|(key, value)| Some((key.clone(), self.portable(value)?)))
            .collect::<Option<Map<_, _>>>()
            .map(Value::Object)
    }

    fn selector(&self, selector: &Value) -> Option<Value> {
        let mut selector = selector.clone();
        if let Some(map) = selector.as_object_mut()
            && let Some(name) = map.remove("metadata")
        {
            let field = *self.fields.get(name.as_str()?)?;
            map.insert("field".to_owned(), field.clone());
        }
        self.portable(&selector)
    }
}

pub(super) fn native_formatting(
    raw: &Value,
    levels: &HierarchyColumns,
    theme: &ReportTheme,
) -> Formatting {
    let mut kept = Formatting::default();
    let saved = &raw["pbix_format"];
    let fields = match saved["fields"].as_object() {
        Some(fields) => fields
            .iter()
            .map(|(name, field)| (name.as_str(), field))
            .collect(),
        None => raw["visual"]["query"]["queryState"]
            .as_object()
            .into_iter()
            .flat_map(Map::values)
            .filter_map(|role| role["projections"].as_array())
            .flatten()
            .filter_map(|item| Some((item["queryRef"].as_str()?, item.get("field")?)))
            .fold(HashMap::new(), |mut fields, (name, field)| {
                if fields.insert(name, field).is_some() {
                    kept.ambiguous_fields = true;
                }
                fields
            }),
    };
    let source = Source {
        fields,
        levels,
        theme,
    };
    let objects = saved.get("objects").unwrap_or(&raw["visual"]["objects"]);
    let mut cards: Vec<(&String, &Value)> = objects.as_object().into_iter().flatten().collect();
    cards.sort_unstable_by_key(|(card, _)| *card);
    for (card, entries) in cards {
        let rules = RULES.iter().find(|(name, _)| name == card);
        let is_line = LINES.contains(&card.as_str());
        for entry in entries.as_array().into_iter().flatten() {
            let Some(properties) = entry["properties"].as_object() else {
                continue;
            };
            if is_line && is_off(properties) {
                continue;
            }
            let mut written = Map::new();
            for (name, value) in properties {
                let is_kept =
                    is_line || rules.is_some_and(|(_, names)| names.contains(&name.as_str()));
                if !is_line && name != "dataBars" && !is_computed(value) {
                    continue;
                }
                match source.portable(value).filter(|_| is_kept) {
                    Some(value) => {
                        written.insert(name.clone(), value);
                    }
                    None => kept.is_partial |= is_kept || is_computed(&value["solid"]["color"]),
                }
            }
            if written.is_empty() {
                continue;
            }
            let mut item = json!({"card": card, "properties": written});
            if let Some(selector) = entry.get("selector").filter(|value| !value.is_null()) {
                let Some(selector) = source.selector(selector) else {
                    kept.is_partial = true;
                    continue;
                };
                item["selector"] = selector;
            }
            kept.entries.push(item);
        }
    }
    if !dataviz_render_plan::fits_native_formatting(&kept.entries) {
        kept.entries.clear();
        kept.is_partial = true;
    }
    kept
}
