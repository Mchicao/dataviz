use super::projection_role;
use serde_json::{Value, json};

const GAUGE_ROLES: [&str; 5] = ["value", "target_metric", "min", "max", "tooltip"];

fn descriptor<'a>(role: &str, raw: &'a Value) -> Option<&'a Value> {
    raw["dataRoles"].as_array()?.iter().take(256).find(|item| {
        item["name"]
            .as_str()
            .is_some_and(|s| s.eq_ignore_ascii_case(role))
    })
}

fn explicit_role(role: &str, kind: &str, raw: &Value) -> Option<&'static str> {
    if let Some(found) = descriptor(role, raw)
        .and_then(|item| item["displayName"].as_str())
        .map(|label| label.replace(' ', "").to_ascii_lowercase())
        .and_then(|label| projection_role(&label, kind))
    {
        return Some(found);
    }
    projection_role(role, kind)
}

pub(super) fn source_role(role: &str, kind: &str, raw: &Value) -> Option<&'static str> {
    if let Some(found) = explicit_role(role, kind, raw) {
        return Some(found);
    }
    if let Some(descriptor) = descriptor(role, raw) {
        let measure = descriptor["kind"] == 1 || descriptor["kind"] == "Measure";
        return projection_role(if measure { "values" } else { "category" }, kind);
    }
    matches!(
        kind,
        "table"
            | "custom_visual"
            | "gantt"
            | "sankey"
            | "sunburst"
            | "radar"
            | "word_cloud"
            | "heatmap"
            | "multi_row_card"
            | "bullet"
            | "histogram"
            | "box_plot"
            | "lollipop"
    )
    .then_some("value")
}

pub(super) fn gauge_role(role: &str, raw: &Value) -> Option<&'static str> {
    if descriptor(role, raw).is_some_and(|d| d["kind"] == 0 || d["kind"] == "Grouping") {
        return None;
    }
    explicit_role(&role.to_ascii_lowercase(), "gauge", raw)
        .filter(|found| GAUGE_ROLES.contains(found))
}

pub fn readable_title(native: &str) -> String {
    let known = match native {
        "pythonVisual" => "Python",
        "scriptVisual" => "R",
        "scorecard" => "Scorecard",
        "rdlVisual" => "Paginated report",
        "pageNavigator" => "Page navigator",
        "bookmarkNavigator" => "Bookmark navigator",
        "aiNarratives" => "Smart narrative",
        _ => "",
    };
    if !known.is_empty() {
        return known.to_owned();
    }
    let token = native.to_ascii_lowercase();
    for (prefix, name) in [
        ("deneb", "Deneb"),
        ("betadeneb", "Deneb"),
        ("powerapps", "Power Apps"),
        ("powerautomate", "Power Automate"),
        ("flowvisual", "Power Automate"),
    ] {
        if token.starts_with(prefix) {
            return name.to_owned();
        }
    }
    let end = native
        .find(|c: char| !c.is_ascii_alphabetic())
        .unwrap_or(native.len());
    if end > 3 {
        native[..end].to_owned()
    } else {
        "Custom visual".to_owned()
    }
}

fn unquote(s: &str) -> String {
    s.strip_prefix('\'')
        .and_then(|s| s.strip_suffix('\''))
        .unwrap_or(s)
        .replace("''", "'")
}

fn property(raw: &Value, group: &str, key: &str) -> Option<String> {
    raw["visual"]["objects"][group]
        .as_array()?
        .iter()
        .take(64)
        .filter(|v| v["selector"].is_null() || v["selector"]["id"] == "default")
        .find_map(|v| {
            let value = &v["properties"][key];
            let literal = value
                .pointer("/solid/color/expr/Literal/Value")
                .or_else(|| value.pointer("/expr/Literal/Value"))?
                .as_str()?;
            Some(unquote(literal))
        })
}

pub(super) fn shape(raw: &Value) -> Value {
    let get = |group, key| property(raw, group, key);
    let form = get("shape", "tileShape")
        .or_else(|| get("general", "shapeType"))
        .unwrap_or_default()
        .to_ascii_lowercase();
    let form = match form.as_str() {
        "rectanglerounded" | "roundedrectangle" | "roundrect" => "rounded_rectangle",
        "oval" | "circle" | "ellipse" => "ellipse",
        "triangle" | "righttriangle" | "isoscelestriangle" => "triangle",
        "line" => "line",
        "pentagon" => "pentagon",
        "hexagon" => "hexagon",
        "chevron" => "chevron",
        "heart" => "heart",
        "speechbubble" | "callout" => "speech_bubble",
        s if s.contains("arrow") => "arrow",
        s if s.contains("star") => "star",
        _ => "rectangle",
    };
    let number = |group, key| {
        get(group, key)?
            .trim_end_matches(['D', 'L', 'M'])
            .parse::<f64>()
            .ok()
            .filter(|n| n.is_finite())
    };
    let color = |group, key, default: &str| {
        get(group, key)
            .filter(|s| {
                s.len() == 7 && s.starts_with('#') && s[1..].bytes().all(|c| c.is_ascii_hexdigit())
            })
            .unwrap_or_else(|| default.to_owned())
    };
    let hidden = |group| get(group, "show").as_deref() == Some("false");
    let outline = if raw["visual"]["objects"]["outline"].is_array() {
        "outline"
    } else {
        "line"
    };
    let opacity = if hidden("fill") {
        0.
    } else {
        1. - number("fill", "transparency").unwrap_or(0.).clamp(0., 100.) / 100.
    };
    let width = if hidden(outline) {
        0.
    } else {
        number(outline, "weight")
            .or_else(|| number(outline, "lineWeight"))
            .unwrap_or(1.)
            .clamp(0., 1024.)
    };
    let rotation = number("rotation", "shapeAngle")
        .or_else(|| number("general", "rotation"))
        .unwrap_or(0.)
        % 360.;
    let text = get("text", "text")
        .filter(|s| !hidden("text") && s.len() <= 4096)
        .unwrap_or_default();
    json!({"form":form,"fill":color("fill","fillColor","#FFFFFF"),"stroke":color(outline,"lineColor","#333333"),"stroke_width":width,"fill_opacity":opacity,"rotation":rotation,"text":text})
}

pub(super) fn deneb(native: &str, raw: &Value, roles: &mut [(String, String)]) -> Option<Value> {
    if !native.to_ascii_lowercase().contains("deneb") || roles.is_empty() {
        return None;
    }
    let text = raw["deneb_spec"]
        .as_str()
        .map(unquote)
        .or_else(|| property(raw, "vega", "jsonSpec"))?;
    if text.len() > 65536 {
        return None;
    }
    let spec: Value = serde_json::from_str(&text).ok()?;
    if spec["$schema"]
        .as_str()
        .is_some_and(|s| s.contains("/vega/"))
        || spec.get("marks").is_some()
        || spec.get("transform").is_some()
    {
        return None;
    }
    let layers = match spec.get("layer") {
        Some(v) => v.as_array()?.as_slice(),
        None => std::slice::from_ref(&spec),
    };
    if layers.len() > 6 {
        return None;
    }
    let mut assigned = vec![""; roles.len()];
    let mut out = Vec::new();
    for layer in layers {
        if layer.get("transform").is_some() {
            return None;
        }
        let mark = layer["mark"]
            .as_str()
            .or_else(|| layer["mark"]["type"].as_str())?;
        let mut result = json!({"mark":if mark=="circle"{"point"}else{mark}});
        for (channel, role) in [
            ("x", "x_axis"),
            ("y", "y_axis"),
            ("y2", "comparison_metric"),
            ("color", "color"),
            ("size", "size"),
            ("theta", "value"),
            ("text", "label"),
        ] {
            let Some(enc) = layer["encoding"]
                .get(channel)
                .or_else(|| spec["encoding"].get(channel))
            else {
                continue;
            };
            let field = enc["field"].as_str()?;
            if ["aggregate", "bin", "timeUnit", "condition", "expr"]
                .iter()
                .any(|key| enc.get(key).is_some())
            {
                return None;
            }
            let mut candidates = roles.iter().enumerate().filter(|(_, (_, reference))| {
                reference.split_once(':').is_some_and(|(_, name)| {
                    name == field || name.rsplit('.').next() == Some(field)
                })
            });
            let (index, _) = candidates.next()?;
            if candidates.next().is_some() {
                return None;
            }
            if assigned[index].is_empty() {
                assigned[index] = if assigned.contains(&role) {
                    [
                        "comparison_metric",
                        "value",
                        "row",
                        "column",
                        "series",
                        "detail",
                    ]
                    .into_iter()
                    .find(|r| !assigned.contains(r))?
                } else {
                    role
                };
            }
            let key = if channel == "text" { "label" } else { channel };
            result[format!("{key}_role")] = json!(assigned[index]);
        }
        out.push(result);
    }
    let custom = dataviz_render_plan::custom_spec(
        &json!({"schema_version":"2.0.0","max_data_points":1000,"layers":out}),
    )
    .ok()?;
    for (index, ((role, _), assigned)) in roles.iter_mut().zip(assigned).enumerate() {
        *role = if assigned.is_empty() {
            format!("tooltip_{index}")
        } else {
            assigned.into()
        };
    }
    Some(custom.normalized)
}

#[test]
fn extension_roles_shapes_and_layers_are_data_only() {
    assert_eq!(super::visual_kind("multiRowCard"), "multi_row_card");
    assert_eq!(super::visual_kind("textFilter25A489"), "slicer");
    assert_eq!(super::visual_kind("Sankey123"), "sankey");
    assert_eq!(
        source_role(
            "a",
            "sankey",
            &json!({"dataRoles":[{"name":"A","displayName":"Destination"}]})
        ),
        Some("column")
    );
    assert_eq!(
        projection_role("targetvalue", "gauge"),
        Some("target_metric")
    );
    assert_eq!(projection_role("play", "scatter"), Some("play"));
    assert_eq!(source_role("dataset", "table", &Value::Null), Some("value"));
    assert_eq!(
        source_role("anything", "custom_visual", &Value::Null),
        Some("value")
    );
    assert_eq!(super::visual_kind("deneb7E15AEF80"), "custom_visual");
    assert_eq!(readable_title("deneb7E15AEF80"), "Deneb");
    assert_eq!(readable_title("ClusterMap1652434605854"), "ClusterMap");
    assert_eq!(readable_title("PBI_CV_885EF3C3"), "Custom visual");
    let drawing = shape(
        &json!({"visual":{"objects":{"shape":[{"properties":{"tileShape":{"expr":{"Literal":{"Value":"'rectangleRounded'"}}}}}],"rotation":[{"properties":{"shapeAngle":{"expr":{"Literal":{"Value":"45L"}}}}}]}}}),
    );
    assert_eq!(drawing["form"], "rounded_rectangle");
    assert_eq!(drawing["rotation"], 45.0);
    let mut roles = [
        ("value".into(), "field:Month".into()),
        ("value_2".into(), "measure:Sales".into()),
    ];
    let spec = json!({"encoding":{"x":{"field":"Month"},"y":{"field":"Sales"}},"layer":[{"mark":"bar"},{"mark":"line"}]});
    assert!(
        deneb(
            "deneb7E15",
            &json!({"deneb_spec":spec.to_string()}),
            &mut roles
        )
        .is_some()
    );
    assert_eq!(roles[0].0, "x_axis");
    assert_eq!(roles[1].0, "y_axis");
    assert!(
        deneb(
            "deneb7E15",
            &json!({"deneb_spec":"{\"marks\":[]}"}),
            &mut roles
        )
        .is_none()
    );
}

#[test]
fn a_third_party_gauge_recognizes_only_the_measure_wells_it_names() {
    let manifest = json!({"dataRoles": [
        {"name": "Value", "displayName": "Value", "kind": "Measure"},
        {"name": "MinValue", "displayName": "Min Value", "kind": "Measure"},
        {"name": "MaxValue", "displayName": "Max Value", "kind": "Measure"},
        {"name": "TargetValue", "displayName": "Target Value", "kind": "Measure"},
        {"name": "Category", "displayName": "Category", "kind": "Grouping"},
        {"name": "Tooltips", "displayName": "Tooltips", "kind": "Measure"},
        {"name": "Reading", "displayName": "Reading", "kind": "Measure"},
        {"name": "Ceiling", "displayName": "Max Value", "kind": "Measure"},
    ]});
    for (role, expected) in [
        ("Value", Some("value")),
        ("minvalue", Some("min")),
        ("MAXVALUE", Some("max")),
        ("targetValue", Some("target_metric")),
        ("Tooltips", Some("tooltip")),
        ("Y", None),
        ("Ceiling", Some("max")),
        ("Category", None),
        ("Reading", None),
        ("Series", None),
    ] {
        assert_eq!(gauge_role(role, &manifest), expected, "{role}");
    }
    assert_eq!(gauge_role("Value", &Value::Null), Some("value"));
    assert_eq!(
        gauge_role(
            "Value",
            &json!({"dataRoles":[{"name":"Value","kind":"Grouping"}]})
        ),
        None
    );
    assert_eq!(gauge_role("Category", &Value::Null), None);
    assert_eq!(
        gauge_role("Value", &json!({"dataRoles": "x"})),
        Some("value")
    );
    assert_eq!(source_role("reading", "gauge", &manifest), Some("value"));
    assert_eq!(source_role("category", "gauge", &manifest), Some("x_axis"));
    assert_eq!(
        source_role("reading", "custom_visual", &manifest),
        Some("value")
    );
    assert_eq!(
        source_role("category", "custom_visual", &manifest),
        Some("x_axis")
    );
    assert_eq!(
        source_role("anything", "custom_visual", &Value::Null),
        Some("value")
    );
    assert_eq!(source_role("anything", "gauge", &Value::Null), None);
}
