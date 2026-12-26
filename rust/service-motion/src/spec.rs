use serde_json::Value;

use crate::errors::invalid;
use crate::pyjson::{Layout, Node};
use crate::validate;
use dataviz_service_core::ServiceResult;

pub const MOTION_SCHEMA_VERSION: &str = "1.0.0";
pub const MAX_SCENES: usize = 30;
const MAX_TIMELINE_SECONDS: f64 = 180.0;
const SPEC_FIELDS: [&str; 12] = [
    "schema_version",
    "motion_id",
    "snapshot_id",
    "snapshot_hash",
    "title",
    "format",
    "fps",
    "background",
    "foreground",
    "accent",
    "audio",
    "scenes",
];
const SCENE_FIELDS: [&str; 7] = [
    "scene_id",
    "kind",
    "title",
    "annotation",
    "duration_seconds",
    "binding",
    "bar_maximum",
];
const BINDING_FIELDS: [&str; 3] = ["row", "column", "evidence_id"];

fn object(entries: Vec<(&str, Node)>) -> Node {
    Node::Object(
        entries
            .into_iter()
            .map(|(key, value)| (key.to_owned(), value))
            .collect(),
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Landscape,
    Portrait,
    Square,
}

impl Format {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Landscape => "landscape",
            Self::Portrait => "portrait",
            Self::Square => "square",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SceneKind {
    Metric,
    Bar,
}

impl SceneKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Metric => "metric",
            Self::Bar => "bar",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MotionBinding {
    pub row: i64,
    pub column: String,
    pub evidence_id: String,
}

impl MotionBinding {
    fn from_value(value: &Value) -> ServiceResult<Self> {
        let fields = validate::fields(value, &BINDING_FIELDS)?;
        let required = |key: &str| fields.get(key).ok_or_else(validate::missing);
        let row = validate::strict_int(required("row")?)?;
        if !(0..=9999).contains(&row) {
            return Err(invalid("Input should be less than or equal to 9999"));
        }
        Ok(Self {
            row,
            column: validate::reference(required("column")?)?,
            evidence_id: validate::reference(required("evidence_id")?)?,
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct MotionScene {
    pub scene_id: String,
    pub kind: SceneKind,
    pub title: String,
    pub annotation: String,
    pub duration_seconds: f64,
    pub binding: MotionBinding,
    pub bar_maximum: Option<f64>,
}

impl MotionScene {
    pub fn from_value(value: &Value) -> ServiceResult<Self> {
        let fields = validate::fields(value, &SCENE_FIELDS)?;
        let required = |key: &str| fields.get(key).ok_or_else(validate::missing);
        let scene_id = validate::text(required("scene_id")?)?;
        if !validate::is_slug(scene_id) {
            return Err(invalid(
                "String should match pattern '^[a-z][a-z0-9_]{0,63}$'",
            ));
        }
        let kind = match fields.get("kind") {
            None => SceneKind::Metric,
            Some(Value::String(text)) if text == "metric" => SceneKind::Metric,
            Some(Value::String(text)) if text == "bar" => SceneKind::Bar,
            Some(_) => return Err(invalid("Input should be 'metric' or 'bar'")),
        };
        let duration_seconds = match fields.get("duration_seconds") {
            None => 4.0,
            Some(value) => validate::bounded_float(value, 2.0, 12.0)?,
        };
        let bar_maximum = match fields.get("bar_maximum") {
            None | Some(Value::Null) => None,
            Some(value) => Some(validate::lax_float(value)?),
        };
        if bar_maximum.is_some_and(|maximum| maximum <= 0.0) {
            return Err(invalid("Input should be greater than 0"));
        }
        match (kind, bar_maximum) {
            (SceneKind::Bar, None) => {
                return Err(invalid("una barra requiere escala positiva explícita"));
            }
            (SceneKind::Metric, Some(_)) => {
                return Err(invalid("la composición metric no usa bar_maximum"));
            }
            _ => {}
        }
        Ok(Self {
            scene_id: scene_id.to_owned(),
            kind,
            title: validate::bounded(required("title")?, 1, 80)?,
            annotation: match fields.get("annotation") {
                None => String::new(),
                Some(value) => validate::bounded(value, 0, 160)?,
            },
            duration_seconds,
            binding: MotionBinding::from_value(required("binding")?)?,
            bar_maximum,
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct MotionSpec {
    pub motion_id: String,
    pub snapshot_id: String,
    pub snapshot_hash: String,
    pub title: String,
    pub format: Format,
    pub fps: i64,
    pub background: String,
    pub foreground: String,
    pub accent: String,
    pub scenes: Vec<MotionScene>,
}

impl MotionSpec {
    pub fn from_value(value: &Value) -> ServiceResult<Self> {
        let fields = validate::fields(value, &SPEC_FIELDS)?;
        let required = |key: &str| fields.get(key).ok_or_else(validate::missing);
        if let Some(version) = fields.get("schema_version")
            && validate::text(version)? != MOTION_SCHEMA_VERSION
        {
            return Err(invalid("Input should be '1.0.0'"));
        }
        let motion_id = validate::text(required("motion_id")?)?;
        if !validate::is_slug(motion_id) {
            return Err(invalid(
                "String should match pattern '^[a-z][a-z0-9_]{0,63}$'",
            ));
        }
        let format = match fields.get("format") {
            None => Format::Landscape,
            Some(Value::String(text)) if text == "landscape" => Format::Landscape,
            Some(Value::String(text)) if text == "portrait" => Format::Portrait,
            Some(Value::String(text)) if text == "square" => Format::Square,
            Some(_) => {
                return Err(invalid(
                    "Input should be 'landscape', 'portrait' or 'square'",
                ));
            }
        };
        let fps = match fields.get("fps") {
            None => 30,
            Some(value) => validate::literal_int(value, &[24, 30, 60])?,
        };
        let defaults = ["#111827", "#f8fafc", "#38bdf8"];
        let mut colors: [String; 3] = Default::default();
        for (index, key) in ["background", "foreground", "accent"]
            .into_iter()
            .enumerate()
        {
            let color = match fields.get(key) {
                None => defaults[index],
                Some(value) => validate::text(value)?,
            };
            if !validate::is_color(color) {
                return Err(invalid("String should match pattern '^#[0-9a-fA-F]{6}$'"));
            }
            colors[index] = color.to_owned();
        }
        let [background, foreground, accent] = colors;
        if fields.get("audio").is_some_and(|audio| !audio.is_null()) {
            return Err(invalid("Motion no admite audio"));
        }
        let items = validate::array(required("scenes")?)?;
        if items.is_empty() || items.len() > MAX_SCENES {
            return Err(invalid(format!(
                "scenes should have between 1 and {MAX_SCENES} items"
            )));
        }
        let scenes = items
            .iter()
            .map(MotionScene::from_value)
            .collect::<ServiceResult<Vec<_>>>()?;
        let mut seen = Vec::with_capacity(scenes.len());
        for scene in &scenes {
            let scene_id = scene.scene_id.as_str();
            if seen.contains(&scene_id) {
                return Err(invalid("scene_id debe ser único"));
            }
            seen.push(scene_id);
        }
        if scenes
            .iter()
            .map(|scene| scene.duration_seconds)
            .sum::<f64>()
            > MAX_TIMELINE_SECONDS
        {
            return Err(invalid("timeline excede 180 segundos"));
        }
        Ok(Self {
            motion_id: motion_id.to_owned(),
            snapshot_id: validate::reference(required("snapshot_id")?)?,
            snapshot_hash: validate::sha256(required("snapshot_hash")?)?,
            title: validate::bounded(required("title")?, 1, 80)?,
            format,
            fps,
            background,
            foreground,
            accent,
            scenes,
        })
    }

    pub fn duration_seconds(&self) -> f64 {
        self.scenes
            .iter()
            .map(|scene| scene.duration_seconds)
            .sum::<f64>()
    }

    pub fn to_value(&self) -> Value {
        let text = self.node().render(Layout::CANONICAL);
        serde_json::from_str(&text).unwrap_or(Value::Null)
    }

    pub fn to_json(&self) -> String {
        self.node().render(Layout::PYDANTIC)
    }

    pub fn to_json_pretty(&self) -> String {
        self.node().render(Layout::PYDANTIC_PRETTY)
    }

    fn node(&self) -> Node {
        object(vec![
            ("schema_version", Node::text(MOTION_SCHEMA_VERSION)),
            ("motion_id", Node::text(self.motion_id.clone())),
            ("snapshot_id", Node::text(self.snapshot_id.clone())),
            ("snapshot_hash", Node::text(self.snapshot_hash.clone())),
            ("title", Node::text(self.title.clone())),
            ("format", Node::text(self.format.as_str())),
            ("fps", Node::int(self.fps)),
            ("background", Node::text(self.background.clone())),
            ("foreground", Node::text(self.foreground.clone())),
            ("accent", Node::text(self.accent.clone())),
            ("audio", Node::Null),
            (
                "scenes",
                Node::Array(self.scenes.iter().map(MotionScene::node).collect()),
            ),
        ])
    }
}

impl MotionScene {
    fn node(&self) -> Node {
        object(vec![
            ("scene_id", Node::text(self.scene_id.clone())),
            ("kind", Node::text(self.kind.as_str())),
            ("title", Node::text(self.title.clone())),
            ("annotation", Node::text(self.annotation.clone())),
            ("duration_seconds", Node::float(self.duration_seconds)),
            (
                "binding",
                object(vec![
                    ("row", Node::int(self.binding.row)),
                    ("column", Node::text(self.binding.column.clone())),
                    ("evidence_id", Node::text(self.binding.evidence_id.clone())),
                ]),
            ),
            (
                "bar_maximum",
                match self.bar_maximum {
                    None => Node::Null,
                    Some(maximum) => Node::float(maximum),
                },
            ),
        ])
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn value() -> Value {
        json!({
            "motion_id": "revenue_video",
            "snapshot_id": "snapshot-a",
            "snapshot_hash": "a".repeat(64),
            "title": "Resumen",
            "scenes": [{"scene_id": "revenue", "title": "Ingresos", "binding": {"row": 0, "column": "revenue", "evidence_id": "evidence-a"}}]
        })
    }

    #[test]
    fn defaults_and_numeric_coercion_match_pydantic() {
        let spec = MotionSpec::from_value(&json!({
            "motion_id": "m", "snapshot_id": "s", "snapshot_hash": "a".repeat(64), "title": "T", "fps": 3e1,
            "scenes": [{"scene_id": "a", "title": "T", "duration_seconds": 4, "binding": {"row": -0, "column": "c", "evidence_id": "e"}}],
            "audio": null
        }))
        .unwrap();
        assert_eq!(spec.fps, 30);
        assert_eq!(spec.scenes[0].duration_seconds, 4.0);
        let expected = format!(
            concat!(
                r##"{{"schema_version":"1.0.0","motion_id":"m","snapshot_id":"s","snapshot_hash":"{}","title":"T","format":"landscape","fps":30,"##,
                r##""background":"#111827","foreground":"#f8fafc","accent":"#38bdf8","audio":null,"##,
                r##""scenes":[{{"scene_id":"a","kind":"metric","title":"T","##,
                r##""annotation":"","duration_seconds":4.0,"binding":{{"row":0,"column":"c","evidence_id":"e"}},"bar_maximum":null}}]}}"##
            ),
            "a".repeat(64)
        );
        assert_eq!(spec.to_json(), expected);
    }

    #[test]
    fn invalid_structures_are_rejected() {
        let mutations: Vec<Value> = vec![
            json!({"rust_source": "fn main() {}"}),
            json!({"fps": 30.5}),
            json!({"fps": true}),
            json!({"fps": "30"}),
            json!({"schema_version": "2.0.0"}),
            json!({"motion_id": "Revenue"}),
            json!({"snapshot_hash": "A".repeat(64)}),
            json!({"background": "#12345g"}),
            json!({"scenes": []}),
            json!({"scenes": [{"scene_id": "a", "title": "T", "binding": {"row": 1.0, "column": "c", "evidence_id": "e"}}]}),
            json!({"scenes": [{"scene_id": "a", "title": "T", "binding": {"row": 10000, "column": "c", "evidence_id": "e"}}]}),
            json!({"scenes": [{"scene_id": "a", "title": "T", "duration_seconds": 1.5, "binding": {"row": 0, "column": "c", "evidence_id": "e"}}]}),
            json!({"scenes": [{"scene_id": "a", "title": "T", "duration_seconds": "4x", "binding": {"row": 0, "column": "c", "evidence_id": "e"}}]}),
            json!({"scenes": [{"scene_id": "a", "title": "T", "kind": "bar", "binding": {"row": 0, "column": "c", "evidence_id": "e"}}]}),
            json!({"scenes": [{"scene_id": "a", "title": "T", "bar_maximum": 5, "binding": {"row": 0, "column": "c", "evidence_id": "e"}}]}),
            json!({"scenes": [{"scene_id": "a", "title": "T", "binding": {"row": 0, "column": "c", "evidence_id": "e"}}, {"scene_id": "a", "title": "T", "binding": {"row": 0, "column": "c", "evidence_id": "e"}}]}),
            json!({"audio": {"asset_id": "s"}}),
            json!({"audio": {"asset_id": "s", "sha256": "c".repeat(64), "gain_db": -12.0, "fade_in_seconds": 0.3, "fade_out_seconds": 0.3}}),
            json!({"audio": {}}),
            json!({"audio": false}),
            json!({"title": ""}),
        ];
        for mutation in mutations {
            let mut merged = value();
            merged
                .as_object_mut()
                .unwrap()
                .extend(mutation.as_object().unwrap().clone());
            let error = MotionSpec::from_value(&merged).unwrap_err();
            assert_eq!(
                (error.status, error.code.as_str()),
                (400, "INVALID_MOTION_REQUEST"),
                "{merged}"
            );
        }
        assert!(MotionSpec::from_value(&json!("x")).is_err());
        let full = json!({
            "motion_id": "m", "snapshot_id": "s", "snapshot_hash": "a".repeat(64), "title": "T",
            "scenes": (0..15).map(|index| json!({"scene_id": format!("s{index}"), "title": "T", "duration_seconds": 12.0, "binding": {"row": 0, "column": "c", "evidence_id": "e"}})).collect::<Vec<_>>()
        });
        assert_eq!(
            MotionSpec::from_value(&full).unwrap().duration_seconds(),
            180.0
        );
    }

    #[test]
    fn json_text_round_trips_through_validation() {
        let spec = MotionSpec::from_value(&value()).unwrap();
        assert_eq!(
            MotionSpec::from_value(&spec.to_value()).unwrap(),
            spec.clone()
        );
        assert!(
            spec.to_json_pretty()
                .contains("\n  \"motion_id\": \"revenue_video\",\n")
        );
        assert!(spec.to_json_pretty().ends_with("  ]\n}"));
    }
}
