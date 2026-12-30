use crate::pbir_format::clean_hex;
use crate::request::Node;
use serde_json::Value;
use std::collections::HashMap;

const DEFAULT_DATA_COLORS: [&str; 8] = [
    "#118DFF", "#12239E", "#E66C37", "#6B007B", "#E044A7", "#744EC2", "#D9B300", "#D64550",
];

const TRANSPARENT_DEFAULTS: [&str; 5] = ["basicShape", "shape", "image", "group", "visualGroup"];

const FLUENT2_TRANSPARENT: [&str; 12] = [
    "actionButton",
    "advancedSlicerVisual",
    "basicShape",
    "bookmarkNavigator",
    "cardVisual",
    "group",
    "visualGroup",
    "image",
    "pageNavigator",
    "shape",
    "slicer",
    "textbox",
];

#[derive(Default, Clone)]
struct BgRule {
    show: Option<bool>,
    color: Option<Value>,
    transparency: Option<f64>,
}

#[derive(Default)]
pub(super) struct ReportTheme {
    base_name: Option<String>,
    colors: HashMap<String, String>,
    data_colors: Vec<Option<String>>,
    rules: HashMap<String, BgRule>,
    text: Value,
}

impl ReportTheme {
    pub(super) fn color(&self, name: &str) -> Option<&str> {
        self.colors.get(name).map(String::as_str)
    }
}

fn hex_rgb(hex: &str) -> Option<(u8, u8, u8)> {
    let clean = clean_hex(hex)?;
    let r = u8::from_str_radix(&clean[1..3], 16).ok()?;
    let g = u8::from_str_radix(&clean[3..5], 16).ok()?;
    let b = u8::from_str_radix(&clean[5..7], 16).ok()?;
    Some((r, g, b))
}

fn rgb_hex(r: u8, g: u8, b: u8) -> String {
    format!("#{r:02X}{g:02X}{b:02X}")
}

fn tint_shade(hex: &str, percent: f64) -> Option<String> {
    let (r, g, b) = hex_rgb(hex)?;
    let p = percent.clamp(-1.0, 1.0);
    if p == 0.0 {
        return Some(rgb_hex(r, g, b));
    }
    let adjust = |channel: u8| -> u8 {
        let c = f64::from(channel);
        let next = if p > 0.0 {
            c + (255.0 - c) * p
        } else {
            c * (1.0 + p)
        };
        next.round().clamp(0.0, 255.0) as u8
    };
    Some(rgb_hex(adjust(r), adjust(g), adjust(b)))
}

fn blend_over(fg: &str, bg: &str, transparency: f64) -> Option<String> {
    let (fr, fg_c, fb) = hex_rgb(fg)?;
    let (br, bg_c, bb) = hex_rgb(bg)?;
    let alpha = (100.0 - transparency.clamp(0.0, 100.0)) / 100.0;
    let mix = |f: u8, b: u8| -> u8 {
        (f64::from(f) * alpha + f64::from(b) * (1.0 - alpha))
            .round()
            .clamp(0.0, 255.0) as u8
    };
    Some(rgb_hex(mix(fr, br), mix(fg_c, bg_c), mix(fb, bb)))
}

fn unquote(raw: &str) -> String {
    raw.strip_prefix('\'')
        .and_then(|s| s.strip_suffix('\''))
        .unwrap_or(raw)
        .replace("''", "'")
}

fn parse_transparency(value: &Value) -> Option<f64> {
    let number = value.as_f64().or_else(|| {
        let text = value
            .as_str()
            .or_else(|| value.pointer("/expr/Literal/Value").and_then(Value::as_str))?;
        text.trim_end_matches(['D', 'L', 'M']).parse::<f64>().ok()
    })?;
    number.is_finite().then(|| number.clamp(0.0, 100.0))
}

fn parse_show(value: &Value) -> Option<bool> {
    value.as_bool().or_else(|| {
        let text = value
            .as_str()
            .or_else(|| value.pointer("/expr/Literal/Value").and_then(Value::as_str))?;
        match text {
            "true" => Some(true),
            "false" => Some(false),
            _ => None,
        }
    })
}

fn parse_bg_rule(obj: &Value) -> BgRule {
    if !obj.is_object() {
        return BgRule::default();
    }
    BgRule {
        show: obj.get("show").and_then(parse_show),
        color: obj.get("color").filter(|v| !v.is_null()).cloned(),
        transparency: obj.get("transparency").and_then(parse_transparency),
    }
}

fn merge_rule(base: &mut BgRule, over: BgRule) {
    if over.show.is_some() {
        base.show = over.show;
    }
    if over.color.is_some() {
        base.color = over.color;
    }
    if over.transparency.is_some() {
        base.transparency = over.transparency;
    }
}

pub(super) fn report_theme(nodes: &[Node]) -> ReportTheme {
    let mut best: Option<&Value> = None;
    for node in nodes {
        let Some(found) = node.raw.as_ref().and_then(|raw| raw.get("pbix_theme")) else {
            continue;
        };
        if !found.is_object() {
            continue;
        }
        let richer = best.is_none_or(|prev| {
            found.as_object().map_or(0, |m| m.len()) > prev.as_object().map_or(0, |m| m.len())
        });
        if richer {
            best = Some(found);
        }
    }
    theme_from(best.unwrap_or(&Value::Null))
}

fn theme_from(doc: &Value) -> ReportTheme {
    let mut theme = ReportTheme {
        text: doc["visual_text"].clone(),
        base_name: doc
            .get("base_name")
            .and_then(Value::as_str)
            .map(str::to_owned),
        ..ReportTheme::default()
    };
    let scale = match theme.base_name.as_deref() {
        Some("Fluent2-CY26SU03") => Some(["#DEEFFF", "#D9B300", "#118DFF"]),
        Some(
            "Fluent2-CY26SU04" | "Fluent2-CY26SU05" | "Fluent2-CY26SU06" | "Fluent2-CY26SU07"
            | "Fluent2-CY26SU08" | "Fluent2-CY26SU09" | "Fluent2-CY26SU10" | "Fluent2-CY26SU11"
            | "Fluent2-CY26SU12",
        ) => Some(["#FCE4D6", "#FAFAFA", "#D4EDFC"]),
        _ => None,
    };
    if let Some(scale) = scale {
        for (name, color) in ["minimum", "center", "maximum"].into_iter().zip(scale) {
            theme.colors.insert(name.to_owned(), color.to_owned());
        }
    }
    if let Some(colors) = doc.get("colors").and_then(Value::as_object) {
        for (k, v) in colors {
            if let Some(hex) = v.as_str().and_then(clean_hex) {
                theme.colors.insert(k.clone(), hex);
            }
        }
    }
    if let Some(items) = doc.get("data_colors").and_then(Value::as_array) {
        for item in items.iter().take(64) {
            theme.data_colors.push(item.as_str().and_then(clean_hex));
        }
    }
    if let Some(rules) = doc.get("visual_backgrounds").and_then(Value::as_object) {
        for (k, v) in rules {
            theme.rules.insert(k.clone(), parse_bg_rule(v));
        }
    }
    theme
}

fn resolve_named_color(name: &str, theme: &ReportTheme) -> Option<String> {
    let text = unquote(name);
    if let Some(hex) = clean_hex(&text) {
        return Some(hex);
    }
    if let Some(hex) = theme.colors.get(&text) {
        return Some(hex.clone());
    }
    match text.as_str() {
        "background" => Some("#FFFFFF".to_owned()),
        "foreground" => Some("#252423".to_owned()),
        _ => None,
    }
}

pub(super) fn resolve_theme_data_color(tdc: &Value, theme: &ReportTheme) -> Option<String> {
    let id = tdc.get("ColorId")?.as_u64()? as usize;
    let percent = tdc
        .get("Percent")
        .and_then(Value::as_f64)
        .filter(|n| n.is_finite())
        .unwrap_or(0.0);
    let base = match id {
        0 => theme
            .colors
            .get("background")
            .cloned()
            .unwrap_or_else(|| "#FFFFFF".to_owned()),
        1 => theme
            .colors
            .get("foreground")
            .cloned()
            .unwrap_or_else(|| "#252423".to_owned()),
        n => {
            let slot = n - 2;
            theme
                .data_colors
                .get(slot)
                .cloned()
                .flatten()
                .or_else(|| DEFAULT_DATA_COLORS.get(slot).map(|s| (*s).to_owned()))?
        }
    };
    tint_shade(&base, percent)
}

fn resolve_color(value: &Value, theme: &ReportTheme) -> Option<String> {
    if let Some(text) = value.as_str() {
        return resolve_named_color(text, theme);
    }
    if value.get("ColorId").is_some() {
        return resolve_theme_data_color(value, theme);
    }
    let inner = value.get("solid").and_then(|s| s.get("color"))?;
    if let Some(text) = inner.as_str() {
        return resolve_named_color(text, theme);
    }
    let expr = inner.get("expr")?;
    if let Some(lit) = expr
        .get("Literal")
        .and_then(|l| l.get("Value"))
        .and_then(Value::as_str)
    {
        return resolve_named_color(lit, theme);
    }
    if let Some(tdc) = expr.get("ThemeDataColor") {
        return resolve_theme_data_color(tdc, theme);
    }
    None
}

pub(super) fn apply_text(
    native: &str,
    raw: &Value,
    theme: &ReportTheme,
    out: &mut serde_json::Map<String, Value>,
) {
    let own = &raw["pbix_style"];
    let default = if matches!(native, "textbox" | "actionButton") {
        &Value::Null
    } else {
        &theme.text["*"]
    };
    let get = |key: &str| {
        own.get(key)
            .or_else(|| theme.text[native].get(key))
            .or_else(|| default.get(key))
    };
    if let Some(color) = get("text_color").and_then(|v| resolve_color(v, theme)) {
        out.insert("text_color".into(), color.into());
    }
    if let Some(size) = get("font_size_pt")
        .and_then(Value::as_f64)
        .filter(|n| (1.0..=400.0).contains(n))
    {
        out.insert("font_size_pt".into(), super::float_value(size));
    }
    for key in ["bold", "italic"] {
        if let Some(value) = get(key).and_then(Value::as_bool) {
            out.insert(key.into(), value.into());
        }
    }
    for (key, options) in [
        ("text_align", ["left", "center", "right"]),
        ("vertical_align", ["top", "middle", "bottom"]),
    ] {
        if let Some(value) = get(key)
            .and_then(Value::as_str)
            .filter(|s| options.contains(s))
        {
            out.insert(key.into(), value.into());
        }
    }
}

pub(super) fn text_paragraphs(raw: &Value, theme: &ReportTheme) -> Option<Value> {
    let mut paragraphs = raw["pbix_style"]["paragraphs"].as_array()?.clone();
    for run in paragraphs
        .iter_mut()
        .filter_map(|paragraph| paragraph.get_mut("runs")?.as_array_mut())
        .flatten()
        .filter_map(Value::as_object_mut)
    {
        if let Some(color) = run.remove("color")
            && let Some(shown) = resolve_color(&color, theme)
        {
            run.insert("color".into(), shown.into());
        }
    }
    Some(paragraphs.into())
}

fn is_fluent2(theme: &ReportTheme) -> bool {
    theme
        .base_name
        .as_deref()
        .is_some_and(|name| name.starts_with("Fluent2-"))
}

fn visual_own_rule(raw: &Value) -> BgRule {
    if let Some(bg) = raw.get("pbix_background") {
        return parse_bg_rule(bg);
    }
    let props = if raw["visualGroup"].is_object() {
        &raw["visualGroup"]["objects"]["background"][0]["properties"]
    } else {
        &raw["visual"]["visualContainerObjects"]["background"][0]["properties"]
    };
    if props.is_object() {
        return parse_bg_rule(props);
    }
    BgRule::default()
}

pub(super) fn visual_background(native: &str, raw: &Value, theme: &ReportTheme) -> Option<String> {
    let own = visual_own_rule(raw);
    let mut effective = BgRule::default();
    if let Some(star) = theme.rules.get("*") {
        merge_rule(&mut effective, star.clone());
    }
    if is_fluent2(theme) && FLUENT2_TRANSPARENT.contains(&native)
        || TRANSPARENT_DEFAULTS.contains(&native)
    {
        effective.show = Some(false);
    }
    if let Some(typed) = theme.rules.get(native) {
        merge_rule(&mut effective, typed.clone());
    }
    if native == "visualGroup"
        && let Some(grouped) = theme.rules.get("group")
    {
        merge_rule(&mut effective, grouped.clone());
    }
    merge_rule(&mut effective, own);

    let show = effective
        .show
        .unwrap_or_else(|| !TRANSPARENT_DEFAULTS.contains(&native));
    let transparency = effective.transparency.unwrap_or(0.0).clamp(0.0, 100.0);
    if !show || transparency >= 100.0 {
        return Some("transparent".to_owned());
    }
    let color = effective
        .color
        .as_ref()
        .and_then(|c| resolve_color(c, theme))
        .unwrap_or_else(|| {
            theme
                .colors
                .get("background")
                .cloned()
                .unwrap_or_else(|| "#FFFFFF".to_owned())
        });
    if transparency <= 0.0 {
        if color == "#FFFFFF" {
            let needs_explicit = effective.show == Some(true)
                && (TRANSPARENT_DEFAULTS.contains(&native)
                    || matches!(
                        native,
                        "textbox" | "aiNarratives" | "slicer" | "actionButton"
                    ));
            return needs_explicit.then_some(color);
        }
        return Some(color);
    }
    let alpha = ((100.0 - transparency) * 255.0 / 100.0)
        .round()
        .clamp(1.0, 254.0) as u8;
    Some(format!("{color}{alpha:02X}"))
}

fn page_rule(raw: &Value, pbix_key: &str, object_key: &str) -> BgRule {
    if let Some(bg) = raw.get(pbix_key) {
        return parse_bg_rule(bg);
    }
    let props = &raw["objects"][object_key][0]["properties"];
    if props.is_object() {
        return parse_bg_rule(props);
    }
    BgRule::default()
}

fn page_rules(raw: &Value, theme: &ReportTheme) -> (BgRule, BgRule) {
    let mut outspace = BgRule::default();
    if let Some(rule) = theme.rules.get("page_outspace") {
        merge_rule(&mut outspace, rule.clone());
    }
    merge_rule(&mut outspace, page_rule(raw, "pbix_outspace", "outspace"));

    let mut page = BgRule::default();
    if is_fluent2(theme) {
        page.color = Some(Value::String("#FAFAFA".to_owned()));
        page.transparency = Some(14.0);
    }
    if let Some(rule) = theme.rules.get("page") {
        merge_rule(&mut page, rule.clone());
    }
    merge_rule(&mut page, page_rule(raw, "pbix_background", "background"));
    (outspace, page)
}

pub(super) fn page_picture(raw: Option<&Value>, theme: &ReportTheme) -> Option<Value> {
    let raw = raw?;
    let pictures = raw.get("page_pictures")?;
    let (outspace, page) = page_rules(raw, theme);
    let page_trans = page.transparency.unwrap_or(100.0).clamp(0.0, 100.0);
    let outspace_trans = outspace.transparency.unwrap_or(0.0).clamp(0.0, 100.0);
    let (key, opacity) = if page_trans < 100.0 && pictures["background"].is_object() {
        ("background", (100.0 - page_trans) / 100.0)
    } else {
        ("outspace", page_trans * (100.0 - outspace_trans) / 10_000.0)
    };
    let mut picture = pictures.get(key).filter(|item| item.is_object())?.clone();
    if opacity <= 0.0 {
        return None;
    }
    picture["opacity"] = super::float_value(opacity);
    Some(picture)
}

pub(super) fn page_background(raw: Option<&Value>, theme: &ReportTheme) -> String {
    let (outspace, page) = page_rules(raw.unwrap_or(&Value::Null), theme);
    let outspace_trans = outspace.transparency.unwrap_or(0.0).clamp(0.0, 100.0);
    let backdrop = if outspace_trans < 100.0 {
        outspace
            .color
            .as_ref()
            .and_then(|c| resolve_color(c, theme))
            .and_then(|c| blend_over(&c, "#FFFFFF", outspace_trans))
            .unwrap_or_else(|| "#FFFFFF".to_owned())
    } else {
        "#FFFFFF".to_owned()
    };

    let page_trans = page.transparency.unwrap_or(100.0).clamp(0.0, 100.0);
    if page_trans >= 100.0 {
        return backdrop;
    }
    page.color
        .as_ref()
        .and_then(|c| resolve_color(c, theme))
        .and_then(|c| blend_over(&c, &backdrop, page_trans))
        .unwrap_or(backdrop)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn imported_text_overrides_theme_per_property_and_resolves_palette_colors() {
        let theme = theme_from(
            &json!({"data_colors":["#000000"],"visual_text":{"*":{"text_color":"#FFFFFF","font_size_pt":14},"card":{"bold":true}}}),
        );
        let raw = json!({"pbix_style":{"text_color":{"ColorId":2,"Percent":0.5},"bold":false}});
        let mut out = serde_json::Map::new();
        apply_text("card", &raw, &theme, &mut out);
        assert_eq!(
            Value::Object(out),
            json!({"text_color":"#808080","bold":false,"font_size_pt":14.0})
        );
        let mut empty = serde_json::Map::new();
        apply_text("textbox", &Value::Null, &theme, &mut empty);
        assert!(empty.is_empty());
    }

    #[test]
    fn runs_of_a_text_box_keep_their_own_look_with_colors_as_shown() {
        let theme = theme_from(&json!({"data_colors":["#000000"]}));
        let raw = json!({"pbix_style":{"paragraphs":[{"align":"center","runs":[
            {"text":"Big","bold":true,"font_size_pt":18.0,"color":"#aabbcc"},
            {"text":" small","font_size_pt":10.5,"color":"none of these"}
        ]}]}});
        assert_eq!(
            text_paragraphs(&raw, &theme),
            Some(json!([{"align":"center","runs":[
                {"text":"Big","bold":true,"font_size_pt":18.0,"color":"#AABBCC"},
                {"text":" small","font_size_pt":10.5}
            ]}]))
        );
        assert_eq!(text_paragraphs(&json!({}), &theme), None);
    }

    #[test]
    fn background_properties_resolve_independently_and_keep_palette_indices() {
        let theme = theme_from(
            &json!({"data_colors":[null,"#000000"],"visual_backgrounds":{"*":{"show":true},"actionButton":{"show":false}}}),
        );
        let own = json!({"pbix_background":{"transparency":"0L"}});
        let hidden = theme_from(
            &json!({"visual_backgrounds":{"actionButton":{"show":true,"transparency":100}}}),
        );
        assert_eq!(
            visual_background("actionButton", &own, &hidden).as_deref(),
            Some("#FFFFFF")
        );
        assert_eq!(
            visual_background("textbox", &own, &theme).as_deref(),
            Some("#FFFFFF")
        );
        assert_eq!(
            visual_background("slicer", &own, &theme).as_deref(),
            Some("#FFFFFF")
        );
        assert_eq!(
            visual_background("actionButton", &own, &theme).as_deref(),
            Some("transparent")
        );
        let tinted = json!({"pbix_background":{"color":{"ColorId":3,"Percent":0.5}}});
        assert_eq!(
            visual_background("card", &tinted, &theme).as_deref(),
            Some("#808080")
        );
        let group = json!({"visualGroup":{"objects":{"background":[{"properties":{"show":true,"color":"#123456"}}]}}});
        assert_eq!(
            visual_background("visualGroup", &group, &theme).as_deref(),
            Some("#123456")
        );
        let page = json!({"pbix_outspace":{"color":"#000000","transparency":"50L"}});
        assert_eq!(page_background(Some(&page), &theme), "#808080");
    }

    #[test]
    fn page_picture_follows_the_transparency_of_the_page_and_its_wallpaper() {
        let theme = theme_from(&Value::Null);
        let shown = |page: Value, outspace: Value, pictures: Value| {
            let raw = json!({"pbix_background": page, "pbix_outspace": outspace, "page_pictures": pictures});
            page_picture(Some(&raw), &theme)
        };
        let own = json!({"background": {"sha256": "own"}, "outspace": {"sha256": "wall"}});
        let wall = json!({"outspace": {"sha256": "wall"}});
        let clear = json!({"transparency": "100D"});
        assert_eq!(
            shown(json!({"transparency": "0D"}), Value::Null, own.clone()),
            Some(json!({"sha256": "own", "opacity": 1.0}))
        );
        assert_eq!(
            shown(json!({"transparency": "30D"}), Value::Null, own.clone()),
            Some(json!({"sha256": "own", "opacity": 0.7}))
        );
        assert_eq!(
            shown(clear.clone(), Value::Null, own),
            Some(json!({"sha256": "wall", "opacity": 1.0}))
        );
        assert_eq!(
            shown(
                json!({"transparency": "50D"}),
                json!({"transparency": "50D"}),
                wall.clone()
            ),
            Some(json!({"sha256": "wall", "opacity": 0.25}))
        );
        assert_eq!(
            shown(json!({"transparency": "0D"}), Value::Null, wall.clone()),
            None
        );
        assert_eq!(shown(clear.clone(), clear, wall), None);
        assert_eq!(
            page_picture(
                Some(&json!({"pbix_background": {"transparency": "0D"}})),
                &theme
            ),
            None
        );
    }

    #[test]
    fn visual_background_follows_visual_then_theme_then_confirmed_defaults() {
        let empty = ReportTheme::default();
        assert_eq!(visual_background("card", &Value::Null, &empty), None);
        assert_eq!(
            visual_background("shape", &Value::Null, &empty),
            Some("transparent".into())
        );
        assert_eq!(
            visual_background("visualGroup", &Value::Null, &empty),
            Some("transparent".into())
        );
        assert_eq!(
            visual_background("image", &Value::Null, &empty),
            Some("transparent".into())
        );
        assert_eq!(
            visual_background(
                "actionButton",
                &json!({"pbix_background": {"show": "false"}}),
                &empty
            ),
            Some("transparent".into())
        );
        assert_eq!(
            visual_background(
                "textbox",
                &json!({"pbix_background": {"show": "true"}}),
                &empty
            ),
            Some("#FFFFFF".into())
        );
        assert_eq!(
            visual_background(
                "card",
                &json!({"pbix_background": {"show": "true", "color": "#E6E6E6", "transparency": "70D"}}),
                &empty
            ),
            Some("#E6E6E64D".into())
        );
        assert_eq!(
            visual_background(
                "card",
                &json!({"pbix_background": {"show": "true", "color": "#E6E6E6", "transparency": "100D"}}),
                &empty
            ),
            Some("transparent".into())
        );
    }

    #[test]
    fn theme_data_colors_and_pbir_container_backgrounds_resolve() {
        let theme = theme_from(&json!({
            "colors": {"background": "#FFFFFF", "foreground": "#252423"},
            "data_colors": ["#118DFF", "#12239E", "#E66C37", "#6B007B", "#E044A7", "#744EC2", "#D9B300", "#EEEEEE"],
            "visual_backgrounds": {
                "*": {"show": true, "transparency": 0},
                "actionButton": {"show": false}
            }
        }));
        assert_eq!(
            visual_background("actionButton", &Value::Null, &theme),
            Some("transparent".into())
        );
        assert_eq!(
            visual_background(
                "actionButton",
                &json!({"pbix_background": {"show": "true", "color": {"ColorId": 9, "Percent": 0.0}}}),
                &theme
            ),
            Some("#EEEEEE".into())
        );
        assert_eq!(
            visual_background(
                "card",
                &json!({"visual": {"visualContainerObjects": {"background": [{"properties": {
                    "show": {"expr": {"Literal": {"Value": "true"}}},
                    "color": {"solid": {"color": {"expr": {"ThemeDataColor": {"ColorId": 0, "Percent": -0.5}}}}},
                    "transparency": {"expr": {"Literal": {"Value": "0D"}}}
                }}]}}}),
                &theme
            ),
            Some("#808080".into())
        );
    }

    #[test]
    fn named_fluent_scales_follow_the_version_and_allow_overrides() {
        for (version, minimum, maximum) in [
            ("03", Some("#DEEFFF"), Some("#118DFF")),
            ("11", Some("#FCE4D6"), Some("#D4EDFC")),
            ("13", None, None),
        ] {
            let theme = theme_from(
                &json!({"base_name": format!("Fluent2-CY26SU{version}"), "colors": {"center":"#123456"}}),
            );
            assert_eq!(theme.color("minimum"), minimum);
            assert_eq!(theme.color("center"), Some("#123456"));
            assert_eq!(theme.color("maximum"), maximum);
        }
    }

    #[test]
    fn fluent2_and_soft_dark_preserve_transparent_shells_and_blend_page() {
        let theme = theme_from(&json!({
            "base_name": "Fluent2-CY26SU08",
            "colors": {"background": "#292929", "backgroundDark": "#1F1F1F"},
            "visual_backgrounds": {
                "*": {"color": "background", "show": true, "transparency": 0},
                "slicer": {"color": "#292929", "show": true},
                "cardVisual": {"show": false, "transparency": 100},
                "page": {"color": "#242424", "transparency": 14},
                "page_outspace": {"color": "backgroundDark"}
            }
        }));
        assert_eq!(
            visual_background("clusteredBarChart", &Value::Null, &theme),
            Some("#292929".into())
        );
        assert_eq!(
            visual_background("slicer", &Value::Null, &theme),
            Some("#292929".into())
        );
        assert_eq!(
            visual_background("textbox", &Value::Null, &theme),
            Some("transparent".into())
        );
        assert_eq!(
            visual_background("actionButton", &Value::Null, &theme),
            Some("transparent".into())
        );
        assert_eq!(
            visual_background("cardVisual", &Value::Null, &theme),
            Some("transparent".into())
        );
        assert_eq!(page_background(None, &theme), "#232323");
        assert_eq!(
            page_background(
                Some(&json!({"pbix_background": {"color": "#222431", "transparency": "0D"}})),
                &theme
            ),
            "#222431"
        );
    }
}
