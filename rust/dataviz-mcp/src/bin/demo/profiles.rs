mod revenue;
mod structure;

use super::{generator::Random, spaced_json};
use dataviz_service_insight::canonical_sha256;
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

pub(super) struct Profiles {
    pub source: Option<PathBuf>,
    pub metadata: Option<PathBuf>,
    pub relationships: Option<PathBuf>,
    pub supply: Option<PathBuf>,
    pub camadas: Option<PathBuf>,
    pub rows: usize,
}

impl Default for Profiles {
    fn default() -> Self {
        Self {
            source: None,
            metadata: None,
            relationships: None,
            supply: None,
            camadas: None,
            rows: 5000,
        }
    }
}

fn read(path: &Path) -> Option<Value> {
    let file = std::fs::File::open(path).ok()?;
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() {
        return None;
    }
    serde_json::from_reader(std::io::BufReader::new(file)).ok()
}

fn hash(value: &Value) -> Option<String> {
    let s = value.as_str()?;
    (s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())).then(|| s.to_ascii_lowercase())
}

fn allocate(weights: &[f64], total: usize, minimum: usize) -> Vec<usize> {
    if weights.is_empty() {
        return vec![];
    }
    let minimum = minimum.min(total / weights.len());
    let remaining = total - minimum * weights.len();
    let denominator = weights.iter().sum::<f64>();
    let exact: Vec<_> = weights
        .iter()
        .map(|w| remaining as f64 * w / denominator)
        .collect();
    let mut counts: Vec<_> = exact.iter().map(|v| minimum + *v as usize).collect();
    let mut order: Vec<_> = (0..weights.len()).collect();
    order.sort_by(|&a, &b| exact[b].fract().total_cmp(&exact[a].fract()));
    for i in order.into_iter().take(total - counts.iter().sum::<usize>()) {
        counts[i] += 1;
    }
    counts
}

struct Section {
    template: Value,
    hashes: BTreeSet<String>,
    datasets: Map<String, Value>,
}

type Generated = (Value, Map<String, Value>, Vec<Value>);

impl Profiles {
    pub fn enabled(&self) -> bool {
        self.source.is_some() || self.supply.is_some() || self.camadas.is_some()
    }

    pub fn generate(&self, seed: u32) -> Option<Generated> {
        if !(1..=200000).contains(&self.rows) {
            return None;
        }
        let mut semantic = json!({"schema_version":"2.0.0","name":"Composite fictional demo (synthetic)","relationships":[],"parameters":[],"filters":[],"entities":[],"metrics":[],"rls_intents":[]});
        let mut datasets = Map::new();
        let mut documents = Vec::new();
        let mut provenance = Vec::new();
        for (file, template) in [
            (&self.source, include_str!("../../../fixtures/revenue.json")),
            (&self.supply, include_str!("../../../fixtures/supply.json")),
            (
                &self.camadas,
                include_str!("../../../fixtures/camadas.json"),
            ),
        ] {
            let Some(file) = file else { continue };
            let mut profile = read(file)?;
            let template: Value = serde_json::from_str(template).ok()?;
            let financial = template.get("views").is_none();
            let Section {
                mut template,
                hashes,
                datasets: section,
            } = if financial {
                profile = json!({"aggregate_profile":profile});
                if let Some(path) = &self.metadata {
                    profile["metadata_profile"] = read(path)?;
                }
                if let Some(path) = &self.relationships {
                    profile["relationships_profile"] = read(path)?;
                }
                revenue::generate(template, &profile, seed, self.rows)?
            } else {
                structure::generate(template, &profile, seed, self.rows)?
            };
            let digest = canonical_sha256(&profile).ok()?;
            let sources = hashes.iter().cloned().collect::<Vec<_>>().join(", ");
            let mut info = template["provenance"].take();
            info["seed"] = json!(seed);
            info["requested_rows"] = json!(self.rows);
            info["source_profile_sha256"] = json!(digest);
            info["source_hashes"] = json!(hashes);
            provenance.push(info);
            for doc in template["documents"].as_array_mut()? {
                doc["text"] = json!(
                    doc["text"]
                        .as_str()?
                        .replace("{seed}", &seed.to_string())
                        .replace("{profile}", &digest)
                        .replace("{sources}", &sources)
                );
                documents.push(doc.take());
            }
            for (name, rows) in section {
                for key in ["entities", "metrics", "rls_intents"] {
                    let field = if key == "entities" { "name" } else { "entity" };
                    for item in template[key].as_array()? {
                        let item = if financial {
                            serde_json::from_str(&item.to_string().replace("view_00", &name))
                                .ok()?
                        } else if item[field] == name {
                            item.clone()
                        } else {
                            continue;
                        };
                        semantic[key].as_array_mut()?.push(item);
                    }
                }
                if datasets.insert(name, rows).is_some() {
                    return None;
                }
            }
        }
        semantic["description"] = json!(spaced_json(
            &json!({"kind":"synthetic","provenance":provenance})
        ));
        Some((semantic, datasets, documents))
    }
}
