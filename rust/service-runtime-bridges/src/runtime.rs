use std::collections::{HashMap, HashSet};

pub(crate) fn identity(
    entity: &str,
    fields: Vec<(String, Option<String>, bool)>,
    references: &[(String, String)],
) -> bool {
    let fields: HashMap<_, _> = fields
        .into_iter()
        .map(|(name, source, calculated)| (name, (source, calculated)))
        .collect();
    references
        .iter()
        .filter(|(owner, _)| owner.is_empty() || owner == entity)
        .all(|(_, name)| {
            fields.get(name).is_none_or(|(source, calculated)| {
                !calculated
                    && source
                        .as_ref()
                        .is_none_or(|source| source.is_empty() || source == name)
            })
        })
}

pub(crate) fn visual_selections<'a>(
    references: &'a [String],
    columns: Vec<String>,
    parameters: Vec<String>,
    visual_kind: &str,
    row_count: usize,
) -> Vec<(&'static str, &'a str)> {
    let columns: HashSet<_> = columns.into_iter().collect();
    let parameters: HashSet<_> = parameters.into_iter().collect();
    let scalar = row_count == 1 && matches!(visual_kind, "card" | "kpi" | "text_box");
    references
        .iter()
        .map(|reference| match reference.split_once(':') {
            None | Some((_, "")) => ("invalid", ""),
            Some(("parameter", name)) if parameters.contains(name) => ("parameter", name),
            Some(("parameter", name)) => ("missing_parameter", name),
            Some((_, name)) if !columns.contains(name) => ("missing_result", name),
            Some((_, name)) if scalar => ("scalar", name),
            Some((_, name)) => ("column", name),
        })
        .collect()
}

pub(crate) fn job_transition(action: &str) -> Option<(&'static str, &'static str)> {
    Some(match action {
        "claim" => ("queued", "running"),
        "heartbeat" => ("running", "running"),
        "recover" => ("running", "queued"),
        "succeeded" => ("running", "succeeded"),
        "failed" => ("running", "failed"),
        _ => return None,
    })
}

pub(crate) fn http_outcome(status: i64, attempt: i64, max_retries: i64) -> &'static str {
    match status {
        429 | 502 | 503 | 504 if attempt < max_retries => "retry",
        401 => "authentication",
        403 => "authorization",
        404 => "not_found",
        429 => "rate_limited",
        _ => "source_error",
    }
}

pub(crate) fn retry_delay(attempt: i64, seconds: Option<f64>) -> Result<f64, &'static str> {
    if let Some(value) = seconds {
        if !value.is_finite() {
            return Err("invalid_argument");
        }
        return Ok(if value > 0.0 { value } else { 0.0 });
    }
    if attempt > 1023 {
        return Err("overflow");
    }
    if attempt < -1074 {
        return Ok(0.0);
    }
    Ok(2.0_f64.powi(attempt as i32))
}
