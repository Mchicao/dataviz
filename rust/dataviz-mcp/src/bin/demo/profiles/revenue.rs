use super::{Random, Section, allocate, hash};
use chrono::{Days, NaiveDate};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};
use unicode_normalization::{UnicodeNormalization, char::is_combining_mark};

fn share(v: &Value) -> Option<f64> {
    v.as_f64().filter(|x| (0.0..=1.0).contains(x))
}

fn validate(table: &Value) -> Option<()> {
    let columns = table["columns"].as_array()?;
    let names = columns
        .iter()
        .map(|c| c["name"].as_str())
        .collect::<Option<BTreeSet<_>>>()?;
    if names.len() != columns.len() {
        return None;
    }
    let mut seen = BTreeSet::new();
    for f in table["profiles"].as_array()? {
        let name = f["field"].as_str()?;
        if !names.contains(name) || !seen.insert(name) {
            return None;
        }
        if let Some(v) = f.get("null_share") {
            share(v)?;
        }
        for key in ["sign_shares", "magnitude_shares"] {
            if let Some(weights) = f.get(key) {
                for v in weights.as_object()?.values() {
                    share(v)?;
                }
            }
        }
        if let Some(weights) = f.get("largest_category_shares") {
            for v in weights.as_array()? {
                share(v)?;
            }
        }
    }
    Some(())
}

pub(super) fn generate(
    mut template: Value,
    profile: &Value,
    seed: u32,
    total: usize,
) -> Option<Section> {
    let source = &profile["aggregate_profile"];
    let resolution = share(&source["shares_rounded_to"])?;
    let extracts = source["extracts"].as_array()?;
    if resolution == 0.0
        || resolution > 0.25
        || source["minimum_group_size"].as_u64()? < 20
        || !(1..=128).contains(&extracts.len())
    {
        return None;
    }
    let mut hashes = BTreeSet::from([hash(&source["source_sha256"])?]);
    if let Some(meta) = profile.get("metadata_profile") {
        meta.as_object()?;
        for key in ["tableau", "pbix"] {
            if let Some(items) = meta.get(key) {
                for item in items.as_array()? {
                    hashes.insert(hash(&item["sha256"])?);
                }
            }
        }
    }
    let mut views = BTreeMap::new();
    let mut indices = BTreeSet::new();
    for extract in extracts {
        let index = extract["extract_index"].as_u64()?;
        let tables = extract["tables"].as_array()?;
        if index >= 10000 || !indices.insert(index) || !(1..=128).contains(&tables.len()) {
            return None;
        }
        let digest = hash(&extract["extract_sha256"])?;
        for (i, table) in tables.iter().enumerate() {
            validate(table)?;
            let name = if tables.len() == 1 {
                format!("view_{index:02}")
            } else {
                format!("view_{index:02}_{i:02}")
            };
            views.insert(name, (table["row_count"].as_u64()?, table, digest.clone()));
        }
    }
    let weights: Vec<_> = views
        .values()
        .filter(|v| v.0 > 0)
        .map(|v| v.0 as f64)
        .collect();
    if weights.is_empty() || weights.len() > total {
        return None;
    }
    let mut counts = allocate(&weights, total, 20).into_iter();
    let mut datasets = Map::new();
    let mut sources = json!({});
    let mut rng = Random::new(seed);
    for (name, (size, table, digest)) in views {
        let count = if size == 0 { 0 } else { counts.next()? };
        sources[&name] = json!(digest);
        let view = View {
            fields: table["profiles"].as_array()?,
            size,
            count,
            resolution,
        };
        datasets.insert(name.clone(), view.rows(&name, seed, &mut rng)?);
    }
    template["provenance"]["view_sources"] = sources;
    Some(Section {
        template,
        hashes,
        datasets,
    })
}

struct View<'a> {
    fields: &'a [Value],
    size: u64,
    count: usize,
    resolution: f64,
}

fn missing(f: &Value) -> f64 {
    f["null_share"].as_f64().unwrap_or(0.0)
}

fn shuffle<T>(values: &mut [T], rng: &mut Random) {
    for i in (1..values.len()).rev() {
        values.swap(i, rng.below(i as u32 + 1) as usize);
    }
}

fn band(key: &str) -> Option<(u64, u64)> {
    match key {
        "abs_below_1e1" | "abs_1e0_to_1e1" => Some((1, 9)),
        "abs_1e9_plus" => Some((1000000000, 9999999999)),
        _ => {
            let (low, high) = key.strip_prefix("abs_1e")?.split_once("_to_1e")?;
            if low.len() != 1 || high.len() != 1 {
                return None;
            }
            let low = low.parse::<u32>().ok()?;
            let high = high.parse::<u32>().ok()?;
            (low > 0 && low < high && high <= 9).then(|| (10u64.pow(low), 10u64.pow(high) - 1))
        }
    }
}

fn draw(rng: &mut Random, range: u64) -> u64 {
    if range <= u64::from(u32::MAX) {
        return u64::from(rng.below(range as u32));
    }
    loop {
        let low = u64::from(rng.next());
        let high = u64::from(rng.next() >> range.leading_zeros());
        let value = low | (high << 32);
        if value < range {
            return value;
        }
    }
}

impl View<'_> {
    fn field(&self, role: &str, tokens: &[&str]) -> Option<&Value> {
        self.fields
            .iter()
            .filter(|f| {
                if f["role"] != role {
                    return false;
                }
                if role == "date_candidate"
                    && f["supported_month_span"]
                        .as_array()
                        .is_none_or(Vec::is_empty)
                {
                    return false;
                }
                if tokens.is_empty() {
                    return true;
                }
                let name: String = f["field"]
                    .as_str()
                    .unwrap_or_default()
                    .to_lowercase()
                    .nfd()
                    .filter(|c| !is_combining_mark(*c))
                    .collect();
                tokens.iter().any(|&t| name.contains(t))
            })
            .min_by(|a, b| missing(a).total_cmp(&missing(b)))
    }

    fn present(&self, f: &Value, supported: bool) -> usize {
        let fraction = if supported && missing(f) == 1.0 {
            1.0 - self.resolution / 2.0
        } else {
            missing(f)
        };
        let nulls = (fraction * self.count as f64).round_ties_even() as usize;
        (self.count - nulls).max(usize::from(supported && self.count > 0))
    }

    fn distribution<T: Clone>(&self, weights: Vec<(T, f64)>, n: usize, rng: &mut Random) -> Vec<T> {
        let normalized = weights
            .iter()
            .map(|w| w.1.max(self.resolution / 2.0))
            .collect::<Vec<_>>();
        let mut values = Vec::with_capacity(n);
        for ((v, _), count) in weights.into_iter().zip(allocate(&normalized, n, 1)) {
            values.extend(std::iter::repeat_n(v, count));
        }
        shuffle(&mut values, rng);
        values
    }

    fn categories(&self, tokens: &[&str], prefix: &str, rng: &mut Random) -> Option<Vec<Value>> {
        let Some(f) = self.field("category", tokens) else {
            return Some(vec![Value::Null; self.count]);
        };
        let categories = f
            .get("categories_at_least_20")
            .map_or(Some(0), Value::as_u64)?;
        if categories > 100000 {
            return None;
        }
        if categories == 0 {
            return Some(vec![Value::Null; self.count]);
        }
        let n = self.present(f, true);
        let size = (categories as usize).min(n.max(1));
        let mut weights = f["largest_category_shares"]
            .as_array()
            .into_iter()
            .flatten()
            .take(size)
            .map(share)
            .collect::<Option<Vec<_>>>()?;
        let tail = (1.0 - weights.iter().sum::<f64>()).max(self.resolution / 2.0)
            / (size - weights.len()).max(1) as f64;
        weights.resize(size, tail);
        let mut values = self.distribution(
            weights
                .into_iter()
                .enumerate()
                .map(|(i, w)| (json!(format!("{prefix}-{:02}", i + 1)), w))
                .collect(),
            n,
            rng,
        );
        values.resize(self.count, Value::Null);
        shuffle(&mut values, rng);
        Some(values)
    }

    fn amounts(&self, rng: &mut Random) -> Option<Vec<Value>> {
        let Some(f) = self.field("financial_amount", &[]) else {
            return Some(vec![Value::Null; self.count]);
        };
        let Some(weights) = f["magnitude_shares"].as_object().filter(|m| !m.is_empty()) else {
            return Some(vec![Value::Null; self.count]);
        };
        let mut magnitudes = vec![];
        for (k, v) in weights {
            if k != "zero" {
                magnitudes.push((band(k)?, share(v)?));
            }
        }
        let mut signs = vec![];
        if let Some(map) = f["sign_shares"].as_object().filter(|m| !m.is_empty()) {
            for (k, v) in map {
                signs.push((
                    match k.as_str() {
                        "positive" => 1i64,
                        "negative" => -1,
                        "zero" => 0,
                        _ => return None,
                    },
                    share(v)?,
                ));
            }
        } else {
            signs.push((1, 1.0));
            if let Some(zero) = weights.get("zero") {
                signs.push((0, share(zero)?));
            }
        }
        let signs = self.distribution(signs, self.present(f, true), rng);
        let mut bands = self
            .distribution(magnitudes, signs.iter().filter(|&&s| s != 0).count(), rng)
            .into_iter();
        let mut amounts = Vec::with_capacity(self.count);
        for sign in signs {
            if sign == 0 {
                amounts.push(json!(0));
                continue;
            }
            let (low, high) = bands.next()?;
            let step = (low / 100).max(1);
            let amount = (low + draw(rng, high - low + 1)) / step * step;
            amounts.push(json!(sign * amount as i64));
        }
        amounts.resize(self.count, Value::Null);
        shuffle(&mut amounts, rng);
        Some(amounts)
    }

    fn rows(&self, name: &str, seed: u32, rng: &mut Random) -> Option<Value> {
        let amount = self.amounts(rng)?;
        let clinics = self.categories(&["centro", "clinic"], "CLINIC", rng)?;
        let companies = self.categories(&["sociedad", "company"], "COMPANY", rng)?;
        let documents = self.categories(&["clase_documento", "document"], "DOCUMENT", rng)?;
        let customers = self.categories(&["tipo_cliente", "customer"], "CUSTOMER", rng)?;
        let status = self.categories(&["estatus", "status"], "STATUS", rng)?;
        let mut episodes = vec![];
        if let Some(f) = self.field("episode_identifier", &[]) {
            let n = self.present(f, f["distinct_rounded_20"] != "suppressed");
            let ratio = f["distinct_rounded_20"].as_u64().unwrap_or(0) as f64
                / (self.size as f64 * (1.0 - missing(f))).max(1.0);
            let mut pool = ((n as f64 * ratio.min(1.0)).round_ties_even() as usize).max(1);
            if f["unique_among_non_null"] == false && n > 1 {
                pool = pool.min(n - 1)
            }
            for i in 0..n {
                episodes.push(json!(format!("E-{seed:08x}-{name}-{:05}", i % pool)));
            }
        }
        episodes.resize(self.count, Value::Null);
        shuffle(&mut episodes, rng);
        let mut ages = vec![None; self.count];
        if let Some(f) = self.field("date_candidate", &[]) {
            let span = f["supported_month_span"].as_array()?;
            if span.len() != 2 {
                return None;
            }
            let parse = |v: &Value| {
                NaiveDate::parse_from_str(&format!("{}-01", v.as_str()?), "%Y-%m-%d").ok()
            };
            let days = (parse(&span[1])? - parse(&span[0])?).num_days();
            if !(0..=73000).contains(&days) {
                return None;
            }
            for age in ages.iter_mut().take(self.present(f, true)) {
                *age = Some(rng.below(days as u32 + 31));
            }
            shuffle(&mut ages, rng);
        }
        let epoch = NaiveDate::from_ymd_opt(2026, 1, 1)?;
        let rows = ages
            .iter()
            .enumerate()
            .map(|(i, &age)| {
                let date = age.map(|days| (epoch - Days::new(u64::from(days))).to_string());
                json!([
                    format!("F-{seed:08x}-{name}-{i:06}"),
                    episodes[i],
                    clinics[i].as_str().unwrap_or("CLINIC-UNASSIGNED"),
                    companies[i],
                    documents[i],
                    customers[i],
                    status[i],
                    date,
                    age,
                    amount[i]
                ])
            })
            .collect();
        Some(Value::Array(rows))
    }
}
