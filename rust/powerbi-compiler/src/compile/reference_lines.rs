use serde_json::{Map, Value, json};

const MAX_LINES: usize = 16;
const KINDS: [&str; 9] = [
    "area",
    "bar",
    "column",
    "combo",
    "line",
    "scatter",
    "stacked_area",
    "stacked_bar",
    "stacked_column",
];
const CARDS: [&str; 8] = [
    "error",
    "forecast",
    "ratioLine",
    "referenceLine",
    "trend",
    "xAxisReferenceLine",
    "y1AxisReferenceLine",
    "y2AxisReferenceLine",
];

pub(super) struct Shown<'a> {
    pub(super) kind: &'a str,
    pub(super) roles: &'a [(String, String)],
    pub(super) aggregates: &'a [Option<&'static str>],
}

fn property(field: &Value) -> Option<&str> {
    let inner = &field["Aggregation"]["Expression"];
    let field = if inner.is_object() { inner } else { field };
    let column = &field["Column"]["Property"];
    field["Measure"]["Property"].as_str().or(column.as_str())
}

impl Shown<'_> {
    fn is_measure(&self, index: usize) -> bool {
        self.roles[index].1.starts_with("measure:")
            || self.aggregates.get(index).copied().flatten().is_some()
    }

    fn line_measure(&self, field: &Value) -> Option<&str> {
        let has_other = (0..self.roles.len())
            .any(|index| self.roles[index].0.starts_with("tooltip") && self.is_measure(index));
        self.only_measure().filter(|measure| {
            let name = measure.split_once(':').map_or(*measure, |(_, name)| name);
            !has_other || property(field) == Some(name)
        })
    }

    fn only_measure(&self) -> Option<&str> {
        let mut fields = 0;
        let mut measures = Vec::new();
        for (index, (role, reference)) in self.roles.iter().enumerate() {
            if role.starts_with("tooltip") {
                continue;
            }
            if self.is_measure(index) {
                measures.push(reference.as_str());
            } else {
                fields += 1;
            }
        }
        let [measure] = measures[..] else {
            return None;
        };
        let uses = self.roles.iter().filter(|role| role.1 == measure).count();
        (fields == 1 && uses == 1 && self.kind != "scatter").then_some(measure)
    }

    fn line(&self, card: &str, properties: &Value) -> Option<Value> {
        let literal = |name: &str| properties[name]["expr"]["Literal"]["Value"].as_str();
        let quoted = |name: &str| {
            let text = literal(name)?.strip_prefix('\'')?.strip_suffix('\'')?;
            Some(text.replace("''", "'"))
        };
        let mut line = Map::new();
        line.insert("native".into(), json!(true));
        line.insert("scope".into(), json!("table"));
        if card == "referenceLine" {
            let aggregation = &properties["value"]["expr"]["Aggregation"];
            let compute = match aggregation["Function"].as_u64()? {
                1 => "average",
                3 => "min",
                4 => "max",
                6 => "median",
                _ => return None,
            };
            let field = &aggregation["Expression"]["SelectRef"]["Field"];
            let measure = self.line_measure(field).filter(|_| field.is_object())?;
            line.insert("axis".into(), json!("value"));
            line.insert("compute".into(), json!(compute));
            line.insert("measure".into(), json!(measure));
        } else {
            let axis = match card {
                "y1AxisReferenceLine" => "value",
                "y2AxisReferenceLine" if self.kind == "combo" => "second",
                "xAxisReferenceLine" if self.kind == "scatter" => "x",
                _ => return None,
            };
            let value = literal("value")?
                .trim_end_matches(['D', 'L', 'M'])
                .parse::<f64>()
                .ok()
                .filter(|value| value.is_finite())?;
            line.insert("axis".into(), json!(axis));
            line.insert("compute".into(), json!("constant"));
            line.insert("value".into(), json!(value));
        }
        let is_labelled = literal("dataLabelShow") == Some("true");
        line.insert("show_label".into(), json!(is_labelled));
        if is_labelled {
            let name = quoted("displayName").unwrap_or_default();
            let label = match quoted("dataLabelText").as_deref() {
                Some("Name") => name,
                Some("ValueAndName") => format!("{name} <Value>"),
                _ => "<Value>".to_owned(),
            };
            line.insert("label".into(), json!(label));
        }
        let color = properties["lineColor"]["solid"]["color"]["expr"]["Literal"]["Value"]
            .as_str()
            .map(|color| color.trim_matches('\''))
            .filter(|color| color.starts_with('#'));
        if let Some(color) = color {
            line.insert("color".into(), json!(color));
        }
        let style = quoted("style").unwrap_or_default();
        let style = match style.as_str() {
            "solid" | "dotted" => style.as_str(),
            _ => "dashed",
        };
        line.insert("style".into(), json!(style));
        Some(Value::Object(line))
    }
}

pub(super) fn reference_lines(entries: &[Value], shown: &Shown) -> (Vec<Value>, bool) {
    let mut lines = Vec::new();
    let mut has_lost = false;
    for entry in entries {
        let card = entry["card"].as_str().unwrap_or("");
        if !CARDS.contains(&card) {
            continue;
        }
        let line = (KINDS.contains(&shown.kind) && lines.len() < MAX_LINES)
            .then_some(entry)
            .and_then(|entry| shown.line(card, &entry["properties"]));
        match line {
            Some(line) => lines.push(line),
            None => has_lost = true,
        }
    }
    (lines, has_lost)
}
