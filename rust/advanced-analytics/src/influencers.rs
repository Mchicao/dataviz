mod continuous;

use std::collections::HashMap;

use serde_json::{Map, Value, json};

use crate::input::{Fields, finite_number, scalar_key};
use crate::linalg::{Mat, cholesky, cholesky_inverse, cholesky_solve};
use crate::stats::{
    benjamini_hochberg, chi2_2x2_p, chi2_sf, normal_quantile, two_proportion_p, two_sided_normal_p,
};

const MAX_ROWS: usize = 50_000;
pub(super) const MAX_FACTORS: usize = 12;
const MAX_PARAMETERS: usize = 256;
const MAX_ITERATIONS: usize = 100;
const DIVERGENCE: f64 = 30.0;

struct Level {
    key: String,
    value: Value,
    n: f64,
    hits: f64,
}

struct Cell {
    levels: Vec<usize>,
    n: f64,
    hits: f64,
}

struct Problem {
    factors: Vec<String>,
    numeric_factors: Vec<Value>,
    levels: Vec<Vec<Level>>,
    cells: Vec<Cell>,
    alpha: f64,
    min_group: f64,
    max_depth: usize,
}

struct Observation<'a> {
    members: &'a [Value],
    count: f64,
    measure: f64,
}

fn observations<'a>(
    rows: &'a [Value],
    factor_count: usize,
    evaluate: impl Fn(&Value) -> Option<f64>,
) -> Result<Vec<Observation<'a>>, &'static str> {
    if rows.len() > MAX_ROWS {
        return Err("too_many_rows");
    }
    let mut observations = Vec::with_capacity(rows.len());
    for row in rows {
        let row = row.as_object().ok_or("invalid_row")?;
        if row.len() != 3 {
            return Err("invalid_row");
        }
        let count = finite_number(row.get("count").ok_or("invalid_row")?).ok_or("invalid_count")?;
        if count < 0.0 || count.fract() != 0.0 || count > 9_007_199_254_740_991.0 {
            return Err("invalid_count");
        }
        let outcome = row.get("outcome").ok_or("invalid_row")?;
        let measure = if outcome.is_null() {
            None
        } else {
            Some(evaluate(outcome).ok_or("invalid_outcome")?)
        };
        let members = row
            .get("members")
            .and_then(Value::as_array)
            .ok_or("invalid_row")?;
        if members.len() != factor_count {
            return Err("invalid_members");
        }
        if let Some(measure) = measure.filter(|_| count > 0.0) {
            observations.push(Observation {
                members,
                count,
                measure,
            });
        }
    }
    Ok(observations)
}

fn quartile_cuts(rows: &[Observation<'_>], factor: usize) -> Result<Vec<f64>, &'static str> {
    let mut values = Vec::new();
    for row in rows {
        let member = &row.members[factor];
        if !member.is_null() {
            let value = finite_number(member).ok_or("invalid_numeric_member")?;
            values.push((value, row.count));
        }
    }
    values.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
    let mut total = 0.0;
    for (_, count) in &mut values {
        total += *count;
        *count = total;
    }
    let mut cuts = Vec::new();
    for quartile in 1..=3 {
        let target = total * f64::from(quartile) / 4.0;
        let closest = values
            .windows(2)
            .filter(|pair| pair[0].0 != pair[1].0)
            .map(|pair| pair[0])
            .min_by(|a, b| (a.1 - target).abs().total_cmp(&(b.1 - target).abs()));
        if let Some((value, _)) = closest {
            cuts.push(value);
        }
    }
    cuts.dedup();
    Ok(cuts)
}

fn interval(value: f64, cuts: &[f64]) -> Value {
    let index = cuts.partition_point(|cut| value > *cut);
    match (cuts[..index].last(), cuts.get(index)) {
        (None, Some(high)) => json!(format!("≤ {high}")),
        (Some(low), Some(high)) => json!(format!("({low}, {high}]")),
        (Some(low), None) => json!(format!("> {low}")),
        (None, None) => json!(value),
    }
}

fn request_fields(input: &Map<String, Value>) -> Result<Fields<'_>, &'static str> {
    Fields::new(
        input,
        &[
            "operation",
            "factors",
            "numeric_factors",
            "target",
            "direction",
            "rows",
            "alpha",
            "min_group",
            "max_depth",
        ],
    )
}

pub(super) fn factor_names(fields: &Fields<'_>) -> Result<Vec<String>, &'static str> {
    let names = fields.array("factors")?;
    if names.is_empty() || names.len() > MAX_FACTORS {
        return Err("invalid_factors");
    }
    let factors = names
        .iter()
        .map(|item| item.as_str().map(str::to_owned).ok_or("invalid_factors"))
        .collect::<Result<Vec<_>, _>>()?;
    if factors
        .iter()
        .enumerate()
        .any(|(i, name)| name.trim().is_empty() || name.len() > 1024 || factors[..i].contains(name))
    {
        return Err("invalid_factors");
    }
    Ok(factors)
}

struct Thresholds {
    alpha: f64,
    min_group: f64,
    max_depth: usize,
}

fn thresholds(fields: &Fields<'_>) -> Result<Thresholds, &'static str> {
    let alpha = fields.number_or("alpha", 0.05)?;
    let min_group = fields.number_or("min_group", 10.0)?;
    let max_depth = fields.number_or("max_depth", 3.0)?;
    if alpha <= 0.0 || alpha >= 0.5 || !(1.0..=1e9).contains(&min_group) {
        return Err("invalid_threshold");
    }
    if !(1.0..=4.0).contains(&max_depth) || max_depth.fract() != 0.0 {
        return Err("invalid_depth");
    }
    Ok(Thresholds {
        alpha,
        min_group,
        max_depth: max_depth as usize,
    })
}

struct Binning {
    cuts: Vec<Option<Vec<f64>>>,
    summary: Vec<Value>,
}

fn bin_factors(
    fields: &Fields<'_>,
    factors: &[String],
    rows: &[Observation<'_>],
) -> Result<Binning, &'static str> {
    let mut bins = vec![None; factors.len()];
    let mut summary = Vec::new();
    if fields.optional("numeric_factors").is_some() {
        for name in fields.array("numeric_factors")? {
            let position = factors
                .iter()
                .position(|factor| name.as_str() == Some(factor.as_str()))
                .ok_or("invalid_factors")?;
            if bins[position].is_some() {
                return Err("invalid_factors");
            }
            let cuts = quartile_cuts(rows, position)?;
            summary.push(json!({
                "factor": name, "method": "weighted_quartiles", "cut_points": cuts,
            }));
            bins[position] = Some(cuts);
        }
    }
    Ok(Binning {
        cuts: bins,
        summary,
    })
}

fn level_position<T>(
    lookup: &mut HashMap<String, usize>,
    levels: &mut Vec<T>,
    cuts: Option<&[f64]>,
    member: &Value,
    create: impl FnOnce(String, Value) -> T,
) -> Result<usize, &'static str> {
    let grouped = cuts.and_then(|cuts| finite_number(member).map(|number| interval(number, cuts)));
    let member = grouped.as_ref().unwrap_or(member);
    let key = scalar_key(member).ok_or("invalid_member")?;
    if let Some(&position) = lookup.get(&key) {
        return Ok(position);
    }
    let position = levels.len();
    if position >= MAX_PARAMETERS {
        return Err("too_many_levels");
    }
    levels.push(create(key.clone(), member.clone()));
    lookup.insert(key, position);
    Ok(position)
}

fn parse(fields: &Fields<'_>) -> Result<Problem, &'static str> {
    let factors = factor_names(fields)?;
    let target = scalar_key(fields.required("target")?).ok_or("invalid_target")?;
    let Thresholds {
        alpha,
        min_group,
        max_depth,
    } = thresholds(fields)?;
    let rows = observations(fields.array("rows")?, factors.len(), |outcome| {
        scalar_key(outcome).map(|key| if key == target { 1.0 } else { 0.0 })
    })?;
    let binning = bin_factors(fields, &factors, &rows)?;
    let mut index: Vec<HashMap<String, usize>> = vec![HashMap::new(); factors.len()];
    let mut levels: Vec<Vec<Level>> = factors.iter().map(|_| Vec::new()).collect();
    let mut cells: HashMap<Vec<usize>, Cell> = HashMap::new();
    for Observation {
        members,
        count,
        measure,
    } in rows
    {
        let hit = count * measure;
        let mut key = Vec::with_capacity(members.len());
        for (factor, member) in members.iter().enumerate() {
            let list = &mut levels[factor];
            let position = level_position(
                &mut index[factor],
                list,
                binning.cuts[factor].as_deref(),
                member,
                |key, value| Level {
                    key,
                    value,
                    n: 0.0,
                    hits: 0.0,
                },
            )?;
            list[position].n += count;
            list[position].hits += hit;
            key.push(position);
        }
        let cell = cells.entry(key.clone()).or_insert(Cell {
            levels: key,
            n: 0.0,
            hits: 0.0,
        });
        cell.n += count;
        cell.hits += hit;
    }
    let mut remaps = Vec::with_capacity(levels.len());
    for list in &mut levels {
        let mut order = (0..list.len()).collect::<Vec<_>>();
        order.sort_by(|&a, &b| {
            list[b]
                .n
                .total_cmp(&list[a].n)
                .then_with(|| list[a].key.cmp(&list[b].key))
        });
        let mut remap = vec![0; list.len()];
        for (new, &old) in order.iter().enumerate() {
            remap[old] = new;
        }
        let mut taken = std::mem::take(list)
            .into_iter()
            .map(Some)
            .collect::<Vec<_>>();
        *list = order
            .iter()
            .filter_map(|&old| taken.get_mut(old).and_then(Option::take))
            .collect();
        remaps.push(remap);
    }
    let mut cells = cells.into_values().collect::<Vec<_>>();
    for cell in &mut cells {
        for (level, remap) in cell.levels.iter_mut().zip(&remaps) {
            *level = remap[*level];
        }
    }
    cells.sort_by(|a, b| a.levels.cmp(&b.levels));
    Ok(Problem {
        factors,
        numeric_factors: binning.summary,
        levels,
        cells,
        alpha,
        min_group,
        max_depth,
    })
}

struct Design {
    columns: Vec<Vec<Option<usize>>>,
    other: Vec<usize>,
    reference: Vec<Option<usize>>,
    width: usize,
}

impl Design {
    fn model_level(&self, problem: &Problem, factor: usize, level: usize) -> usize {
        if problem.levels[factor][level].n < problem.min_group {
            self.other[factor]
        } else {
            level
        }
    }

    fn cell_columns(&self, problem: &Problem, cell: &Cell) -> Vec<usize> {
        let mut columns = vec![0];
        for (factor, &level) in cell.levels.iter().enumerate() {
            let model = self.model_level(problem, factor, level);
            if let Some(column) = self.columns[factor][model] {
                columns.push(column);
            }
        }
        columns
    }
}

fn sigmoid(eta: f64) -> f64 {
    (1.0 / (1.0 + (-eta).exp())).clamp(1e-15, 1.0 - 1e-15)
}

fn xlogy(x: f64, y: f64) -> f64 {
    if x <= 0.0 { 0.0 } else { x * (x / y).ln() }
}

fn cell_deviance(n: f64, hits: f64, mu: f64) -> f64 {
    2.0 * (xlogy(hits, n * mu) + xlogy(n - hits, n * (1.0 - mu)))
}

struct Fit {
    beta: Vec<f64>,
    covariance: Option<Mat>,
    aliased: Vec<bool>,
    deviance: f64,
    null_deviance: f64,
    iterations: usize,
    converged: bool,
    observations: f64,
}

fn included_cells(problem: &Problem, design_other: &[usize]) -> (Vec<bool>, Vec<Vec<bool>>) {
    let mut included = vec![true; problem.cells.len()];
    let mut separated: Vec<Vec<bool>> = design_other.iter().map(|&o| vec![false; o + 1]).collect();
    loop {
        let mut totals: Vec<Vec<(f64, f64)>> = design_other
            .iter()
            .map(|&o| vec![(0.0, 0.0); o + 1])
            .collect();
        for (cell, _) in problem
            .cells
            .iter()
            .zip(&included)
            .filter(|(_, keep)| **keep)
        {
            for (factor, &level) in cell.levels.iter().enumerate() {
                let model = if problem.levels[factor][level].n < problem.min_group {
                    design_other[factor]
                } else {
                    level
                };
                totals[factor][model].0 += cell.n;
                totals[factor][model].1 += cell.hits;
            }
        }
        let mut changed = false;
        for (flags, level_totals) in separated.iter_mut().zip(&totals) {
            for (flag, &(n, hits)) in flags.iter_mut().zip(level_totals) {
                if n > 0.0 && (hits == 0.0 || hits == n) && !*flag {
                    *flag = true;
                    changed = true;
                }
            }
        }
        if !changed {
            return (included, separated);
        }
        for (cell, keep) in problem.cells.iter().zip(included.iter_mut()) {
            if cell.levels.iter().enumerate().any(|(factor, &level)| {
                let model = if problem.levels[factor][level].n < problem.min_group {
                    design_other[factor]
                } else {
                    level
                };
                separated[factor][model]
            }) {
                *keep = false;
            }
        }
    }
}

type DesignWithCellMasks = (Design, Vec<bool>, Vec<Vec<bool>>);

fn build_design(problem: &Problem) -> Result<DesignWithCellMasks, &'static str> {
    let other = problem.levels.iter().map(Vec::len).collect::<Vec<_>>();
    let (included, separated) = included_cells(problem, &other);
    let mut present: Vec<Vec<f64>> = other.iter().map(|&o| vec![0.0; o + 1]).collect();
    for (cell, _) in problem
        .cells
        .iter()
        .zip(&included)
        .filter(|(_, keep)| **keep)
    {
        for (factor, &level) in cell.levels.iter().enumerate() {
            let model = if problem.levels[factor][level].n < problem.min_group {
                other[factor]
            } else {
                level
            };
            present[factor][model] += cell.n;
        }
    }
    let mut width = 1;
    let mut columns = Vec::with_capacity(present.len());
    let mut reference = Vec::with_capacity(present.len());
    for counts in &present {
        let chosen = counts
            .iter()
            .enumerate()
            .filter(|(_, n)| **n > 0.0)
            .max_by(|a, b| a.1.total_cmp(b.1).then_with(|| b.0.cmp(&a.0)))
            .map(|(index, _)| index);
        let mut factor_columns = vec![None; counts.len()];
        for ((index, n), slot) in counts.iter().enumerate().zip(&mut factor_columns) {
            if *n > 0.0 && Some(index) != chosen {
                *slot = Some(width);
                width += 1;
            }
        }
        columns.push(factor_columns);
        reference.push(chosen);
    }
    if width > MAX_PARAMETERS {
        return Err("too_many_levels");
    }
    Ok((
        Design {
            columns,
            other,
            reference,
            width,
        },
        included,
        separated,
    ))
}

fn accumulate(
    problem: &Problem,
    design: &Design,
    included: &[bool],
    beta: &[f64],
) -> (Mat, Vec<f64>, f64) {
    let mut information = Mat::zeros(design.width);
    let mut score = vec![0.0; design.width];
    let mut deviance = 0.0;
    for (cell, _) in problem
        .cells
        .iter()
        .zip(included)
        .filter(|(_, keep)| **keep)
    {
        let columns = design.cell_columns(problem, cell);
        let eta = columns.iter().map(|&c| beta[c]).sum::<f64>();
        let mu = sigmoid(eta);
        let weight = cell.n * mu * (1.0 - mu);
        let working = eta + (cell.hits - cell.n * mu) / weight;
        deviance += cell_deviance(cell.n, cell.hits, mu);
        for &a in &columns {
            score[a] += weight * working;
            for &b in &columns {
                information.add(a, b, weight);
            }
        }
    }
    (information, score, deviance)
}

fn fit(problem: &Problem, design: &Design, included: &[bool]) -> Option<Fit> {
    let (observations, hits) = problem
        .cells
        .iter()
        .zip(included)
        .filter(|(_, keep)| **keep)
        .fold((0.0, 0.0), |(n, h), (cell, _)| (n + cell.n, h + cell.hits));
    if observations <= 0.0 || hits <= 0.0 || hits >= observations {
        return None;
    }
    let rate = hits / observations;
    let null_deviance = problem
        .cells
        .iter()
        .zip(included)
        .filter(|(_, keep)| **keep)
        .map(|(cell, _)| cell_deviance(cell.n, cell.hits, rate))
        .sum::<f64>();
    let mut beta = vec![0.0; design.width];
    beta[0] = (rate / (1.0 - rate)).ln();
    let (mut information, mut score, mut deviance) = accumulate(problem, design, included, &beta);
    let mut aliased = vec![false; design.width];
    let mut converged = false;
    let mut iterations = 0;
    while iterations < MAX_ITERATIONS {
        iterations += 1;
        let (factor, dropped) = cholesky(&information);
        aliased = dropped;
        beta = cholesky_solve(&factor, &aliased, &score);
        let (next_information, next_score, next_deviance) =
            accumulate(problem, design, included, &beta);
        let change = (next_deviance - deviance).abs() / (next_deviance.abs() + 0.1);
        information = next_information;
        score = next_score;
        deviance = next_deviance;
        if beta.iter().any(|b| !b.is_finite() || b.abs() > DIVERGENCE) {
            break;
        }
        if change < 1e-13 {
            converged = true;
            break;
        }
    }
    let covariance = if converged {
        let (factor, dropped) = cholesky(&information);
        aliased = dropped;
        Some(cholesky_inverse(&factor, &aliased))
    } else {
        None
    };
    Some(Fit {
        beta,
        covariance,
        aliased,
        deviance,
        null_deviance,
        iterations,
        converged,
        observations,
    })
}

struct Candidate {
    factor: usize,
    level: usize,
    p_value: f64,
    test: &'static str,
    body: Map<String, Value>,
}

fn influencers(
    problem: &Problem,
    design: &Design,
    separated: &[Vec<bool>],
    model: Option<&Fit>,
    totals: (f64, f64),
) -> Vec<Value> {
    let (total, hits) = totals;
    let critical = normal_quantile(1.0 - problem.alpha / 2.0);
    let mut candidates = Vec::new();
    for (factor, levels) in problem.levels.iter().enumerate() {
        for (index, level) in levels.iter().enumerate() {
            let rest_n = total - level.n;
            let rest_hits = hits - level.hits;
            if rest_n <= 0.0 {
                continue;
            }
            let rate = level.hits / level.n;
            let rest_rate = rest_hits / rest_n;
            let mut body = Map::new();
            body.insert("factor".into(), json!(problem.factors[factor]));
            body.insert("member".into(), level.value.clone());
            body.insert("count".into(), json!(level.n));
            body.insert("hits".into(), json!(level.hits));
            body.insert("rate".into(), json!(rate));
            body.insert("rest_rate".into(), json!(rest_rate));
            body.insert(
                "probability_ratio".into(),
                if rest_rate > 0.0 {
                    json!(rate / rest_rate)
                } else {
                    Value::Null
                },
            );
            if level.n < problem.min_group {
                body.insert("status".into(), json!("insufficient_support"));
                candidates.push(Candidate {
                    factor,
                    level: index,
                    p_value: f64::NAN,
                    test: "none",
                    body,
                });
                continue;
            }
            let column = design.columns[factor][index];
            let fitted = model.and_then(|fit| {
                let column = column?;
                let covariance = fit.covariance.as_ref()?;
                if fit.aliased[column] {
                    return None;
                }
                let variance = covariance.get(column, column);
                (variance.is_finite() && variance > 0.0)
                    .then(|| (fit.beta[column], variance.sqrt()))
            });
            let (p_value, test) = if let Some((coefficient, error)) = fitted {
                let z = coefficient / error;
                body.insert("coefficient".into(), json!(coefficient));
                body.insert("std_error".into(), json!(error));
                body.insert("z".into(), json!(z));
                body.insert("odds_ratio".into(), json!(coefficient.exp()));
                body.insert(
                    "ci_low".into(),
                    json!((coefficient - critical * error).exp()),
                );
                body.insert(
                    "ci_high".into(),
                    json!((coefficient + critical * error).exp()),
                );
                body.insert("status".into(), json!("adjusted"));
                (two_sided_normal_p(z), "wald")
            } else {
                let status = if separated[factor][index] {
                    "separated"
                } else if design.reference[factor] == Some(index) {
                    "reference"
                } else if column.is_some_and(|c| model.is_some_and(|fit| fit.aliased[c])) {
                    "aliased"
                } else {
                    "unadjusted"
                };
                body.insert("status".into(), json!(status));
                (
                    two_proportion_p(level.hits, level.n, rest_hits, rest_n),
                    "two_proportion",
                )
            };
            candidates.push(Candidate {
                factor,
                level: index,
                p_value,
                test,
                body,
            });
        }
    }
    let tested = candidates
        .iter()
        .filter(|c| c.p_value.is_finite())
        .map(|c| c.p_value)
        .collect::<Vec<_>>();
    let adjusted = benjamini_hochberg(&tested);
    let mut adjusted = adjusted.into_iter();
    let mut output = Vec::with_capacity(candidates.len());
    for mut candidate in candidates {
        let reference = design.reference[candidate.factor]
            .filter(|&r| r < problem.levels[candidate.factor].len())
            .map_or(Value::Null, |r| {
                problem.levels[candidate.factor][r].value.clone()
            });
        candidate.body.insert("reference".into(), reference);
        candidate.body.insert("test".into(), json!(candidate.test));
        if candidate.p_value.is_finite() {
            let p_adjusted = adjusted.next().unwrap_or(1.0);
            candidate
                .body
                .insert("p_value".into(), json!(candidate.p_value));
            candidate
                .body
                .insert("p_adjusted".into(), json!(p_adjusted));
            candidate
                .body
                .insert("significant".into(), json!(p_adjusted < problem.alpha));
        } else {
            candidate.body.insert("significant".into(), json!(false));
        }
        let level = &problem.levels[candidate.factor][candidate.level];
        candidate.body.insert(
            "direction".into(),
            json!(if level.hits / level.n >= hits / total {
                "increase"
            } else {
                "decrease"
            }),
        );
        output.push(Value::Object(candidate.body));
    }
    output.sort_by(|a, b| {
        let key = |v: &Value| {
            (
                v["significant"].as_bool() == Some(true),
                v["probability_ratio"].as_f64().unwrap_or(0.0),
            )
        };
        let (sa, ra) = key(a);
        let (sb, rb) = key(b);
        sb.cmp(&sa).then_with(|| rb.total_cmp(&ra))
    });
    output
}

struct Node {
    cells: Vec<usize>,
    conditions: Vec<Value>,
}

fn segments(problem: &Problem, totals: (f64, f64)) -> Vec<Value> {
    let (total, hits) = totals;
    let mut leaves = Vec::new();
    let mut stack = vec![(
        Node {
            cells: (0..problem.cells.len()).collect(),
            conditions: Vec::new(),
        },
        0,
    )];
    while let Some((node, depth)) = stack.pop() {
        let (n, h) = node.cells.iter().fold((0.0, 0.0), |(n, h), &i| {
            (n + problem.cells[i].n, h + problem.cells[i].hits)
        });
        let mut best: Option<(f64, usize, usize)> = None;
        let mut tests = 0usize;
        if depth < problem.max_depth && n >= 2.0 * problem.min_group {
            let mut sums: Vec<Vec<(f64, f64)>> = problem
                .levels
                .iter()
                .map(|l| vec![(0.0, 0.0); l.len()])
                .collect();
            for &i in &node.cells {
                let cell = &problem.cells[i];
                for (factor, &level) in cell.levels.iter().enumerate() {
                    sums[factor][level].0 += cell.n;
                    sums[factor][level].1 += cell.hits;
                }
            }
            for (factor, levels) in sums.iter().enumerate() {
                for (level, &(ln, lh)) in levels.iter().enumerate() {
                    if ln < problem.min_group || n - ln < problem.min_group {
                        continue;
                    }
                    tests += 1;
                    let p = chi2_2x2_p(lh, ln, h - lh, n - ln);
                    if best.is_none_or(|(bp, _, _)| p < bp) {
                        best = Some((p, factor, level));
                    }
                }
            }
        }
        match best {
            Some((p, factor, level)) if (p * tests as f64) < problem.alpha => {
                let (inside, outside): (Vec<usize>, Vec<usize>) = node
                    .cells
                    .iter()
                    .partition(|&&i| problem.cells[i].levels[factor] == level);
                let value = problem.levels[factor][level].value.clone();
                let name = &problem.factors[factor];
                let mut eq = node.conditions.clone();
                eq.push(json!({"factor": name, "op": "eq", "value": value}));
                let mut ne = node.conditions;
                ne.push(json!({"factor": name, "op": "ne", "value": value}));
                stack.push((
                    Node {
                        cells: outside,
                        conditions: ne,
                    },
                    depth + 1,
                ));
                stack.push((
                    Node {
                        cells: inside,
                        conditions: eq,
                    },
                    depth + 1,
                ));
            }
            _ => {
                if !node.conditions.is_empty() && n >= problem.min_group && total - n > 0.0 {
                    let p = two_proportion_p(h, n, hits - h, total - n);
                    leaves.push((node.conditions, n, h, p));
                }
            }
        }
    }
    let adjusted = benjamini_hochberg(&leaves.iter().map(|l| l.3).collect::<Vec<_>>());
    let mut output = leaves
        .into_iter()
        .zip(adjusted)
        .map(|((conditions, n, h, p), p_adjusted)| {
            json!({
                "conditions": conditions,
                "count": n,
                "hits": h,
                "rate": h / n,
                "rest_rate": (hits - h) / (total - n),
                "population_share": n / total,
                "p_value": p,
                "p_adjusted": p_adjusted,
                "significant": p_adjusted < problem.alpha,
            })
        })
        .collect::<Vec<_>>();
    output.sort_by(|a, b| {
        b["rate"]
            .as_f64()
            .unwrap_or(0.0)
            .total_cmp(&a["rate"].as_f64().unwrap_or(0.0))
    });
    output
}

pub fn run(input: &Map<String, Value>) -> Result<Value, &'static str> {
    let fields = request_fields(input)?;
    if let Some(direction) = fields.optional("direction") {
        return continuous::run(&fields, direction);
    }
    let problem = parse(&fields)?;
    let totals = problem
        .cells
        .iter()
        .fold((0.0, 0.0), |(n, h), cell| (n + cell.n, h + cell.hits));
    if totals.0 <= 0.0 {
        return Err("no_observations");
    }
    if totals.1 <= 0.0 || totals.1 >= totals.0 {
        return Err("constant_outcome");
    }
    let (design, included, separated) = build_design(&problem)?;
    let model = fit(&problem, &design, &included);
    let model_summary = model.as_ref().map_or(Value::Null, |fit| {
        let parameters = fit.aliased.iter().filter(|a| !**a).count();
        let statistic = (fit.null_deviance - fit.deviance).max(0.0);
        let df = parameters.saturating_sub(1) as f64;
        json!({
            "family": "binomial_logit",
            "converged": fit.converged,
            "iterations": fit.iterations,
            "observations": fit.observations,
            "parameters": parameters,
            "deviance": fit.deviance,
            "null_deviance": fit.null_deviance,
            "lr_statistic": statistic,
            "lr_df": df,
            "lr_p_value": if fit.converged { json!(chi2_sf(statistic, df)) } else { Value::Null },
        })
    });
    let usable = model.as_ref().filter(|fit| fit.converged);
    let constant_factors = problem
        .factors
        .iter()
        .zip(&problem.levels)
        .filter(|(_, levels)| levels.len() == 1)
        .map(|(name, _)| name)
        .collect::<Vec<_>>();
    Ok(json!({
        "total": totals.0,
        "hits": totals.1,
        "base_rate": totals.1 / totals.0,
        "alpha": problem.alpha,
        "min_group": problem.min_group,
        "model": model_summary,
        "numeric_factors": problem.numeric_factors,
        "constant_factors": constant_factors,
        "influencers": influencers(&problem, &design, &separated, usable, totals),
        "segments": segments(&problem, totals),
    }))
}
