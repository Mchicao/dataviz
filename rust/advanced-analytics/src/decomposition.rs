use serde_json::{Map, Value, json};

use crate::input::{Fields, finite_number, scalar_key};

const MAX_CANDIDATES: usize = 32;
const MAX_MEMBERS: usize = 10_000;

pub fn run(input: &Map<String, Value>) -> Result<Value, &'static str> {
    let fields = Fields::new(input, &["operation", "mode", "candidates"])?;
    let high = match fields.string("mode")? {
        "high" => true,
        "low" => false,
        _ => return Err("invalid_mode"),
    };
    let candidates = fields.array("candidates")?;
    if candidates.is_empty() || candidates.len() > MAX_CANDIDATES {
        return Err("invalid_candidates");
    }
    let mut ranking = Vec::new();
    let mut branches = Vec::with_capacity(candidates.len());
    for candidate in candidates {
        let candidate = candidate.as_object().ok_or("invalid_candidate")?;
        let candidate = Fields::new(candidate, &["alias", "members"])?;
        let alias = candidate.string("alias")?;
        let members = candidate.array("members")?;
        if members.len() > MAX_MEMBERS {
            return Err("too_many_members");
        }
        let mut rows = Vec::with_capacity(members.len());
        for member in members {
            let member = member.as_object().ok_or("invalid_member")?;
            let member = Fields::new(member, &["value", "metric"])?;
            let value = member.required("value")?;
            scalar_key(value).ok_or("invalid_member")?;
            let metric = member
                .optional("metric")
                .map(|m| finite_number(m).ok_or("invalid_metric"))
                .transpose()?;
            rows.push((value.clone(), metric));
        }
        rows.sort_by(|a, b| match (a.1, b.1) {
            (Some(x), Some(y)) if high => y.total_cmp(&x),
            (Some(x), Some(y)) => x.total_cmp(&y),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => std::cmp::Ordering::Equal,
        });
        let total = rows.iter().filter_map(|row| row.1).sum::<f64>();
        if let Some((value, Some(metric))) = rows.first().cloned() {
            ranking.push(json!({
                "alias": alias,
                "value": value,
                "metric": metric,
                "share": if total != 0.0 { json!(metric / total) } else { Value::Null },
                "members": rows.len(),
            }));
        }
        branches.push(json!({
            "alias": alias,
            "members": rows.into_iter().map(|(value, metric)| json!({"value": value, "metric": metric})).collect::<Vec<_>>(),
        }));
    }
    ranking.sort_by(|a, b| {
        let (x, y) = (
            a["metric"].as_f64().unwrap_or(0.0),
            b["metric"].as_f64().unwrap_or(0.0),
        );
        if high {
            y.total_cmp(&x)
        } else {
            x.total_cmp(&y)
        }
    });
    Ok(json!({
        "mode": if high { "high" } else { "low" },
        "recommendation": ranking.first().cloned().unwrap_or(Value::Null),
        "ranking": ranking,
        "branches": branches,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recommends_the_dimension_with_the_extreme_member() {
        let input = json!({"operation": "decomposition", "mode": "high", "candidates": [
            {"alias": "region", "members": [{"value": "West", "metric": 40.0}, {"value": "East", "metric": 60.0}]},
            {"alias": "segment", "members": [{"value": "Consumer", "metric": 90.0}, {"value": null, "metric": 10.0}]},
        ]});
        let output = run(input.as_object().unwrap()).unwrap();
        assert_eq!(output["recommendation"]["alias"], "segment");
        assert_eq!(output["recommendation"]["value"], "Consumer");
        let low =
            json!({"operation": "decomposition", "mode": "low", "candidates": input["candidates"]});
        let output = run(low.as_object().unwrap()).unwrap();
        assert_eq!(output["recommendation"]["alias"], "segment");
        assert!(output["recommendation"]["value"].is_null());
        assert_eq!(output["branches"][0]["members"][0]["value"], "West");
    }
}
