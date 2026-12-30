use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use url::Url;

use crate::archive::ArchiveReader;
use crate::source_ast::{SourceAst, SourceNode, TABLEAU};

const MAX_IMAGE: u64 = 8 << 20;
const MAX_TOTAL: u64 = 64 << 20;
const RESOURCES: &str = "StaticResources/RegisteredResources/";

pub fn content_type(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() as u64 > MAX_IMAGE {
        return None;
    }
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") && bytes.get(12..16) == Some(b"IHDR") {
        return Some("image/png");
    }
    if bytes.starts_with(b"\xff\xd8\xff") && bytes.ends_with(b"\xff\xd9") {
        return Some("image/jpeg");
    }
    if bytes.len() >= 14 && (bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a")) {
        return Some("image/gif");
    }
    if bytes.starts_with(b"RIFF") && bytes.get(8..15) == Some(b"WEBPVP8") {
        return Some("image/webp");
    }
    let xml = std::str::from_utf8(bytes).ok()?;
    let doc = roxmltree::Document::parse_with_options(
        xml,
        roxmltree::ParsingOptions {
            nodes_limit: 100_000,
            ..Default::default()
        },
    )
    .ok()?;
    let root = doc.root_element();
    if !root.has_tag_name(("http://www.w3.org/2000/svg", "svg"))
        || doc.descendants().any(|node| {
            node.is_pi()
                || matches!(node.tag_name().name(), "script" | "foreignObject")
                || node.attributes().any(|attr| {
                    attr.name().starts_with("on")
                        || (attr.name() == "href" && !attr.value().starts_with('#'))
                })
        })
    {
        return None;
    }
    Some("image/svg+xml")
}

fn external(value: &str) -> Option<String> {
    if value.len() > 2048 || value.contains(['\\', '\r', '\n']) {
        return None;
    }
    let url = Url::parse(value).ok()?;
    if dataviz_credential_safety::sanitize_text(value, "image link")
        .1
        .redactions
        != 0
    {
        return None;
    }
    (matches!(url.scheme(), "http" | "https")
        && url.has_host()
        && url.username().is_empty()
        && url.password().is_none())
    .then(|| url.to_string())
    .filter(|href| href.len() <= 2048)
}

fn member(name: &str) -> bool {
    !name.contains(['\\', ':', '\0'])
        && name.split('/').all(|part| !matches!(part, "" | "." | ".."))
}

fn project_report(path: &Path) -> Option<String> {
    let expanded = path.parent()?.join("powerbi-project");
    let root = crate::archive::locate_powerbi_project(&expanded).ok()?;
    let report = if crate::pbip::looks_like_pbixproj(&root).ok()? {
        root.join("Report")
    } else {
        crate::pbip::locate_report(&root).ok()??
    };
    Some(format!(
        "{}/{RESOURCES}",
        crate::paths::posix_relative(&report, &expanded)?
    ))
}

struct Resources<'a> {
    reader: &'a dyn ArchiveReader,
    path: &'a Path,
    entries: Option<BTreeMap<String, Option<(usize, u64)>>>,
    cache: BTreeMap<String, Option<(String, &'static str)>>,
    remaining: u64,
    images: BTreeMap<String, Vec<u8>>,
}

impl Resources<'_> {
    fn load(&mut self, name: &str) -> Option<(String, &'static str)> {
        if name.len() > 1024 || !member(name) || self.path.extension()?.to_str()? == "twb" {
            return None;
        }
        if let Some(cached) = self.cache.get(name) {
            return cached.clone();
        }
        let project = self.path.extension()?.to_str()? == "zip";
        let entries = self.entries.get_or_insert_with(|| {
            let mut index = BTreeMap::new();
            let report = if project {
                let Some(prefix) = project_report(self.path) else {
                    return index;
                };
                Some(prefix)
            } else {
                None
            };
            if let Ok(directory) = self.reader.directory(self.path, 20_000, 16 << 20) {
                for (id, item) in directory.files() {
                    let path = item.name.replace('\\', "/");
                    if !member(&path) || item.encrypted {
                        continue;
                    }
                    let key = if let Some(prefix) = &report {
                        let Some(file) = path.strip_prefix(prefix.as_str()) else {
                            continue;
                        };
                        format!("Report/{RESOURCES}{file}")
                    } else {
                        path
                    };
                    index
                        .entry(key)
                        .and_modify(|v| *v = None)
                        .or_insert(Some((id, item.size)));
                }
            }
            index
        });
        let (index, size) = (*entries.get(name)?)?;
        if size == 0 || size > MAX_IMAGE || size > self.remaining || self.cache.len() >= 512 {
            return None;
        }
        self.cache.insert(name.into(), None);
        self.remaining -= size;
        let bytes = self.reader.read(self.path, index, size).ok()?;
        if bytes.len() as u64 != size {
            return None;
        }
        let mime = content_type(&bytes)?;
        let hash = hex::encode(Sha256::digest(&bytes));
        self.images.entry(hash.clone()).or_insert(bytes);
        let result = Some((hash, mime));
        self.cache.insert(name.into(), result.clone());
        result
    }

    fn reference(&mut self, name: &str, alt: &str, fit: &str, link: &str) -> Value {
        let fit = match fit.to_ascii_lowercase().as_str() {
            "fill" | "cover" => "cover",
            "stretch" | "fit-to-frame" => "fill",
            "normal" | "none" => "none",
            _ => "contain",
        };
        let alt: String = alt.chars().take(512).collect();
        let (alt, _) = dataviz_credential_safety::sanitize_text(&alt, "image alt text");
        let mut result = json!({"alt":alt.chars().take(512).collect::<String>(), "fit":fit});
        if let Some((hash, mime)) = self.load(name) {
            result["sha256"] = json!(hash);
            result["content_type"] = json!(mime);
        }
        if let Some(url) = external(link) {
            result["href"] = json!(url);
        }
        result
    }

    fn page_pictures(&mut self, raw: &mut Map<String, Value>) {
        raw.remove("page_pictures");
        let mut pictures = Map::new();
        for key in ["background", "outspace"] {
            let declared = match raw.get("pbix_page_images") {
                Some(images) => &images[key],
                None => raw.get("objects").map_or(&Value::Null, |objects| {
                    &objects[key][0]["properties"]["image"]
                }),
            };
            let image = declared.get("image").unwrap_or(declared);
            let url = &image["url"];
            if url.is_null() || url["expr"]["Literal"]["Value"] == "''" {
                continue;
            }
            let item = &url["expr"]["ResourcePackageItem"];
            let name = item["ItemName"]
                .as_str()
                .filter(|name| item["PackageName"] == "RegisteredResources" && !name.contains('/'))
                .unwrap_or("");
            let name = format!("Report/{RESOURCES}{name}");
            let picture = self.reference(&name, "", &literal(&image["scaling"]), "");
            pictures.insert(key.into(), picture);
        }
        if !pictures.is_empty() {
            raw.insert("page_pictures".into(), pictures.into());
        }
    }

    fn visit(&mut self, node: &mut SourceNode, tableau: bool) {
        if tableau && node.kind == "layout_zone" {
            node.attributes.remove("dashboard_image");
            let attr = |key: &str| node.attribute(key).and_then(Value::as_str);
            let kind = attr("type-v2").or_else(|| attr("type")).unwrap_or("");
            if matches!(kind, "bitmap" | "web") {
                let param = attr("param").unwrap_or("");
                let link = if kind == "web" {
                    attr("param").or_else(|| attr("url")).unwrap_or("")
                } else {
                    attr("url")
                        .or_else(|| attr("hyperlink"))
                        .or_else(|| attr("link"))
                        .or_else(|| attr("href"))
                        .unwrap_or("")
                };
                let alt = attr("alt-text")
                    .or_else(|| attr("alt"))
                    .or_else(|| attr("name"))
                    .unwrap_or("");
                let image = self.reference(
                    if kind == "bitmap" { param } else { "" },
                    alt,
                    attr("fit").or_else(|| attr("image-fit")).unwrap_or(""),
                    link,
                );
                if image.get("sha256").is_some() || image.get("href").is_some() {
                    node.attributes.insert("dashboard_image".into(), image);
                }
            }
        } else if !tableau
            && node.kind == "visual"
            && node.attribute("visual_type").and_then(Value::as_str) == Some("image")
        {
            let raw = node.raw_payload.get_or_insert_with(Default::default);
            let config = raw
                .get("config")
                .and_then(Value::as_str)
                .and_then(|text| serde_json::from_str::<Value>(text).ok());
            let visual = raw
                .get("visual")
                .or_else(|| raw.get("pbix_image"))
                .or_else(|| {
                    config
                        .as_ref()
                        .or_else(|| raw.get("config"))?
                        .get("singleVisual")
                })
                .unwrap_or(&Value::Null);
            let general = &visual["objects"]["general"][0]["properties"];
            let image = &visual["objects"]["image"][0]["properties"];
            let item = [
                &general["imageUrl"],
                &image["imageUrl"],
                &image["sourceFile"],
                &image["sourceFile"]["image"]["url"],
                &general["imageUrl"]["image"]["url"],
            ]
            .into_iter()
            .map(|value| &value["expr"]["ResourcePackageItem"])
            .find(|item| item["PackageName"] == "RegisteredResources");
            let name = item
                .and_then(|v| v["ItemName"].as_str())
                .filter(|name| !name.contains('/'))
                .unwrap_or("");
            let container = visual
                .get("visualContainerObjects")
                .unwrap_or(&visual["vcObjects"]);
            let action = &container["visualLink"][0]["properties"];
            let link = if literal(&action["show"]) != "false"
                && matches!(
                    literal(&action["type"]).as_str(),
                    "" | "WebUrl" | "WebURL" | "Url"
                ) {
                literal(action.get("webUrl").unwrap_or(&action["url"]))
            } else {
                String::new()
            };
            let alt = literal(&container["general"][0]["properties"]["altText"]);
            let fit = [
                &general["imageScaling"],
                &general["scaling"],
                &image["imageScaling"],
                &image["scaling"],
                &image["fit"],
            ]
            .into_iter()
            .map(literal)
            .find(|s| !s.is_empty())
            .unwrap_or_default();
            let reference = self.reference(&format!("Report/{RESOURCES}{name}"), &alt, &fit, &link);
            raw.insert("dashboard_image".into(), reference);
        } else if !tableau
            && node.kind == "page"
            && let Some(raw) = node.raw_payload.as_mut()
        {
            self.page_pictures(raw);
        }
        for child in &mut node.children {
            self.visit(child, tableau);
        }
    }
}

fn literal(value: &Value) -> String {
    let value = value["expr"]["Literal"]["Value"]
        .as_str()
        .or_else(|| value.as_str())
        .unwrap_or("");
    value
        .strip_prefix('\'')
        .and_then(|v| v.strip_suffix('\''))
        .unwrap_or(value)
        .replace("''", "'")
}

pub fn used(presentation: &Value) -> BTreeSet<&str> {
    crate::ir_compiler::items(presentation, "pages")
        .iter()
        .flat_map(|page| {
            crate::ir_compiler::items(page, "visuals")
                .iter()
                .chain([page])
        })
        .filter_map(|v| v["properties"]["image"]["sha256"].as_str())
        .collect()
}

pub(crate) fn referenced(
    mut images: BTreeMap<String, Vec<u8>>,
    presentation: &Value,
) -> BTreeMap<String, Vec<u8>> {
    if !images.is_empty() {
        let used = used(presentation);
        images.retain(|key, _| used.contains(key.as_str()));
    }
    images
}

pub fn exported<'a, 'b>(
    files: impl IntoIterator<Item = (&'a str, &'a str)>,
    images: &'b BTreeMap<String, Vec<u8>>,
) -> Vec<(String, &'b [u8])> {
    let mut found = Vec::new();
    if images.is_empty() {
        return found;
    }
    for (path, content) in files {
        let Some(report) = path.strip_suffix("definition/report.json") else {
            continue;
        };
        let document: Value = serde_json::from_str(content).unwrap_or_default();
        for item in crate::ir_compiler::items(&document["resourcePackages"][0], "items") {
            let name = crate::ir_compiler::text(item, "path");
            let digest = name.split('.').next().unwrap_or(name);
            if let Some(bytes) = images.get(digest) {
                found.push((format!("{report}{RESOURCES}{name}"), bytes.as_slice()));
            }
        }
    }
    found
}

pub(crate) fn resolve(
    ast: &mut SourceAst,
    reader: &dyn ArchiveReader,
    path: &Path,
) -> BTreeMap<String, Vec<u8>> {
    let mut resources = Resources {
        reader,
        path,
        entries: None,
        cache: BTreeMap::new(),
        remaining: MAX_TOTAL,
        images: BTreeMap::new(),
    };
    resources.visit(&mut ast.root, ast.origin_kind == TABLEAU);
    resources.images
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::archive::{ArchiveDirectory, ArchiveEntry, ArchiveError, ZIP_DEFLATED};

    #[test]
    fn pbir_resources_use_the_project_manifest_and_ignore_other_reports() {
        let workspace = tempfile::tempdir().unwrap();
        let project = workspace.path().join("powerbi-project/project");
        for report in ["Selected.Report", "Other.Report"] {
            std::fs::create_dir_all(project.join(report)).unwrap();
        }
        std::fs::write(
            project.join("Example.pbip"),
            r#"{"artifacts":[{"report":{"path":"Selected.Report"}}]}"#,
        )
        .unwrap();
        assert_eq!(
            project_report(&workspace.path().join("source.zip")).unwrap(),
            "project/Selected.Report/StaticResources/RegisteredResources/"
        );
    }

    struct Pack(Vec<(&'static str, &'static [u8])>);

    impl ArchiveReader for Pack {
        fn directory(&self, _: &Path, _: u64, _: u64) -> Result<ArchiveDirectory, ArchiveError> {
            let entry = |(name, bytes): &(&'static str, &'static [u8])| ArchiveEntry {
                name: (*name).into(),
                original_name: (*name).into(),
                is_dir: false,
                size: bytes.len() as u64,
                encrypted: false,
                compression_method: ZIP_DEFLATED,
            };
            Ok(ArchiveDirectory {
                entries: self.0.iter().map(entry).collect(),
                declared_entries: self.0.len() as u64,
                directory_bytes: 0,
            })
        }

        fn read(&self, _: &Path, index: usize, _: u64) -> Result<Vec<u8>, ArchiveError> {
            Ok(self.0[index].1.to_vec())
        }

        fn extract(&self, _: &Path, _: usize, _: &Path, _: u64) -> Result<u64, ArchiveError> {
            Err(ArchiveError::Unsupported)
        }
    }

    #[test]
    fn page_pictures_are_read_only_from_the_resources_of_the_report() {
        let pack = Pack(vec![
            (
                "Report/StaticResources/RegisteredResources/sky.svg",
                br#"<svg xmlns="http://www.w3.org/2000/svg"><path d="M0 0"/></svg>"#.as_slice(),
            ),
            (
                "Report/StaticResources/RegisteredResources/page.html",
                b"<html>".as_slice(),
            ),
        ]);
        let picture_of = |raw: Value, key: &str| {
            let mut root = SourceNode::power_bi("p".into(), "page", "page", "p");
            root.raw_payload = raw.as_object().cloned();
            let mut ast = SourceAst {
                origin_kind: crate::source_ast::POWER_BI.into(),
                root,
                provenance: None,
                metadata: Map::new(),
            };
            resolve(&mut ast, &pack, Path::new("source.pbix"));
            let raw = Value::from(ast.root.raw_payload.unwrap());
            raw["page_pictures"][key].clone()
        };
        let resource = |name: &str| {
            json!({"image": {
                "scaling": {"expr": {"Literal": {"Value": "'Normal'"}}},
                "url": {"expr": {"ResourcePackageItem": {
                    "PackageName": "RegisteredResources", "ItemName": name
                }}}
            }})
        };
        let linked = |url: &str| json!({"image": {"url": {"expr": {"Literal": {"Value": format!("'{url}'")}}}}});
        let classic = |picture: Value| json!({"pbix_page_images": {"background": picture}});
        let pbir =
            json!({"objects": {"outspace": [{"properties": {"image": resource("sky.svg")}}]}});
        for stored in [
            picture_of(classic(resource("sky.svg")), "background"),
            picture_of(pbir, "outspace"),
        ] {
            assert_eq!(stored["content_type"], "image/svg+xml");
            assert_eq!(stored["fit"], "none");
            assert_eq!(stored["sha256"].as_str().unwrap().len(), 64);
        }
        for refused in [
            resource("page.html"),
            resource("missing.png"),
            resource("../sky.svg"),
            linked("https://example.org/sky.png"),
        ] {
            let left = picture_of(classic(refused), "background");
            assert!(left.is_object());
            assert!(left.get("sha256").is_none() && left.get("href").is_none());
        }
        assert!(picture_of(classic(linked("")), "background").is_null());
        let forged = json!({"page_pictures": {"background": {"sha256": "forged"}}});
        assert!(picture_of(forged, "background").is_null());
    }

    #[test]
    fn page_pictures_stay_with_the_presentation_that_uses_them() {
        let images = BTreeMap::from([
            ("aa".to_owned(), b"page".to_vec()),
            ("bb".to_owned(), b"visual".to_vec()),
            ("cc".to_owned(), b"unused".to_vec()),
        ]);
        let presentation = json!({"pages": [{
            "properties": {"image": {"sha256": "aa"}},
            "visuals": [{"properties": {"image": {"sha256": "bb"}}}]
        }]});
        let kept = referenced(images, &presentation);
        assert_eq!(kept.keys().collect::<Vec<_>>(), ["aa", "bb"]);
    }

    #[test]
    fn exported_pictures_sit_where_the_report_expects_them() {
        let images = BTreeMap::from([
            ("aa".to_owned(), b"logo".to_vec()),
            ("bb".to_owned(), b"unused".to_vec()),
        ]);
        let report = r#"{"resourcePackages":[{"items":[{"path":"aa.png"},{"path":"cc.png"}]}]}"#;
        let files = [
            ("m.Report/definition/report.json", report),
            ("m.Report/definition/version.json", report),
        ];
        assert_eq!(
            exported(files, &images),
            [(
                "m.Report/StaticResources/RegisteredResources/aa.png".to_owned(),
                b"logo".as_slice()
            )]
        );
    }

    #[test]
    fn recognizes_image_content_and_refuses_active_svg_or_unsafe_references() {
        let svg = br#"<svg xmlns="http://www.w3.org/2000/svg"><path d="M0 0"/></svg>"#;
        assert_eq!(content_type(svg), Some("image/svg+xml"));
        let gif =
            b"GIF89a\x01\0\x01\0\x80\0\0\0\0\0\xff\xff\xff,\0\0\0\0\x01\0\x01\0\0\x02\x02D\x01\0;";
        assert_eq!(content_type(gif), Some("image/gif"));
        assert_eq!(content_type(b"<html>"), None);
        assert_eq!(content_type(&vec![0; MAX_IMAGE as usize + 1]), None);
        for body in [
            "<script/>",
            "<g onload='bad()'/>",
            "<image href='https://example.org/'/>",
        ] {
            let xml = format!(r#"<svg xmlns="http://www.w3.org/2000/svg">{body}</svg>"#);
            assert_eq!(content_type(xml.as_bytes()), None);
        }
        for path in ["../logo", "/logo", "a/../logo", "C:/logo", "a\\..\\logo"] {
            assert!(!member(path));
        }
        for url in [
            "javascript:alert(1)",
            "data:text/html,hi",
            "//example.org",
            "https://user@example.org",
        ] {
            assert!(external(url).is_none());
        }
        assert_eq!(
            external("https://example.org").as_deref(),
            Some("https://example.org/")
        );
    }
}
