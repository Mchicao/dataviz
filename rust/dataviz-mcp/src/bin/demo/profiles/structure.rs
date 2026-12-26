use super::{Random, Section, allocate, hash};
use serde_json::{Map, Value, json};

fn sorted(value: &Value) -> Option<Vec<&str>> {
    let mut values = value
        .as_array()?
        .iter()
        .map(Value::as_str)
        .collect::<Option<Vec<_>>>()?;
    values.sort_unstable();
    Some(values)
}

pub(super) fn generate(
    mut template: Value,
    profile: &Value,
    seed: u32,
    total: usize,
) -> Option<Section> {
    let sources = profile["source_hashes"].as_array()?;
    if profile["kind"] != "structure_only_profile" || !(1..=8).contains(&sources.len()) {
        return None;
    }
    let hashes = sources.iter().map(hash).collect::<Option<_>>()?;
    let mut params = json!({});
    for (name, range) in template["parameters"].as_object()? {
        let n = profile.get(name).unwrap_or(&range[2]).as_u64()?;
        if !(range[0].as_u64()?..=range[1].as_u64()?).contains(&n) {
            return None;
        }
        params[name] = json!(n);
    }
    let mut views = Vec::new();
    for (name, fields) in profile["views"].as_object()? {
        let Some(expected) = template["views"].get(name) else {
            continue;
        };
        for key in ["dimensions", "measures"] {
            if sorted(&fields[key])? != sorted(&expected[key])? {
                return None;
            }
        }
        views.push(name);
    }
    if views.is_empty() || total < views.len() {
        return None;
    }
    let mut rng = Random::new(seed);
    let mut datasets = Map::new();
    let counts = allocate(&vec![1.0; views.len()], total, 20);
    for (name, count) in views.into_iter().zip(counts) {
        let rows = (0..count)
            .map(|i| row(name, i, &mut rng, &params))
            .collect();
        datasets.insert(name.clone(), Value::Array(rows));
    }
    template["provenance"]["view_parameters"] = params;
    Some(Section {
        template,
        hashes,
        datasets,
    })
}

fn label(prefix: &str, index: u32) -> String {
    format!("{prefix}-{:02}", index + 1)
}

impl Random {
    fn weighted(&mut self, prefix: &str, count: u32, head: f64) -> String {
        if count == 1 {
            return label(prefix, 0);
        }
        let rest = (1.0 - head) / f64::from(count - 1);
        let mut cumulative = head;
        let total = (1..count).fold(head, |sum, _| sum + rest);
        let draw = self.random() * total;
        for index in 0..count - 1 {
            if draw < cumulative {
                return label(prefix, index);
            }
            cumulative += rest;
        }
        label(prefix, count - 1)
    }

    fn bucket(&mut self, n: u32) -> String {
        let draw = self.random() * (2.0 - 2.0_f64.powi(1 - n as i32));
        let i = (0..n)
            .find(|&i| draw < 2.0 - 2.0_f64.powi(-(i as i32)))
            .unwrap_or(n - 1);
        label("AGING-BUCKET", i)
    }

    fn nullable(&mut self, probability: f64, min: u32, max: u32) -> Option<u32> {
        (self.random() >= probability).then(|| min + self.below(1 + max - min))
    }

    fn month(&mut self, count: u32) -> (u32, u32) {
        let m = 2026 * 12 + 1 - count + self.below(count);
        (m / 12, 1 + m % 12)
    }

    fn date(&mut self, count: u32) -> String {
        let (year, month) = self.month(count);
        format!("{year}-{month:02}-01")
    }
}

fn row(name: &str, i: usize, r: &mut Random, p: &Value) -> Value {
    let n = |key: &str| p[key].as_u64().unwrap() as u32;
    let company = |r: &mut Random| r.weighted("COMPANY", n("companies"), 0.6);
    let site = |r: &mut Random| label("SITE", r.below(n("sites")));
    let material = |r: &mut Random| format!("MAT-{:04}", r.below(n("materials")) + 1);
    let class = |r: &mut Random| r.weighted("MATERIAL-CLASS", 3, 0.5);
    let center = |r: &mut Random| label("CARE-CENTER", r.below(n("care_centers")));
    let insurer = |r: &mut Random| r.weighted("INSURER", n("insurers"), 0.35);
    match name {
        "stock_snapshots" => {
            let units = r.nullable(0.05, 1, 5000).unwrap_or(0);
            json!([
                format!("SNAP-{i:06}"),
                company(r),
                site(r),
                material(r),
                class(r),
                r.weighted("STOCK-STATUS", 3, 0.5),
                r.date(n("snapshot_months")),
                units,
                if units == 0 {
                    0
                } else {
                    units * (20 + r.below(881))
                },
                r.nullable(0.08, 0, 365)
            ])
        }
        "availability_checks" => {
            let availability = r.nullable(0.1, 55, 100);
            let target = [85, 90, 95, 98][r.below(4) as usize];
            json!([
                format!("CHECK-{i:06}"),
                company(r),
                site(r),
                material(r),
                class(r),
                r.weighted("DAY-CLASS", 2, 0.8),
                r.date(n("snapshot_months")),
                r.below(5001),
                r.below(401),
                target,
                availability,
                u8::from(availability.is_some()),
                u8::from(availability.is_some_and(|x| x >= target))
            ])
        }
        "purchase_orders" => {
            let closed = r.random() >= 0.3;
            let delay = closed.then(|| label("DELAY-STATUS", u32::from(r.random() < 0.25)));
            let amount = r.nullable(0.05, 1, 10000).map(|v| v * 1000);
            json!([
                format!("PO-{i:06}"),
                company(r),
                site(r),
                material(r),
                class(r),
                format!("SUP-{:04}", r.below(n("suppliers")) + 1),
                r.weighted("PURCHASE-CLASS", 3, 0.5),
                label("ORDER-STATUS", u32::from(closed)),
                delay,
                r.date(n("snapshot_months")),
                amount,
                1 + r.below(8),
                u8::from(closed && r.random() < 0.85),
                u8::from(closed)
            ])
        }
        _ => {
            let (y, m) = r.month(n("cohort_months"));
            let portion = |r: &mut Random, total: u32, low: f64, high: f64| {
                (f64::from(total) * (low + (high - low) * r.random())) as u32 / 100 * 100
            };
            match name {
                "aging_totals" => {
                    let billed = (100 + r.below(99901)) * 100;
                    let settled = portion(r, billed, 0.0, 0.85);
                    let loss = portion(r, billed, 0.0, 0.06);
                    json!([
                        format!("AGING-{i:06}"),
                        company(r),
                        center(r),
                        insurer(r),
                        r.weighted("AGREEMENT-CLASS", 3, 0.5),
                        r.weighted("ACCOUNT-CLASS", 3, 0.5),
                        r.weighted("PAYER-CLASS", 2, 0.55),
                        r.weighted("EPISODE-CLASS", 3, 0.4),
                        u8::from(r.random() < 0.35),
                        y,
                        m,
                        r.bucket(n("aging_buckets")),
                        billed,
                        settled,
                        loss,
                        billed - settled - loss
                    ])
                }
                "aging_insurer" => json!([
                    format!("INS-{i:06}"),
                    company(r),
                    center(r),
                    insurer(r),
                    y,
                    m,
                    r.bucket(n("aging_buckets")),
                    r.nullable(0.08, 10, 50000).map(|v| v * 100),
                    r.nullable(0.15, 0, 100)
                ]),
                "aging_copay" => json!([
                    format!("COPAY-{i:06}"),
                    company(r),
                    center(r),
                    y,
                    m,
                    r.bucket(n("aging_buckets")),
                    r.weighted("PAYMENT-CLASS", 2, 0.6),
                    r.nullable(0.08, 5, 20000).map(|v| v * 100),
                    r.nullable(0.15, 0, 100)
                ]),
                _ => {
                    let cohort = (100 + r.below(79901)) * 100;
                    let insured = portion(r, cohort, 0.15, 0.65);
                    let patient = portion(r, cohort, 0.02, 0.25);
                    json!([
                        format!("SETTLE-{i:06}"),
                        company(r),
                        center(r),
                        y,
                        m,
                        cohort,
                        insured + patient,
                        insured,
                        patient
                    ])
                }
            }
        }
    }
}
