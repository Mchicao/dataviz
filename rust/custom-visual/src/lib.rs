use regex::Regex;
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;
use std::fmt::Write;
use std::sync::LazyLock;

pub const CUSTOM_VISUAL_SPEC_PROPERTY: &str = "custom_visual_spec";
pub const CUSTOM_VISUAL_CAPABILITIES_JSON: &str = include_str!("capabilities.json");
pub const V1: &str = "1.0.0";
pub const V2: &str = "2.0.0";
pub const DEFAULT_QUERY_CELL_BUDGET: i64 = 20_000;
pub const DEFAULT_RENDER_UNIT_BUDGET: i64 = 5_000;
pub const FIELD_ROLES: &[&str] = &[
    "x_axis",
    "y_axis",
    "color",
    "size",
    "label",
    "tooltip",
    "row",
    "column",
    "value",
    "series",
    "filter_target",
    "target_metric",
    "comparison_metric",
];

fn repr_string(text: &str) -> String {
    let quote = if text.contains('\'') && !text.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::from(quote);
    for c in text.chars() {
        match c {
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            '\\' => out.push_str("\\\\"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c if c.is_control() || (c != ' ' && dataviz_pycompat::is_space(c)) => {
                let n = u32::from(c);
                if n <= 0xff {
                    write!(out, "\\x{n:02x}").expect("string write");
                } else {
                    write!(out, "\\u{n:04x}").expect("string write");
                }
            }
            _ => out.push(c),
        }
    }
    out.push(quote);
    out
}

pub fn python_repr(value: &Value) -> String {
    match value {
        Value::String(text) => repr_string(text),
        Value::Null => "None".to_owned(),
        Value::Bool(value) => if *value { "True" } else { "False" }.to_owned(),
        Value::Array(items) => format!(
            "[{}]",
            items.iter().map(python_repr).collect::<Vec<_>>().join(", ")
        ),
        Value::Object(items) => format!(
            "{{{}}}",
            items
                .iter()
                .map(|(k, v)| format!("{}: {}", repr_string(k), python_repr(v)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        Value::Number(number) => number.to_string(),
    }
}

type Object = Map<String, Value>;

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Value(String),
    Type(String),
}

#[derive(Debug)]
pub struct CustomVisualSpec {
    pub normalized: Value,
    pub max_data_points: i64,
    pub roles: BTreeSet<String>,
    pub layer_render_units: Vec<i64>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Cost {
    pub query_cells: i64,
    pub render_units: i64,
    pub level: &'static str,
}

impl CustomVisualSpec {
    pub fn estimate_cost(&self, render_budget: i64, query_budget: i64) -> Cost {
        let query_cells = self.max_data_points * self.roles.len() as i64;
        let render_units = self
            .layer_render_units
            .iter()
            .map(|units| {
                if *units == 0 {
                    1
                } else {
                    self.max_data_points * units
                }
            })
            .sum();
        Cost {
            query_cells,
            render_units,
            level: if render_units > render_budget || query_cells > query_budget {
                "high"
            } else {
                "normal"
            },
        }
    }
}

const ROLE_KEYS: &[&str] = &[
    "theta_role",
    "x_role",
    "y_role",
    "y2_role",
    "series_role",
    "color_role",
    "size_role",
    "label_role",
    "tooltip_role",
];
const SPEC_KEYS: &[&str] = &["schema_version", "max_data_points", "layers"];
const XY: &[&str] = &["mark", "x_role", "y_role"];

fn object<'a>(value: &'a Value, name: &str) -> Result<&'a Object, Error> {
    value
        .as_object()
        .ok_or_else(|| Error::Type(format!("{name} must be an object")))
}

fn keys(obj: &Object, name: &str, required: &[&str], optional: &[&str]) -> Result<(), Error> {
    let mut unknown: Vec<_> = obj
        .keys()
        .map(String::as_str)
        .filter(|key| !required.contains(key) && !optional.contains(key))
        .collect();
    unknown.sort_unstable();
    let mut missing: Vec<_> = required
        .iter()
        .copied()
        .filter(|key| !obj.contains_key(*key))
        .collect();
    missing.sort_unstable();
    for (message, names) in [
        ("contains unknown field(s):", unknown),
        ("is missing required field(s):", missing),
    ] {
        if !names.is_empty() {
            let names = names
                .into_iter()
                .map(repr_string)
                .collect::<Vec<_>>()
                .join(", ");
            return Err(Error::Value(format!("{name} {message} [{names}]")));
        }
    }
    Ok(())
}

fn role<'a>(value: &'a Value, key: &str) -> Result<&'a str, Error> {
    let role = value
        .as_str()
        .ok_or_else(|| Error::Type(format!("custom visual layer {key} must be a string")))?;
    if !FIELD_ROLES.contains(&role) {
        return Err(Error::Value(format!(
            "custom visual layer {key} {} is not a canonical binding role",
            repr_string(role)
        )));
    }
    Ok(role)
}

fn choice(obj: &Object, key: &str, options: &[&str]) -> Result<(), Error> {
    if let Some(value) = obj.get(key)
        && !value.as_str().is_some_and(|v| options.contains(&v))
    {
        return Err(Error::Value(format!("invalid custom visual {key}")));
    }
    Ok(())
}

static UNSAFE_TEXT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)[<>{}\[\];:=`\\]|//|/\*|\*/|--|\b(?:www\.|(?:[a-z0-9-]+\.)+[a-z]{2,}\b|(?:select|insert|update|delete|merge|create|drop|alter|truncate|exec|execute|grant|revoke|union|import|export|function|const|var|let|throw)\s+|(?:alert|confirm|prompt|eval|fetch|url|expression)\s*\()|[a-z_$][a-z0-9_$.]*\(").expect("plain text pattern")
});

fn plain_text(obj: &Object, key: &str) -> Result<(), Error> {
    if let Some(value) = obj.get(key)
        && !value.as_str().is_some_and(|s| {
            s.chars().count() <= 80
                && (key != "title" || !s.trim().is_empty())
                && !s.chars().any(char::is_control)
                && !UNSAFE_TEXT.is_match(s)
        })
    {
        return Err(Error::Value(format!("invalid custom visual {key}")));
    }
    Ok(())
}

fn finite(obj: &Object, key: &str) -> Result<f64, Error> {
    obj[key]
        .as_f64()
        .filter(|n| n.is_finite())
        .ok_or_else(|| Error::Value(format!("custom visual {key} must be a finite number")))
}

fn check_v2_layer(obj: &Object, mark: &str) -> Result<(), Error> {
    if mark == "arc" {
        keys(
            obj,
            "custom visual layer",
            &["mark", "theta_role", "color_role"],
            &["label_role", "tooltip_role", "inner_radius", "color"],
        )?;
        if obj.contains_key("inner_radius") && !(0.0..=0.9).contains(&finite(obj, "inner_radius")?)
        {
            return Err(Error::Value(
                "custom visual inner_radius must be in [0, 0.9]".into(),
            ));
        }
        return Ok(());
    }
    let mut optional = vec!["axis", "color"];
    let required: &[&str] = match mark {
        "bar" | "line" | "area" | "point" | "text" => {
            optional.extend([
                "series_role",
                "color_role",
                "size_role",
                "label_role",
                "tooltip_role",
            ]);
            if matches!(mark, "bar" | "area") {
                optional.push("position");
            }
            if matches!(mark, "line" | "area") {
                optional.push("show_points");
            }
            XY
        }
        "rect" if obj.contains_key("y_min") || obj.contains_key("y_max") => {
            optional.push("label");
            &["mark", "y_min", "y_max"]
        }
        "rect" => {
            optional.extend(["series_role", "color_role", "tooltip_role"]);
            &["mark", "x_role", "y_role", "y2_role"]
        }
        "rule" => {
            optional.push("label");
            if obj.contains_key("value") {
                &["mark", "value"]
            } else {
                optional.push("x_role");
                &["mark", "y_role"]
            }
        }
        _ => return Err(Error::Value("invalid custom visual mark".into())),
    };
    keys(obj, "custom visual layer", required, &optional)?;
    choice(obj, "axis", &["left", "right"])?;
    choice(obj, "position", &["group", "stack", "overlay"])?;
    plain_text(obj, "label")?;
    if obj.contains_key("value") {
        finite(obj, "value")?;
    }
    if obj.contains_key("y_min") {
        let min = finite(obj, "y_min")?;
        let max = finite(obj, "y_max")?;
        if min > max
            || (min == max
                && matches!((obj["y_min"].as_i64(), obj["y_max"].as_i64()), (Some(a), Some(b)) if a > b))
        {
            return Err(Error::Value("custom visual y_min must be <= y_max".into()));
        }
    }
    Ok(())
}

fn parse_layer(raw: &Value, version: &str, roles: &mut BTreeSet<String>) -> Result<i64, Error> {
    let obj = object(raw, "custom visual layer")?;
    if version == V1 {
        keys(obj, "custom visual layer", XY, &["color", "show_points"])?;
    }
    let mark = raw["mark"]
        .as_str()
        .ok_or_else(|| Error::Type("custom visual layer mark must be a string".into()))?;
    match version {
        V1 if !matches!(mark, "bar" | "line" | "area" | "point") => {
            return Err(Error::Value(format!(
                "custom visual layer mark must be one of ['area', 'bar', 'line', 'point'], got {}",
                repr_string(mark)
            )));
        }
        V1 => {}
        V2 => check_v2_layer(obj, mark)?,
        _ => return Err(Error::Value("invalid custom visual schema_version".into())),
    }
    if let Some(color) = obj.get("color").filter(|c| version == V2 || !c.is_null())
        && !color.as_str().is_some_and(|c| {
            c.len() == 7
                && c.starts_with('#')
                && c.as_bytes()[1..].iter().all(u8::is_ascii_hexdigit)
        })
    {
        return Err(Error::Value(format!(
            "custom visual layer color must be '#RRGGBB', got {}",
            python_repr(color)
        )));
    }
    if let Some(points) = obj.get("show_points")
        && !(points.is_boolean() || version == V1 && points.is_null())
    {
        return Err(Error::Type(
            "custom visual layer show_points must be a bool".into(),
        ));
    }
    for &key in ROLE_KEYS {
        if let Some(value) = obj.get(key) {
            roles.insert(role(value, key)?.to_owned());
        }
    }
    if obj.contains_key("value") || obj.contains_key("y_min") {
        return Ok(0);
    }
    let overlay = matches!(mark, "line" | "area") && raw["show_points"].as_bool() == Some(true);
    Ok(1 + i64::from(overlay) + i64::from(obj.contains_key("label_role")))
}

pub fn layer_render_units(layer: &Value, version: &str) -> Result<i64, Error> {
    parse_layer(layer, version, &mut BTreeSet::new())
}

fn check_options(obj: &Object, roles: &BTreeSet<String>) -> Result<(), Error> {
    if let Some(axes) = obj.get("axes") {
        let axes = object(axes, "custom visual axes")?;
        keys(axes, "custom visual axes", &[], &["left", "right"])?;
        for axis in axes.values() {
            let axis = object(axis, "custom visual axis")?;
            keys(axis, "custom visual axis", &[], &["format", "title"])?;
            choice(
                axis,
                "format",
                &["number", "currency", "percent", "compact"],
            )?;
            plain_text(axis, "title")?;
        }
    }
    choice(obj, "palette", &["categorical", "sequential", "diverging"])?;
    if let Some(selection) = obj.get("selection") {
        let selection = object(selection, "custom visual selection")?;
        keys(selection, "custom visual selection", &["role"], &[])?;
        if !roles.contains(role(&selection["role"], "role")?) {
            return Err(Error::Value(
                "custom visual selection must reference a layer role".into(),
            ));
        }
    }
    Ok(())
}

pub fn parse_spec(raw: &Value) -> Result<CustomVisualSpec, Error> {
    let obj = object(raw, CUSTOM_VISUAL_SPEC_PROPERTY)?;
    let version = raw["schema_version"].as_str().unwrap_or_default();
    let optional: &[&str] = if version == V2 {
        &["axes", "palette", "selection"]
    } else {
        &[]
    };
    keys(obj, CUSTOM_VISUAL_SPEC_PROPERTY, SPEC_KEYS, optional)?;
    if !matches!(version, V1 | V2) {
        return Err(Error::Value(format!(
            "custom_visual_spec schema_version must be '1.0.0' or '2.0.0', got {}",
            python_repr(&raw["schema_version"])
        )));
    }
    let points = raw["max_data_points"]
        .as_number()
        .map(ToString::to_string)
        .filter(|s| !s.contains(['.', 'E', 'e']))
        .ok_or_else(|| Error::Type("custom_visual_spec.max_data_points must be an int".into()))?;
    let max_data_points = points
        .parse::<i64>()
        .ok()
        .filter(|n| (1..=50_000).contains(n))
        .ok_or_else(|| {
            Error::Value(format!(
                "custom_visual_spec.max_data_points must be in [1, 50000], got {points}"
            ))
        })?;
    let layers = raw["layers"]
        .as_array()
        .ok_or_else(|| Error::Type("custom_visual_spec.layers must be a list".into()))?;
    if !(1..=6).contains(&layers.len()) {
        return Err(Error::Value(format!(
            "custom_visual_spec.layers must contain between 1 and 6 layers, got {}",
            layers.len()
        )));
    }
    let mut roles = BTreeSet::new();
    let mut units = Vec::with_capacity(layers.len());
    let mut normalized_layers = Vec::with_capacity(layers.len());
    let polar = layers[0]["mark"] == "arc";
    for layer in layers {
        units.push(parse_layer(layer, version, &mut roles)?);
        if (layer["mark"] == "arc") != polar {
            return Err(Error::Value(
                "custom visual cannot mix polar and Cartesian layers".into(),
            ));
        }
        let mut normalized = json!({"mark": layer["mark"]});
        for &key in ROLE_KEYS.iter().chain(
            [
                "color",
                "show_points",
                "axis",
                "position",
                "value",
                "y_min",
                "y_max",
                "label",
                "inner_radius",
            ]
            .iter(),
        ) {
            if !layer[key].is_null() {
                normalized[key] = layer[key].clone();
            } else if version == V2 && !polar && key == "axis" {
                normalized[key] = json!("left");
            }
        }
        normalized_layers.push(normalized);
    }
    check_options(obj, &roles)?;
    let mut normalized = json!({"schema_version": version, "max_data_points": max_data_points, "layers": normalized_layers});
    for &key in optional {
        if let Some(value) = obj.get(key) {
            normalized[key] = value.clone();
        }
    }
    Ok(CustomVisualSpec {
        normalized,
        max_data_points,
        roles,
        layer_render_units: units,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(layers: Value) -> Value {
        json!({"schema_version": V2, "max_data_points": 1000, "layers": layers})
    }

    #[test]
    fn capabilities_match_the_closed_grammar() {
        let descriptor: Value = serde_json::from_str(CUSTOM_VISUAL_CAPABILITIES_JSON).unwrap();
        assert_eq!(
            descriptor,
            json!({
                "schema_versions": [V1, V2],
                "cartesian_marks": ["bar", "line", "area", "point", "text", "rect", "rule"],
                "polar_marks": ["arc"],
                "roles": FIELD_ROLES,
                "axes_formats": ["number", "currency", "percent", "compact"],
                "palettes": ["categorical", "sequential", "diverging"],
                "positions": ["group", "stack", "overlay"],
                "budgets": {
                    "max_data_points": 50000,
                    "max_layers": 6,
                    "render_unit_budget": DEFAULT_RENDER_UNIT_BUDGET,
                    "query_cell_budget": DEFAULT_QUERY_CELL_BUDGET,
                },
                "approval_policy": "high_cost_always_pending"
            })
        );
    }

    #[test]
    fn pie_and_donut_preserve_polar_roles_and_charge_labels_per_row() {
        let mut raw = spec(json!([
            {"mark":"arc","theta_role":"value","color_role":"row"},
            {"mark":"arc","theta_role":"value","color_role":"row","inner_radius":0},
            {"mark":"arc","theta_role":"value","color_role":"row","inner_radius":0.9,
             "color":"#Aa00ff","label_role":"label","tooltip_role":"tooltip"}
        ]));
        raw["selection"] = json!({"role":"value"});
        raw["palette"] = json!("categorical");
        let parsed = parse_spec(&raw).unwrap();
        assert_eq!(parsed.normalized, raw);
        assert_eq!(
            json!(parsed.roles),
            json!(["label", "row", "tooltip", "value"])
        );
        assert_eq!(parsed.layer_render_units, [1, 1, 2]);
        assert_eq!(
            parsed.estimate_cost(3999, 4000),
            Cost {
                query_cells: 4000,
                render_units: 4000,
                level: "high"
            }
        );
        assert_eq!(parsed.estimate_cost(4000, 4000).level, "normal");
    }

    #[test]
    fn arcs_are_closed_and_cannot_mix_with_cartesian_layers() {
        let arc = json!({"mark":"arc","theta_role":"value","color_role":"row"});
        let bar = json!({"mark":"bar","x_role":"row","y_role":"value"});
        assert!(parse_spec(&spec(json!(vec![arc.clone(); 6]))).is_ok());
        for layers in [
            json!([bar, arc]),
            json!([arc, bar]),
            json!(vec![arc.clone(); 7]),
        ] {
            assert!(parse_spec(&spec(layers)).is_err());
        }
        assert!(layer_render_units(&arc, V1).is_err());
        for key in ["theta_role", "color_role"] {
            let mut layer = arc.clone();
            layer.as_object_mut().unwrap().remove(key);
            assert!(layer_render_units(&layer, V2).is_err());
            layer[key] = json!("unknown");
            assert!(layer_render_units(&layer, V2).is_err());
        }
        for (key, value) in [
            ("axis", json!("left")),
            ("x_role", json!("row")),
            ("show_points", json!(false)),
            ("position", json!("stack")),
            ("color", json!("red")),
            ("inner_radius", json!(null)),
            ("inner_radius", json!(false)),
            ("inner_radius", json!("0.5")),
            ("inner_radius", json!(-0.01)),
            ("inner_radius", json!(0.9001)),
        ] {
            let mut layer = arc.clone();
            layer[key] = value;
            assert!(layer_render_units(&layer, V2).is_err(), "{layer}");
        }
    }

    #[test]
    fn v1_preserves_nullable_fields_and_legacy_overlay_policy() {
        let raw = json!({"schema_version": V1, "max_data_points": 1000, "layers": [
            {"mark":"bar","x_role":"x_axis","y_role":"value","show_points":true,"color":null},
            {"mark":"area","x_role":"x_axis","y_role":"value","show_points":true}
        ]});
        let parsed = parse_spec(&raw).unwrap();
        let mut expected = raw;
        expected["layers"][0]
            .as_object_mut()
            .unwrap()
            .remove("color");
        assert_eq!(parsed.normalized, expected);
        assert_eq!(
            parsed.estimate_cost(3000, 2000),
            Cost {
                query_cells: 2000,
                render_units: 3000,
                level: "normal"
            }
        );
        expected["layers"][0]["axis"] = json!("left");
        assert!(parse_spec(&expected).is_err());
    }

    #[test]
    fn dual_axes_and_constants_charge_once() {
        let mut raw = spec(json!([
            {"mark":"area","x_role":"row","y_role":"value","position":"stack","show_points":true,"label_role":"label","series_role":"series"},
            {"mark":"rect","x_role":"row","y_role":"value","y2_role":"comparison_metric","axis":"right","tooltip_role":"tooltip"},
            {"mark":"rule","y_role":"value","color":"#aacC00"},
            {"mark":"rule","value":0,"label":"Target"},
            {"mark":"rect","y_min":-2.5,"y_max":0}
        ]));
        raw["axes"] =
            json!({"left":{"title":"Price","format":"currency"},"right":{"format":"percent"}});
        raw["selection"] = json!({"role":"series"});
        raw["palette"] = json!("diverging");
        let parsed = parse_spec(&raw).unwrap();
        assert_eq!(parsed.normalized["layers"][0]["axis"], "left");
        assert_eq!(parsed.layer_render_units, [3, 1, 1, 0, 0]);
        assert_eq!(
            parsed.estimate_cost(DEFAULT_RENDER_UNIT_BUDGET, DEFAULT_QUERY_CELL_BUDGET),
            Cost {
                query_cells: 6000,
                render_units: 5002,
                level: "high"
            }
        );
        assert_eq!(parsed.estimate_cost(5002, 5999).level, "high");
        assert_eq!(parsed.estimate_cost(5002, 6000).level, "normal");
        raw["selection"]["role"] = json!("color");
        assert!(parse_spec(&raw).is_err());
    }

    #[test]
    fn closed_union_and_bounds() {
        for layer in [
            json!({"mark":"text","x_role":"row","y_role":"value","position":"stack"}),
            json!({"mark":"bar","x_role":"row","y_role":"value","show_points":false}),
            json!({"mark":"point","x_role":"row","y_role":"value","color":"red"}),
            json!({"mark":"line","x_role":"row","y_role":"value","show_points":1}),
            json!({"mark":"rule","value":false}),
            json!({"mark":"rule","value":3,"y_role":"value"}),
            json!({"mark":"rule","value":1,"label":"<script>"}),
            json!({"mark":"rule","value":1,"label":"SELECT 1"}),
            json!({"mark":"rect","y_min":2,"y_max":1}),
            json!({"mark":"rect","y_min":0,"y_max":1,"x_role":"row"}),
            json!({"mark":"rect","x_role":"row","y_role":"value"}),
            json!({"mark":"rule","y_role":"bogus"}),
        ] {
            assert!(parse_spec(&spec(json!([layer]))).is_err(), "{layer}");
        }
        for layers in [json!([]), json!(vec![json!({"mark":"rule","value":1}); 7])] {
            assert!(parse_spec(&spec(layers)).is_err());
        }
        let mut raw = spec(json!([{"mark":"rule","value":1}]));
        for points in [json!(true), json!(0), json!(50001), json!(1.0)] {
            raw["max_data_points"] = points;
            assert!(parse_spec(&raw).is_err());
        }
    }
}
