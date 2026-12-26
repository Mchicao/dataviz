use serde::de::{MapAccess, Visitor};
use serde::{Deserialize, Deserializer};
use serde_json::Value;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpecDto {
    pub schema_version: String,
    pub motion_id: String,
    pub snapshot_id: String,
    pub snapshot_hash: String,
    pub title: String,
    pub format: String,
    pub fps: serde_json::Number,
    pub background: String,
    pub foreground: String,
    pub accent: String,
    #[serde(default)]
    pub audio: (),
    pub scenes: Vec<SceneDto>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SceneDto {
    pub scene_id: String,
    pub kind: String,
    pub title: String,
    pub annotation: String,
    pub duration_seconds: serde_json::Number,
    pub binding: BindingDto,
    pub bar_maximum: Option<serde_json::Number>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BindingDto {
    pub row: serde_json::Number,
    pub column: String,
    pub evidence_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SnapshotDto {
    pub schema_version: String,
    pub snapshot_id: String,
    pub tenant_id: String,
    pub project_id: String,
    pub query_hash: String,
    pub version_ref: String,
    pub created_at: String,
    pub expires_at: String,
    pub source_refs: Vec<String>,
    pub policy_ref: String,
    pub columns: Vec<String>,
    pub rows: Vec<RowPairs>,
    pub evidence: Vec<EvidenceDto>,
    pub freshness: String,
    pub source_checked_at: Option<String>,
    pub source_valid_until: Option<String>,
    pub lineage_refs: Vec<String>,
    pub policy_decisions: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EvidenceDto {
    pub evidence_id: String,
    pub source_ref: String,
    pub observed_at: String,
    pub content_hash: String,
    pub query_ref: Option<String>,
}

#[derive(Debug)]
pub struct RowPairs(pub Vec<(String, Value)>);

impl<'de> Deserialize<'de> for RowPairs {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct PairsVisitor;
        impl<'de> Visitor<'de> for PairsVisitor {
            type Value = RowPairs;
            fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
                formatter.write_str("a JSON object")
            }
            fn visit_map<A>(self, mut access: A) -> Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                let mut pairs = Vec::with_capacity(access.size_hint().unwrap_or(0));
                while let Some((key, value)) = access.next_entry()? {
                    pairs.push((key, value));
                }
                Ok(RowPairs(pairs))
            }
        }
        deserializer.deserialize_map(PairsVisitor)
    }
}

pub fn parse_snapshot(text: &str) -> Option<SnapshotDto> {
    serde_json::from_str(text).ok()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn only_an_absent_or_null_audio_is_accepted() {
        let spec = |audio: Option<Value>| {
            let mut value = json!({
                "schema_version": "1.0.0", "motion_id": "m", "snapshot_id": "s", "snapshot_hash": "h",
                "title": "T", "format": "landscape", "fps": 30, "background": "#000000",
                "foreground": "#ffffff", "accent": "#ff0000", "scenes": []
            });
            if let Some(audio) = audio {
                value["audio"] = audio;
            }
            serde_json::from_value::<SpecDto>(value)
        };
        assert!(spec(None).is_ok());
        assert!(spec(Some(Value::Null)).is_ok());
        for audio in [json!({}), json!(false), json!({"asset_id": "a"})] {
            assert!(spec(Some(audio)).is_err());
        }
    }
}
