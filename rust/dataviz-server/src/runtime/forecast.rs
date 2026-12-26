use super::*;
use chrono::{Datelike, Days, Months, NaiveDate};
use q::{Cell, Dataset, Scalar};
use serde::Deserialize;
use std::time::Instant;

pub struct Forecast;
fn yes() -> bool {
    true
}
fn confidence() -> f64 {
    95.0
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Spec {
    time_field: String,
    value_field: String,
    period: String,
    horizon: usize,
    #[serde(default = "confidence")]
    confidence_level: f64,
    #[serde(default)]
    ignore_last: usize,
    #[serde(default)]
    fill_missing: bool,
    #[serde(default = "yes")]
    seasonal: bool,
    #[serde(default = "yes")]
    prediction_intervals: bool,
}
fn invalid() -> ServiceError {
    st::runtime_materialization("Invalid forecast specification.")
}
fn convergence() -> ServiceError {
    st::runtime_materialization("ETS candidate did not converge")
}
impl Spec {
    fn season(&self) -> ServiceResult<usize> {
        Ok(match self.period.as_str() {
            "day" => 7,
            "week" => 52,
            "month" => 12,
            "quarter" => 4,
            "year" => 1,
            _ => return Err(invalid()),
        })
    }
    fn bucket(&self, date: NaiveDate) -> Option<NaiveDate> {
        match self.period.as_str() {
            "day" => Some(date),
            "week" => date.checked_add_days(Days::new(u64::from(
                (7 - date.weekday().num_days_from_monday()) % 7,
            ))),
            "month" => date.with_day(1),
            "quarter" => NaiveDate::from_ymd_opt(date.year(), date.month0() / 3 * 3 + 1, 1),
            "year" => NaiveDate::from_ymd_opt(date.year(), 1, 1),
            _ => None,
        }
    }
    fn next(&self, date: NaiveDate) -> ServiceResult<NaiveDate> {
        match self.period.as_str() {
            "day" => date.checked_add_days(Days::new(1)),
            "week" => date.checked_add_days(Days::new(7)),
            "month" => date.checked_add_months(Months::new(1)),
            "quarter" => date.checked_add_months(Months::new(3)),
            "year" => date.checked_add_months(Months::new(12)),
            _ => None,
        }
        .ok_or_else(invalid)
    }
    fn series(&self, data: &Dataset, max: usize) -> ServiceResult<Vec<(NaiveDate, f64)>> {
        let index = |field: &str| {
            data.columns.iter().position(|c| c == field).ok_or_else(|| {
                st::runtime_materialization("forecast fields are absent from the query result")
            })
        };
        let x = index(&self.time_field)?;
        let y = index(&self.value_field)?;
        let mut values = BTreeMap::<NaiveDate, (f64, f64)>::new();
        for row in &data.rows {
            let date = row.get(x).ok_or_else(invalid)?.value()?;
            let Some(date) = date
                .as_str()
                .and_then(|s| s.get(..10))
                .and_then(|s| s.parse::<NaiveDate>().ok())
                .and_then(|d| self.bucket(d))
            else {
                continue;
            };
            let numeric = row.get(y).ok_or_else(invalid)?.value()?;
            let Some(v) = numeric
                .as_f64()
                .or_else(|| numeric.as_str()?.trim().parse().ok())
                .filter(|n| n.is_finite())
            else {
                continue;
            };
            let (sum, correction) = values.entry(date).or_default();
            let adjusted = v - *correction;
            let updated = *sum + adjusted;
            *correction = (updated - *sum) - adjusted;
            *sum = updated;
        }
        let mut items = Vec::new();
        for (date, (value, _)) in values {
            if self.fill_missing
                && let Some(&(start, prev)) = items.last()
            {
                let base = items.len();
                let mut day = self.next(start)?;
                while day < date {
                    if items.len() >= max {
                        return Err(too_large());
                    }
                    items.push((day, 0.0));
                    day = self.next(day)?;
                }
                let count = (1 + items.len() - base) as f64;
                for (i, (_, v)) in items[base..].iter_mut().enumerate() {
                    *v = prev + (value - prev) * (i + 1) as f64 / count;
                }
            }
            if items.len() >= max {
                return Err(too_large());
            }
            items.push((date, value));
        }
        if items.is_empty() {
            return Err(st::runtime_materialization(
                "forecast series has no numeric dated observations",
            ));
        }
        items.truncate(items.len().saturating_sub(self.ignore_last));
        if items.len() < 4 {
            return Err(st::runtime_materialization(
                "forecast requires at least four training periods",
            ));
        }
        if items.len().saturating_add(self.horizon) > max {
            return Err(too_large());
        }
        Ok(items)
    }
}
fn too_large() -> ServiceError {
    ServiceError::new(
        "Forecast exceeds the result row budget.",
        413,
        "QUERY_RESULT_TOO_LARGE",
    )
}

struct Fit {
    level: f64,
    trend: f64,
    season: Vec<f64>,
    alpha: f64,
    beta: f64,
    gamma: f64,
    mse: f64,
}
impl Fit {
    fn aic(&self, n: usize) -> f64 {
        let k = if self.season.len() == 1 {
            5
        } else {
            6 + self.season.len()
        };
        n as f64 * self.mse.max(f64::MIN_POSITIVE).ln() + 2.0 * k as f64
    }
    fn forecast(&self, n: usize, step: usize) -> (f64, f64) {
        let h = step as f64;
        let m = self.season.len();
        let k = ((step - 1) / m) as f64;
        let (a, b, g) = (self.alpha, self.beta, self.gamma);
        let variance = 1.0
            + (h - 1.0) * (a * a + a * b * h + b * b * h * (2.0 * h - 1.0) / 6.0)
            + g * k * (2.0 * a + g + b * m as f64 * (k + 1.0));
        let estimate = self.level + h * self.trend + self.season[(n + step - 1) % m];
        (estimate, (variance * self.mse).sqrt())
    }
}

fn evaluate(y: &[f64], params: &[f64]) -> (Fit, Vec<f64>) {
    let (alpha, beta, gamma) = (
        params[0],
        params[0] * params[1],
        (1.0 - params[0]) * params[2],
    );
    let (mut level, mut trend) = (params[3], params[4]);
    let mut season = params[5..].to_vec();
    let m = season.len();
    let mut errors = Vec::with_capacity(y.len());
    let mut sum = 0.0;
    for (i, actual) in y.iter().enumerate() {
        let e = actual - level - trend - season[i % m];
        errors.push(e);
        sum += e * e;
        level += trend + alpha * e;
        trend += beta * e;
        season[i % m] += gamma * e;
    }
    let mut gradient = vec![0.0; params.len()];
    for (i, e) in errors.into_iter().enumerate().rev() {
        let slot = 5 + i % m;
        let (dl, db, ds) = (gradient[3], gradient[4], gradient[slot]);
        let de = e + alpha * dl + beta * db + gamma * ds;
        gradient[0] += e * (dl + params[1] * db - params[2] * ds);
        gradient[1] += e * alpha * db;
        gradient[2] += e * (1.0 - alpha) * ds;
        gradient[3] -= de;
        gradient[4] += dl - de;
        gradient[slot] -= de;
    }
    gradient[5] = 0.0;
    if m == 1 {
        gradient[2] = 0.0
    }
    let mse = sum / y.len() as f64;
    for g in &mut gradient {
        *g *= 2.0 / y.len() as f64
    }
    (
        Fit {
            level,
            trend,
            season,
            alpha,
            beta,
            gamma,
            mse,
        },
        gradient,
    )
}
fn dot(a: &[f64], b: &[f64]) -> f64 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}
fn fit(values: &[f64], m: usize, end: Instant) -> ServiceResult<Fit> {
    let mean = values.iter().sum::<f64>() / values.len() as f64;
    let scale = values.iter().map(|v| (v - mean).abs()).fold(1.0, f64::max);
    let y = values
        .iter()
        .map(|v| (v - mean) / scale)
        .collect::<Vec<_>>();
    let center = (y.len() - 1) as f64 / 2.0;
    let slope = y
        .iter()
        .enumerate()
        .map(|(i, v)| (i as f64 - center) * v)
        .sum::<f64>()
        / ((y.len() as f64).powi(2) - 1.0)
        * 12.0
        / y.len() as f64;
    let mut x = vec![
        0.1,
        0.1,
        if m > 1 { 0.01 } else { 0.0 },
        -(center + 1.0) * slope,
        slope,
    ];
    for i in 0..m {
        x.push(y[i] - y[0] - i as f64 * slope)
    }
    let n = x.len();
    let mut h = vec![vec![0.0; n]; n];
    for (i, row) in h.iter_mut().enumerate() {
        row[i] = 1.0
    }
    let (mut best, mut grad) = evaluate(&y, &x);
    for _ in 0..256 {
        if Instant::now() >= end {
            return Err(ServiceError::new(
                "Query deadline exceeded.",
                504,
                "QUERY_DEADLINE_EXCEEDED",
            ));
        }
        if best.mse < 1e-28 {
            break;
        }
        let mut direction = h.iter().map(|row| -dot(row, &grad)).collect::<Vec<_>>();
        let mut accepted = None;
        for _ in 0..2 {
            let mut step = 1.0;
            for _ in 0..30 {
                let mut trial = x
                    .iter()
                    .zip(&direction)
                    .map(|(a, b)| a + step * b)
                    .collect::<Vec<_>>();
                for p in trial.iter_mut().take(if m == 1 { 2 } else { 3 }) {
                    *p = p.clamp(0.0001, 0.9999)
                }
                let delta = trial.iter().zip(&x).map(|(a, b)| a - b).collect::<Vec<_>>();
                let descent = dot(&grad, &delta);
                if descent < 0.0 {
                    let (state, g) = evaluate(&y, &trial);
                    if state.mse < best.mse + 0.0001 * descent {
                        accepted = Some((trial, state, g, delta));
                        break;
                    }
                }
                step *= 0.5;
            }
            if accepted.is_some() {
                break;
            }
            direction = grad.iter().map(|g| -g).collect();
        }
        let Some((trial, state, g, dx)) = accepted else {
            break;
        };
        let dg = g.iter().zip(&grad).map(|(a, b)| a - b).collect::<Vec<_>>();
        let curvature = dot(&dx, &dg);
        if curvature > 1e-16 {
            let hd = h.iter().map(|row| dot(row, &dg)).collect::<Vec<_>>();
            let factor = 1.0 + dot(&hd, &dg) / curvature;
            for (i, row) in h.iter_mut().enumerate() {
                for (j, v) in row.iter_mut().enumerate() {
                    *v += (factor * dx[i] * dx[j] - hd[i] * dx[j] - hd[j] * dx[i]) / curvature;
                }
            }
        }
        let improvement = best.mse - state.mse;
        (x, best, grad) = (trial, state, g);
        if improvement <= 1e-13 * best.mse {
            break;
        }
    }
    if !best.mse.is_finite() {
        return Err(convergence());
    }
    best.level = best.level * scale + mean;
    best.trend *= scale;
    best.mse *= scale * scale;
    for s in &mut best.season {
        *s *= scale
    }
    Ok(best)
}

fn quantile(confidence: f64) -> f64 {
    let (mut low, mut high) = (0.0, 9.0);
    for _ in 0..50 {
        let x = (low + high) / 2.0;
        let mut term = x;
        let mut sum = x;
        for i in 1..150 {
            term *= x * x / (2 * i + 1) as f64;
            sum += term;
            if term < 1e-17 {
                break;
            }
        }
        let mass = (2.0 / std::f64::consts::PI).sqrt() * (-x * x / 2.0).exp() * sum;
        if mass < confidence / 100.0 {
            low = x
        } else {
            high = x
        }
    }
    (low + high) / 2.0
}

fn forecast(data: Dataset, spec: Spec, limits: q::DuckDBLimits) -> ServiceResult<(Dataset, Value)> {
    if spec.horizon == 0
        || spec.confidence_level <= 0.0
        || spec.confidence_level >= 100.0
        || spec.value_field == spec.time_field
    {
        return Err(invalid());
    }
    let end = Instant::now()
        .checked_add(limits.deadline)
        .ok_or_else(invalid)?;
    let m = spec.season()?;
    let train = spec.series(&data, limits.max_result_rows)?;
    let n = train.len();
    let mut date = train.last().ok_or_else(invalid)?.0;
    let y = train.iter().map(|(_, v)| *v).collect::<Vec<_>>();
    let mut best = fit(&y, 1, end)?;
    if spec.seasonal
        && m > 1
        && n >= 2 * m
        && let Ok(other) = fit(&y, m, end)
        && other.aic(n) < best.aic(n)
    {
        best = other
    }
    let z = quantile(spec.confidence_level);
    let mut rows = Vec::with_capacity(n + spec.horizon);
    let text = |s: String| Cell::Scalar(Scalar::String(s));
    let time = |date: NaiveDate| text(format!("{date}T00:00:00"));
    let number = |v: f64| Cell::Scalar(Scalar::Float(v));
    let null = Cell::Scalar(Scalar::Null);
    for (d, v) in train {
        rows.push(vec![
            time(d),
            number(v),
            text("Actual".into()),
            null.clone(),
            null.clone(),
        ]);
    }
    for step in 1..=spec.horizon {
        date = spec.next(date)?;
        let (mean, std) = best.forecast(n, step);
        if !mean.is_finite() || !std.is_finite() {
            return Err(convergence());
        }
        let bound = |offset: f64| {
            if spec.prediction_intervals {
                number(mean + offset)
            } else {
                null.clone()
            }
        };
        rows.push(vec![
            time(date),
            number(mean),
            text("Estimate".into()),
            bound(-z * std),
            bound(z * std),
        ]);
    }
    let columns = vec![
        spec.time_field,
        spec.value_field,
        "Forecast Indicator".into(),
        "Forecast Lower".into(),
        "Forecast Upper".into(),
    ];
    let result = Dataset {
        name: format!("{}__forecast", data.name),
        columns,
        rows,
        window: None,
    };
    let metadata = json!({"algorithm":"statsmodels.ETSModel","selection":"minimum_aic","model":"additive_error_additive_trend","seasonal_periods":(best.season.len()>1).then_some(m),"training_periods":n,"horizon":spec.horizon,"confidence_level":spec.confidence_level,"fidelity":"approximate","limitations":["Tableau auto-season model selection is proprietary.","DataVIZ selects documented ETS candidates deterministically by AIC."]});
    Ok((result, metadata))
}

#[async_trait]
impl q::ForecastRunner for Forecast {
    async fn execute_forecast(
        &self,
        dataset: &Dataset,
        spec: &Value,
    ) -> ServiceResult<(Dataset, Value)> {
        let data = dataset.clone();
        let spec = from_value(spec.clone())?;
        let limits = q::DuckDBLimits::from_environment()?;
        blocking(move || forecast(data, spec, limits)).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn python_daily_forecast() -> ServiceResult<()> {
        let rows = [1, 2, 3, 5, 5, 6, 7, 9]
            .into_iter()
            .enumerate()
            .map(|(i, y)| json!({"x":format!("2025-01-{:02}",i+1),"y":y}))
            .collect::<Vec<_>>();
        let data = q::decode_dataset(&json!({"columns":["x","y"],"rows":rows}), "d")?;
        let spec = from_value(
            json!({"time_field":"x","value_field":"y","period":"day","horizon":2,"seasonal":false}),
        )?;
        let (result, meta) = forecast(data, spec, Default::default())?;
        assert_eq!(meta["training_periods"], 8);
        assert_eq!(result.rows[8][0].value()?, "2025-01-09T00:00:00");
        assert!(
            (result.rows[8][1].value()?.as_f64().ok_or_else(invalid)? - 9.571428558862284).abs()
                < 0.001
        );
        assert!(
            (result.rows[9][4].value()?.as_f64().ok_or_else(invalid)? - 11.428630056879586).abs()
                < 0.001
        );
        Ok(())
    }
}
