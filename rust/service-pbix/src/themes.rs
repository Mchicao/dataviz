use std::collections::HashMap;
use std::io::{Read, Seek};

use serde_json::{Map, Value};
use zip::ZipArchive;

use crate::archive::{decode_layout_bytes, parse_json_text, read_archive_json};
use crate::error::MAX_JSON_BYTES;
use crate::types::SourceNode;

const STATIC_PREFIX: &str = "report/staticresources/";

fn theme_collection_and_packages(
    legacy_layout: Option<&str>,
    root: &SourceNode,
) -> Option<(Value, Value)> {
    if let Some(text) = legacy_layout {
        let doc = parse_json_text(text).ok()?;
        let config = match doc.get("config") {
            Some(Value::String(s)) => parse_json_text(s).ok()?,
            Some(v @ Value::Object(_)) => v.clone(),
            _ => Value::Null,
        };
        let collection = config.get("themeCollection")?.clone();
        let packages = doc.get("resourcePackages").cloned().unwrap_or(Value::Null);
        return Some((collection, packages));
    }
    let report = root.children.first()?;
    let config = report
        .children
        .iter()
        .find(|child| child.origin_tag == "report_config")?
        .raw_payload
        .as_ref()?;
    let collection = config.get("themeCollection")?.clone();
    let packages = config
        .get("resourcePackages")
        .cloned()
        .unwrap_or(Value::Null);
    Some((collection, packages))
}

pub(crate) fn attach_report_theme<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    root: &mut SourceNode,
    legacy_layout: Option<&str>,
) {
    let Some((collection, packages)) = theme_collection_and_packages(legacy_layout, root) else {
        return;
    };
    let mut index_by_path = HashMap::new();
    for i in 0..archive.len() {
        let Ok(entry) = archive.by_index_raw(i) else {
            continue;
        };
        if entry.size() > MAX_JSON_BYTES as u64 {
            continue;
        }
        let Ok(name) = entry.name() else {
            continue;
        };
        let normalized = name.replace('\\', "/").to_ascii_lowercase();
        if normalized.starts_with(STATIC_PREFIX) && normalized.ends_with(".json") {
            index_by_path.entry(normalized).or_insert(i);
        }
    }
    let Some(theme) = dataviz_core_pbi_analyzers::theme::read_report_theme(
        &collection,
        &packages,
        false,
        |rel| {
            let idx = index_by_path.get(&format!("{STATIC_PREFIX}{rel}").to_ascii_lowercase())?;
            let raw = read_archive_json(archive, *idx).ok()?;
            let (text, _) = decode_layout_bytes(&raw).ok()?;
            parse_json_text(&text).ok()
        },
    ) else {
        return;
    };
    if let Some(report) = root.children.first_mut()
        && let Some(raw) = report
            .raw_payload
            .get_or_insert_with(|| Value::Object(Map::new()))
            .as_object_mut()
    {
        raw.insert("pbix_theme".to_owned(), theme);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::{Cursor, Write};
    use zip::write::SimpleFileOptions;
    use zip::{CompressionMethod, ZipWriter};

    fn archive_of(members: &[(&str, &str)]) -> ZipArchive<Cursor<Vec<u8>>> {
        let mut cursor = Cursor::new(Vec::new());
        {
            let mut writer = ZipWriter::new(&mut cursor);
            let options =
                SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
            for (name, body) in members {
                writer.start_file(*name, options).unwrap();
                writer.write_all(body.as_bytes()).unwrap();
            }
            writer.finish().unwrap();
        }
        cursor.set_position(0);
        ZipArchive::new(cursor).unwrap()
    }

    fn node(tag: &str, raw: Option<Value>, children: Vec<SourceNode>) -> SourceNode {
        SourceNode {
            node_id: format!("sn_{tag}"),
            kind: "datasource".to_owned(),
            origin_kind: "power_bi".to_owned(),
            origin_tag: tag.to_owned(),
            name: tag.to_owned(),
            attributes: Map::new(),
            raw_payload: raw,
            children,
        }
    }

    #[test]
    fn legacy_report_merges_custom_theme_over_base_theme() {
        let base_theme = json!({
            "background": "#FFFFFF",
            "foreground": "#252423",
            "dataColors": ["#118DFF", "#12239E", "#E66C37"],
            "visualStyles": {
                "*": {"*": {"background": [{"show": true, "transparency": 0}]}},
                "actionButton": {"*": {"background": [{"show": false}]}},
                "page": {"*": {
                    "background": [{"transparency": 100}],
                    "outspace": [{"color": {"solid": {"color": "#FFFFFF"}}}]
                }}
            }
        })
        .to_string();
        let custom_theme = json!({
            "dataColors": ["#AAAAAA", "#BBBBBB"],
            "visualStyles": {
                "*": {"*": {"background": [{"color": {"solid": {"color": "#F0F0F0"}}}]}},
                "page": {"*": {"background": [{"color": {"solid": {"color": "#E6E6E6"}}, "transparency": 0}]}}
            }
        })
        .to_string();
        let layout = json!({
            "config": json!({
                "themeCollection": {
                    "baseTheme": {"name": "CY23SU04", "type": 2},
                    "customTheme": {"name": "Custom.json", "type": 1}
                }
            }).to_string(),
            "resourcePackages": [
                {"resourcePackage": {"name": "SharedResources", "items": [{"name": "CY23SU04", "path": "BaseThemes/CY23SU04.json"}]}},
                {"resourcePackage": {"name": "RegisteredResources", "items": [{"name": "Custom.json", "path": "Custom.json"}]}}
            ]
        })
        .to_string();
        let mut archive = archive_of(&[
            (
                "Report/StaticResources/SharedResources/BaseThemes/CY23SU04.json",
                &base_theme,
            ),
            (
                "Report/StaticResources/RegisteredResources/Custom.json",
                &custom_theme,
            ),
        ]);
        let mut root = node("pbix", None, vec![node("report_layout", None, vec![])]);
        attach_report_theme(&mut archive, &mut root, Some(&layout));
        let theme = &root.children[0].raw_payload.as_ref().unwrap()["pbix_theme"];
        assert_eq!(theme["base_name"], "CY23SU04");
        assert_eq!(
            theme["data_colors"],
            json!(["#AAAAAA", "#BBBBBB", "#E66C37"])
        );
        assert_eq!(
            theme["visual_backgrounds"]["*"],
            json!({"show": true, "transparency": 0.0, "color": "#F0F0F0"})
        );
        assert_eq!(
            theme["visual_backgrounds"]["actionButton"],
            json!({"show": false})
        );
        assert_eq!(
            theme["visual_backgrounds"]["page"],
            json!({"color": "#E6E6E6", "transparency": 0.0})
        );
        assert_eq!(
            theme["visual_backgrounds"]["page_outspace"],
            json!({"color": "#FFFFFF"})
        );
    }

    #[test]
    fn embedded_pbir_keeps_base_name_and_builtin_custom_theme() {
        let soft_dark = json!({
            "background": "#292929",
            "backgroundDark": "#1F1F1F",
            "visualStyles": {
                "*": {"*": {"background": [{"color": {"solid": {"color": "background"}}, "show": true, "transparency": 0}]}},
                "page": {"*": {
                    "background": [{"color": {"solid": {"color": "#242424"}}, "transparency": 14}],
                    "outspace": [{"color": {"solid": {"color": "backgroundDark"}}}]
                }}
            }
        })
        .to_string();
        let report_cfg = json!({
            "themeCollection": {
                "baseTheme": {"name": "Fluent2-CY26SU08", "type": "SharedResources"},
                "customTheme": {"name": "SoftDark", "type": "SharedResources"}
            },
            "resourcePackages": [{
                "name": "SharedResources",
                "items": [{"name": "SoftDark", "path": "BuiltInThemes/SoftDark.json"}]
            }]
        });
        let mut archive = archive_of(&[(
            "Report/StaticResources/SharedResources/BuiltInThemes/SoftDark.json",
            &soft_dark,
        )]);
        let mut root = node(
            "pbix",
            None,
            vec![node(
                "report",
                None,
                vec![node("report_config", Some(report_cfg), vec![])],
            )],
        );
        attach_report_theme(&mut archive, &mut root, None);
        let theme = &root.children[0].raw_payload.as_ref().unwrap()["pbix_theme"];
        assert_eq!(theme["base_name"], "Fluent2-CY26SU08");
        assert_eq!(theme["colors"]["background"], "#292929");
        assert_eq!(theme["colors"]["backgroundDark"], "#1F1F1F");
        assert_eq!(
            theme["visual_backgrounds"]["page_outspace"]["color"],
            "backgroundDark"
        );
    }
}
