use serde_json::{Map, Value, json};

pub const VC_TITLE: &str = "title";
pub const VC_SUBTITLE: &str = "subTitle";
pub const VC_BACKGROUND: &str = "background";
pub const VC_BORDER: &str = "border";
pub const VC_DROP_SHADOW: &str = "dropShadow";
pub const VC_PADDING: &str = "padding";
pub const VC_GENERAL: &str = "general";
pub const VC_VISUAL_LINK: &str = "visualLink";

pub const PAGE_BACKGROUND: &str = "background";
pub const PAGE_OUTSPACE: &str = "outspace";

pub const SLICER_MODE_DROPDOWN: &str = "'Dropdown'";
pub const SLICER_MODE_BASIC: &str = "'Basic'";
pub const SLICER_MODE_BETWEEN: &str = "'Between'";
pub const SLICER_ORIENTATION_VERTICAL: &str = "0D";
pub const SLICER_ORIENTATION_HORIZONTAL: &str = "1D";

pub fn clean_hex(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.len() == 7
        && trimmed.starts_with('#')
        && trimmed[1..].bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Some(trimmed.to_ascii_uppercase());
    }
    if trimmed.len() == 4
        && trimmed.starts_with('#')
        && trimmed[1..].bytes().all(|b| b.is_ascii_hexdigit())
    {
        let b = trimmed.as_bytes();
        return Some(
            format!(
                "#{}{}{}{}{}{}",
                b[1] as char, b[1] as char, b[2] as char, b[2] as char, b[3] as char, b[3] as char,
            )
            .to_ascii_uppercase(),
        );
    }
    None
}

pub fn parse_hex_color(raw: &str) -> Option<(String, Option<f64>)> {
    let trimmed = raw.trim();
    if let Some(hex) = clean_hex(trimmed) {
        return Some((hex, None));
    }
    if trimmed.len() == 9
        && trimmed.starts_with('#')
        && trimmed[1..].bytes().all(|b| b.is_ascii_hexdigit())
    {
        let alpha = u8::from_str_radix(&trimmed[7..9], 16).ok()?;
        let transparency = ((255.0 - f64::from(alpha)) * 100.0 / 255.0)
            .round()
            .clamp(0.0, 100.0);
        return Some((trimmed[..7].to_ascii_uppercase(), Some(transparency)));
    }
    None
}

pub fn is_transparent(raw: &str) -> bool {
    raw.trim().eq_ignore_ascii_case("transparent")
}

pub fn literal_expr(token: &str) -> Value {
    json!({"expr": {"Literal": {"Value": token}}})
}

pub fn text_literal(text: &str) -> Value {
    literal_expr(&format!("'{}'", text.replace('\'', "''")))
}

pub fn bool_literal(flag: bool) -> Value {
    literal_expr(if flag { "true" } else { "false" })
}

pub fn decimal_literal(value: f64) -> Option<Value> {
    if !value.is_finite() {
        return None;
    }
    let rounded = (value * 100.0).round() / 100.0;
    let formatted = if (rounded - rounded.trunc()).abs() < 1e-9 {
        format!("{}D", rounded as i64)
    } else {
        format!("{rounded}D")
    };
    Some(literal_expr(&formatted))
}

pub fn integer_literal(value: i64) -> Value {
    literal_expr(&format!("{value}L"))
}

pub fn solid_color(hex: &str) -> Value {
    json!({"solid": {"color": text_literal(hex)}})
}

pub fn background_object(raw_color: &str, include_show: bool) -> Option<Value> {
    let mut props = Map::new();
    if is_transparent(raw_color) {
        if include_show {
            props.insert("show".to_owned(), bool_literal(false));
        } else {
            props.insert("transparency".to_owned(), literal_expr("100D"));
        }
        return Some(json!([{"properties": Value::Object(props)}]));
    }
    let (hex, transparency) = parse_hex_color(raw_color)?;
    if include_show {
        props.insert("show".to_owned(), bool_literal(true));
    }
    props.insert("color".to_owned(), solid_color(&hex));
    let trans = transparency.unwrap_or(0.0);
    if let Some(lit) = decimal_literal(trans) {
        props.insert("transparency".to_owned(), lit);
    }
    Some(json!([{"properties": Value::Object(props)}]))
}

pub fn border_object(color: Option<&str>, width_px: f64, radius_px: f64) -> Option<Value> {
    let has_width = width_px.is_finite() && width_px > 0.0;
    let has_radius = radius_px.is_finite() && radius_px > 0.0;
    if !has_width && !has_radius {
        return None;
    }
    let mut props = Map::new();
    props.insert("show".to_owned(), bool_literal(true));
    if let Some((hex, _)) = color.and_then(parse_hex_color) {
        props.insert("color".to_owned(), solid_color(&hex));
    }
    if has_width && let Some(lit) = decimal_literal(width_px.clamp(0.0, 30.0)) {
        props.insert("width".to_owned(), lit);
    }
    if has_radius && let Some(lit) = decimal_literal(radius_px.clamp(0.0, 30.0)) {
        props.insert("radius".to_owned(), lit);
    }
    Some(json!([{"properties": Value::Object(props)}]))
}

pub fn slicer_mode_encoding(style: &str) -> Option<(&'static str, Option<&'static str>)> {
    match style {
        "dropdown" => Some((SLICER_MODE_DROPDOWN, None)),
        "buttons" => Some((SLICER_MODE_BASIC, Some(SLICER_ORIENTATION_HORIZONTAL))),
        "list" => Some((SLICER_MODE_BASIC, Some(SLICER_ORIENTATION_VERTICAL))),
        "range" => Some((SLICER_MODE_BETWEEN, None)),
        _ => None,
    }
}

pub fn tile_shape_name(form: &str) -> &'static str {
    match form {
        "rounded_rectangle" => "rectangleRounded",
        "ellipse" => "oval",
        "triangle" => "triangleIsoc",
        "right_triangle" => "triangleRight",
        "line" => "line",
        "arrow" => "arrow",
        "pentagon" => "pentagon",
        "hexagon" => "hexagon",
        "octagon" => "octagon",
        "parallelogram" => "parallelogram",
        "pill" => "pill",
        "trapezoid" => "trapezoid",
        "chevron" => "arrowChevron",
        "heart" => "heart",
        "speech_bubble" => "speechbubbleRectangle",
        _ => "rectangle",
    }
}

pub fn legend_position_name(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "top" | "top_left" | "topleft" => Some("Top"),
        "top_center" | "topcenter" => Some("TopCenter"),
        "top_right" | "topright" => Some("TopRight"),
        "bottom" | "bottom_left" | "bottomleft" => Some("Bottom"),
        "bottom_center" | "bottomcenter" => Some("BottomCenter"),
        "bottom_right" | "bottomright" => Some("BottomRight"),
        "left" | "left_top" => Some("Left"),
        "left_center" | "leftcenter" => Some("LeftCenter"),
        "right" | "right_top" => Some("Right"),
        "right_center" | "rightcenter" => Some("RightCenter"),
        _ => None,
    }
}

pub fn text_alignment_name(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "left" => Some("left"),
        "center" => Some("center"),
        "right" => Some("right"),
        _ => None,
    }
}
