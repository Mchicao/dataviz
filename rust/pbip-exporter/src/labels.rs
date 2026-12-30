use crate::model::{PagePresentation, VisualPresentation};
use crate::pbir::{is_cartesian, visual_background_color};
use dataviz_powerbi_compiler::pbir_format::{is_transparent, parse_hex_color, solid_color};
use serde_json::{Map, Value, json};

const LIGHT_TEXT: &str = "#F1F5F9";
const DARKEST_FOR_DARK_TEXT: f64 = 0.22;

type Channels = [f64; 3];

fn painted(color: &str, opacity: f64, below: Option<Channels>) -> Option<Channels> {
    if is_transparent(color) || opacity <= 0.0 {
        return below;
    }
    let (hex, transparency) = parse_hex_color(color)?;
    let own = [1, 3, 5].map(|at| u8::from_str_radix(&hex[at..at + 2], 16).map_or(0.0, f64::from));
    let opacity = opacity * (1.0 - transparency.unwrap_or(0.0) / 100.0);
    if opacity >= 1.0 {
        return Some(own);
    }
    let below = below?;
    Some([0, 1, 2].map(|at| own[at] * opacity + below[at] * (1.0 - opacity)))
}

fn is_dark(color: Channels) -> bool {
    let [red, green, blue] = color.map(|channel| {
        let share = channel / 255.0;
        if share <= 0.03928 {
            share / 12.92
        } else {
            ((share + 0.055) / 1.055).powf(2.4)
        }
    });
    0.2126 * red + 0.7152 * green + 0.0722 * blue <= DARKEST_FOR_DARK_TEXT
}

fn page_color(page: &PagePresentation) -> Option<Channels> {
    if page.properties["image"].is_object() {
        return None;
    }
    let color = page.properties["background_color"]
        .as_str()
        .or_else(|| page.theme["background_color"].as_str())
        .unwrap_or("#FFFFFF");
    painted(color, 1.0, Some([255.0; 3]))
}

fn covered(under: &VisualPresentation, below: Option<Channels>) -> Option<Channels> {
    let below = match visual_background_color(under) {
        Some(color) => painted(color, 1.0, below),
        None if matches!(under.intent.as_str(), "shape" | "container") => below,
        None => None,
    };
    let shape = &under.properties["shape"];
    match shape["fill"].as_str() {
        Some(fill) => painted(fill, shape["fill_opacity"].as_f64().unwrap_or(1.0), below),
        None if under.properties["image"].is_object() => None,
        None => below,
    }
}

fn surface(page: &PagePresentation, visual: &VisualPresentation) -> Option<Channels> {
    let own = visual_background_color(visual)?;
    let place = &visual.geometry;
    let (x, y) = (place.x + place.width / 2.0, place.y + place.height / 2.0);
    let mut under: Vec<&VisualPresentation> = page
        .visuals
        .iter()
        .take_while(|other| other.visual_id != visual.visual_id)
        .filter(|other| other.geometry.z_index <= place.z_index)
        .chain(
            page.visuals
                .iter()
                .skip_while(|other| other.visual_id != visual.visual_id)
                .filter(|other| other.geometry.z_index < place.z_index),
        )
        .filter(|other| {
            let area = &other.geometry;
            other.is_visible
                && (area.x..area.x + area.width).contains(&x)
                && (area.y..area.y + area.height).contains(&y)
        })
        .collect();
    under.sort_by_key(|other| other.geometry.z_index);
    let below = under
        .into_iter()
        .fold(page_color(page), |below, other| covered(other, below));
    painted(own, 1.0, below)
}

fn label_color(page: &PagePresentation, visual: &VisualPresentation) -> Option<String> {
    let chosen = visual.properties["label_color"].as_str();
    if let Some((hex, _)) = chosen.and_then(parse_hex_color) {
        return Some(hex);
    }
    surface(page, visual)
        .is_some_and(is_dark)
        .then(|| LIGHT_TEXT.to_owned())
}

pub(crate) fn paint_labels(
    page: &PagePresentation,
    visual: &VisualPresentation,
    visual_type: &str,
    objects: &mut Map<String, Value>,
) {
    let parts: &[(&str, &[&str])] = match visual_type {
        "pieChart" | "donutChart" | "treemap" | "azureMap" => &[("legend", &["labelColor"])],
        "lineChart" => &[
            ("categoryAxis", &["labelColor", "titleColor"]),
            ("valueAxis", &["labelColor", "titleColor"]),
            ("y2Axis", &["labelColor", "titleColor"]),
            ("legend", &["labelColor"]),
        ],
        "lineClusteredColumnComboChart" | "lineStackedColumnComboChart" => &[
            ("categoryAxis", &["labelColor", "titleColor"]),
            (
                "valueAxis",
                &["labelColor", "titleColor", "secLabelColor", "secTitleColor"],
            ),
            ("legend", &["labelColor"]),
        ],
        _ if is_cartesian(visual_type) => &[
            ("categoryAxis", &["labelColor", "titleColor"]),
            ("valueAxis", &["labelColor", "titleColor"]),
            ("legend", &["labelColor"]),
        ],
        _ => return,
    };
    let Some(color) = label_color(page, visual) else {
        return;
    };
    for (object, names) in parts {
        let entries = objects
            .entry(*object)
            .or_insert_with(|| json!([{"properties": {}}]));
        for name in *names {
            entries[0]["properties"][*name] = solid_color(&color);
        }
    }
}
