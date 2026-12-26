use std::collections::HashMap;

use serde_json::{Value, json};

use super::{
    MAX_PARAMETERS, Thresholds, bin_factors, factor_names, level_position, observations, thresholds,
};
use crate::input::{Fields, finite_number};

const ROUNDING_TOLERANCE: f64 = 4.0 * f64::EPSILON;

#[derive(Clone, Copy)]
enum Direction {
    Increase,
    Decrease,
}

impl Direction {
    fn parse(value: &Value) -> Result<Self, &'static str> {
        match value.as_str() {
            Some("increase") => Ok(Self::Increase),
            Some("decrease") => Ok(Self::Decrease),
            _ => Err("invalid_direction"),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Increase => "increase",
            Self::Decrease => "decrease",
        }
    }

    fn strength(self, delta: f64) -> f64 {
        match self {
            Self::Increase => delta,
            Self::Decrease => -delta,
        }
    }
}

#[derive(Clone, Copy, Default)]
struct CompensatedSum {
    value: f64,
    correction: f64,
}

impl CompensatedSum {
    fn add(&mut self, term: f64) {
        let next = self.value + term;
        self.correction += if self.value.abs() >= term.abs() {
            (self.value - next) + term
        } else {
            (term - next) + self.value
        };
        self.value = next;
    }

    fn merge(&mut self, other: Self) {
        self.add(other.value);
        self.add(other.correction);
    }
}

#[derive(Clone, Copy, Default)]
struct Aggregate {
    count: f64,
    sum: CompensatedSum,
}

impl Aggregate {
    fn observe(&mut self, count: f64, outcome: f64) {
        self.count += count;
        self.sum.add(count * outcome);
    }

    fn merge(&mut self, other: Self) {
        self.count += other.count;
        self.sum.merge(other.sum);
    }

    fn mean(self) -> Result<f64, &'static str> {
        finite((self.sum.value + self.sum.correction) / self.count)
    }
}

fn finite(value: f64) -> Result<f64, &'static str> {
    if value.is_finite() {
        Ok(value)
    } else {
        Err("outcome_overflow")
    }
}

struct Level {
    key: String,
    value: Value,
    aggregate: Aggregate,
}

struct Effect<'a> {
    factor: usize,
    level: &'a Level,
    mean: f64,
    other_mean: f64,
    delta: f64,
}

fn parameter_width(levels: &[Vec<Level>], min_group: f64) -> usize {
    levels.iter().fold(1, |width, list| {
        let supported = list
            .iter()
            .filter(|level| level.aggregate.count >= min_group)
            .count();
        let pooled = usize::from(supported < list.len());
        width + (supported + pooled).saturating_sub(1)
    })
}

fn complement(levels: &[Level], excluded: usize) -> Aggregate {
    let mut rest = Aggregate::default();
    for (position, level) in levels.iter().enumerate() {
        if position != excluded {
            rest.merge(level.aggregate);
        }
    }
    rest
}

fn effects(
    levels: &[Vec<Level>],
    direction: Direction,
    min_group: f64,
    tolerance: f64,
) -> Result<Vec<Effect<'_>>, &'static str> {
    let mut effects = Vec::new();
    for (factor, list) in levels.iter().enumerate() {
        for (position, level) in list.iter().enumerate() {
            if level.aggregate.count < min_group {
                continue;
            }
            let rest = complement(list, position);
            if rest.count < min_group {
                continue;
            }
            let mean = level.aggregate.mean()?;
            let other_mean = rest.mean()?;
            let delta = finite(mean - other_mean)?;
            if direction.strength(delta) > tolerance {
                effects.push(Effect {
                    factor,
                    level,
                    mean,
                    other_mean,
                    delta,
                });
            }
        }
    }
    effects.sort_by(|a, b| {
        direction
            .strength(b.delta)
            .total_cmp(&direction.strength(a.delta))
            .then_with(|| b.level.aggregate.count.total_cmp(&a.level.aggregate.count))
            .then_with(|| a.factor.cmp(&b.factor))
            .then_with(|| a.level.key.cmp(&b.level.key))
    });
    Ok(effects)
}

pub(super) fn run(fields: &Fields<'_>, direction: &Value) -> Result<Value, &'static str> {
    let direction = Direction::parse(direction)?;
    let factors = factor_names(fields)?;
    if !fields.required("target")?.is_null() {
        return Err("invalid_target");
    }
    let Thresholds { min_group, .. } = thresholds(fields)?;
    let rows = observations(fields.array("rows")?, factors.len(), finite_number)?;
    let first = rows.first().ok_or("no_observations")?.measure;
    if rows.iter().all(|row| row.measure == first) {
        return Err("constant_outcome");
    }
    let binning = bin_factors(fields, &factors, &rows)?;
    let mut lookups: Vec<HashMap<String, usize>> = vec![HashMap::new(); factors.len()];
    let mut levels: Vec<Vec<Level>> = factors.iter().map(|_| Vec::new()).collect();
    let mut overall = Aggregate::default();
    let mut magnitude = 0.0_f64;
    for row in &rows {
        overall.observe(row.count, row.measure);
        magnitude = magnitude.max(row.measure.abs());
        for (factor, member) in row.members.iter().enumerate() {
            let list = &mut levels[factor];
            let position = level_position(
                &mut lookups[factor],
                list,
                binning.cuts[factor].as_deref(),
                member,
                |key, value| Level {
                    key,
                    value,
                    aggregate: Aggregate::default(),
                },
            )?;
            list[position].aggregate.observe(row.count, row.measure);
        }
    }
    if parameter_width(&levels, min_group) > MAX_PARAMETERS {
        return Err("too_many_levels");
    }
    let mean = overall.mean()?;
    let tolerance = magnitude * ROUNDING_TOLERANCE;
    let influencers = effects(&levels, direction, min_group, tolerance)?
        .into_iter()
        .map(|effect| {
            json!({
                "factor": factors[effect.factor],
                "member": effect.level.value,
                "count": effect.level.aggregate.count,
                "mean": effect.mean,
                "other_mean": effect.other_mean,
                "delta": effect.delta,
            })
        })
        .collect::<Vec<_>>();
    let constant_factors = factors
        .iter()
        .zip(&levels)
        .filter(|(_, list)| list.len() == 1)
        .map(|(name, _)| name)
        .collect::<Vec<_>>();
    Ok(json!({
        "direction": direction.name(),
        "total": overall.count,
        "mean": mean,
        "numeric_factors": binning.summary,
        "constant_factors": constant_factors,
        "influencers": influencers,
    }))
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use crate::execute;

    fn request(direction: &str, factors: Value, rows: Value) -> Value {
        json!({
            "operation": "key_influencers",
            "direction": direction,
            "target": null,
            "factors": factors,
            "rows": rows,
        })
    }

    fn members(result: &Value) -> Vec<&Value> {
        result["influencers"]
            .as_array()
            .unwrap()
            .iter()
            .map(|effect| &effect["member"])
            .collect()
    }

    #[test]
    fn compares_weighted_means_in_both_directions_with_the_exact_shape() {
        let rows = json!([
            {"outcome": 100, "members": ["Anne", "Web"], "count": 10},
            {"outcome": 200, "members": ["Anne", "Web"], "count": 30},
            {"outcome": 90, "members": ["Bruno", "Web"], "count": 40},
            {"outcome": 50, "members": ["Carla", "Web"], "count": 20},
            {"outcome": null, "members": ["Carla", "Phone"], "count": 500},
            {"outcome": 9999, "members": ["Carla", "Phone"], "count": 0},
        ]);
        let factors = json!(["Team", "Channel"]);
        assert_eq!(
            execute(&request("increase", factors.clone(), rows.clone())).unwrap(),
            json!({
                "direction": "increase",
                "total": 100.0,
                "mean": 116.0,
                "numeric_factors": [],
                "constant_factors": ["Channel"],
                "influencers": [{
                    "factor": "Team", "member": "Anne", "count": 40.0,
                    "mean": 175.0, "other_mean": 4600.0 / 60.0,
                    "delta": 175.0 - 4600.0 / 60.0,
                }],
            })
        );
        let decrease = execute(&request("decrease", factors, rows)).unwrap();
        assert_eq!(decrease["direction"], "decrease");
        assert_eq!(
            decrease["influencers"],
            json!([
                {"factor": "Team", "member": "Carla", "count": 20.0,
                    "mean": 50.0, "other_mean": 132.5, "delta": -82.5},
                {"factor": "Team", "member": "Bruno", "count": 40.0,
                    "mean": 90.0, "other_mean": 8000.0 / 60.0,
                    "delta": 90.0 - 8000.0 / 60.0},
            ])
        );
    }

    #[test]
    fn ranks_effects_and_breaks_ties_independently_of_row_order() {
        let mut rows = vec![
            json!({"outcome": 30, "members": ["B", "y"], "count": 10}),
            json!({"outcome": 30, "members": ["A", "y"], "count": 10}),
            json!({"outcome": 10, "members": ["C", "x"], "count": 10}),
            json!({"outcome": 0, "members": ["D", "x"], "count": 10}),
        ];
        let factors = json!(["Letter", "Axis"]);
        let expected = execute(&request("increase", factors.clone(), json!(rows))).unwrap();
        assert_eq!(members(&expected), [&json!("y"), &json!("A"), &json!("B")]);
        rows.reverse();
        assert_eq!(
            execute(&request("increase", factors, json!(rows))).unwrap(),
            expected
        );
    }

    #[test]
    fn min_group_guards_the_member_and_its_complement() {
        let rows = json!([
            {"outcome": 1000, "members": ["Small"], "count": 9},
            {"outcome": 20, "members": ["Mid"], "count": 10},
            {"outcome": 10, "members": ["Large"], "count": 50},
        ]);
        let mut body = request("increase", json!(["Group"]), rows);
        assert_eq!(members(&execute(&body).unwrap()), Vec::<&Value>::new());
        body["min_group"] = json!(9);
        assert_eq!(members(&execute(&body).unwrap()), [&json!("Small")]);

        let lopsided = json!([
            {"outcome": 20, "members": ["Bulk"], "count": 91},
            {"outcome": 1, "members": ["Rest"], "count": 9},
        ]);
        let mut body = request("increase", json!(["Group"]), lopsided);
        assert_eq!(members(&execute(&body).unwrap()), Vec::<&Value>::new());
        body["min_group"] = json!(9);
        assert_eq!(members(&execute(&body).unwrap()), [&json!("Bulk")]);
    }

    #[test]
    fn numeric_factors_use_weighted_quartiles_and_keep_missing_members() {
        let body = json!({
            "operation": "key_influencers", "direction": "decrease", "target": null,
            "factors": ["cost"], "numeric_factors": ["cost"],
            "rows": [
                {"outcome": 10, "members": [1], "count": 70},
                {"outcome": 20, "members": [2], "count": 5},
                {"outcome": 30, "members": [3], "count": 25},
                {"outcome": 4, "members": [null], "count": 20},
                {"outcome": null, "members": [100], "count": 500},
            ],
        });
        let result = execute(&body).unwrap();
        assert_eq!(
            result["numeric_factors"],
            json!([{"factor": "cost", "method": "weighted_quartiles", "cut_points": [1.0, 2.0]}])
        );
        assert_eq!(members(&result), [&Value::Null, &json!("≤ 1")]);
        assert_eq!(result["influencers"][1]["count"], 70.0);
        assert_eq!(result["influencers"][1]["mean"], 10.0);
    }

    #[test]
    fn arithmetic_stays_accurate_and_finite() {
        let cancelling = json!([
            {"outcome": 1e16, "members": ["A"], "count": 1},
            {"outcome": 101, "members": ["A"], "count": 1},
            {"outcome": -1e16, "members": ["A"], "count": 1},
            {"outcome": 1, "members": ["B"], "count": 1},
        ]);
        let mut body = request("increase", json!(["Group"]), cancelling);
        body["min_group"] = json!(1);
        let result = execute(&body).unwrap();
        assert_eq!(result["mean"], 25.5);
        assert_eq!(result["influencers"][0]["mean"], 101.0 / 3.0);

        let equal_means = json!([
            {"outcome": 0.1, "members": ["A"], "count": 30},
            {"outcome": 0.3, "members": ["A"], "count": 30},
            {"outcome": 0.1, "members": ["B"], "count": 70},
            {"outcome": 0.3, "members": ["B"], "count": 70},
        ]);
        for direction in ["increase", "decrease"] {
            let body = request(direction, json!(["Group"]), equal_means.clone());
            assert_eq!(execute(&body).unwrap()["influencers"], json!([]));
        }

        let overflowing = json!([
            {"outcome": 1e308, "members": ["A"], "count": 10},
            {"outcome": -1e308, "members": ["B"], "count": 10},
        ]);
        assert_eq!(
            execute(&request("increase", json!(["Group"]), overflowing)),
            Err("outcome_overflow")
        );
    }

    #[test]
    fn rejects_invalid_modes_and_outcomes() {
        let rows = json!([
            {"outcome": 1, "members": ["A"], "count": 10},
            {"outcome": 2, "members": ["B"], "count": 10},
        ]);
        let valid = request("increase", json!(["Group"]), rows);
        assert!(execute(&valid).is_ok());
        for (field, value, reason) in [
            ("direction", json!("up"), "invalid_direction"),
            ("direction", json!(1), "invalid_direction"),
            ("target", json!(1), "invalid_target"),
            ("factors", json!([]), "invalid_factors"),
            ("numeric_factors", json!(["Other"]), "invalid_factors"),
            (
                "numeric_factors",
                json!(["Group"]),
                "invalid_numeric_member",
            ),
            ("min_group", json!(0), "invalid_threshold"),
            ("alpha", json!(0), "invalid_threshold"),
            ("max_depth", json!(9), "invalid_depth"),
            ("rows", json!([]), "no_observations"),
        ] {
            let mut body = valid.clone();
            body[field] = value;
            assert_eq!(execute(&body), Err(reason), "{field}");
        }
        for outcome in [json!("1"), json!(true), json!([1])] {
            let mut body = valid.clone();
            body["rows"][0]["outcome"] = outcome;
            assert_eq!(execute(&body), Err("invalid_outcome"));
        }
        let mut constant = valid.clone();
        constant["rows"][1]["outcome"] = json!(1.0);
        assert_eq!(execute(&constant), Err("constant_outcome"));
    }

    #[test]
    fn keeps_row_and_level_limits() {
        let wide = |factors: usize, levels: usize| {
            let names = (0..factors).map(|i| format!("f{i}")).collect::<Vec<_>>();
            let rows = (0..levels)
                .map(|i| json!({"outcome": i, "members": vec![i; factors], "count": 10}))
                .collect::<Vec<_>>();
            request("increase", json!(names), json!(rows))
        };
        assert!(execute(&wide(1, 256)).is_ok());
        assert_eq!(execute(&wide(1, 257)), Err("too_many_levels"));
        assert!(execute(&wide(2, 128)).is_ok());
        assert_eq!(execute(&wide(2, 129)), Err("too_many_levels"));
        assert_eq!(execute(&wide(13, 2)), Err("invalid_factors"));
        let mut body = wide(1, 2);
        body["rows"] = Value::Array(vec![Value::Null; 50_001]);
        assert_eq!(execute(&body), Err("too_many_rows"));
    }

    #[test]
    fn a_null_direction_keeps_the_categorical_contract() {
        let mut body = json!({
            "operation": "key_influencers", "factors": ["Group"], "target": 1,
            "rows": [
                {"outcome": 1, "members": ["A"], "count": 30},
                {"outcome": 2, "members": ["A"], "count": 10},
                {"outcome": 1, "members": ["B"], "count": 10},
                {"outcome": 2, "members": ["B"], "count": 30},
            ],
        });
        let categorical = execute(&body).unwrap();
        assert_eq!(categorical["hits"], 40.0);
        assert_eq!(categorical["model"]["family"], "binomial_logit");
        body["direction"] = Value::Null;
        assert_eq!(execute(&body).unwrap(), categorical);
    }
}
