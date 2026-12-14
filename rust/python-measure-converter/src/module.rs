use crate::convert::parameter_pattern;
use crate::model::{Res, Work};
use crate::text::{chars, nfkd_ascii, repr_str, string};
use serde_json::{Value, json};
use std::collections::HashMap;

pub struct Spec {
    pub name: String,
    pub formula: String,
    pub table: String,
}

pub struct Diagnostic {
    pub status: String,
    pub expression: Option<String>,
    pub reason: String,
}

pub struct Rendered {
    pub prefix: Vec<String>,
    pub parameters: Vec<(String, String)>,
    pub suffix: Vec<String>,
    pub manifest: Vec<Value>,
}

const PREFIX: [&str; 9] = [
    "\"\"\"Medidas Python generadas desde Tableau; no editar manualmente.\"\"\"",
    "",
    "from __future__ import annotations",
    "",
    "from typing import Any",
    "",
    "import pandas as pd",
    "from core.python_measure_converter import _tableau_condition, _tableau_if",
    "",
];

pub fn python_identifier(value: &str) -> String {
    let normalized = nfkd_ascii(value);
    let mut replaced = String::with_capacity(normalized.len());
    let mut in_run = false;
    for c in normalized.chars() {
        if c.is_ascii_alphanumeric() || c == '_' {
            replaced.push(c);
            in_run = false;
        } else if !in_run {
            replaced.push('_');
            in_run = true;
        }
    }
    let identifier = replaced.trim_matches('_').to_ascii_lowercase();
    let identifier = if identifier.is_empty() {
        "measure".to_owned()
    } else {
        identifier
    };
    if identifier.starts_with(|c: char| c.is_ascii_digit()) {
        format!("measure_{identifier}")
    } else {
        identifier
    }
}

pub fn render(specs: &[Spec], diagnostics: &[Diagnostic], work: &mut Work) -> Res<Rendered> {
    let mut parameters = Vec::new();
    for spec in specs {
        let formula = chars(&spec.formula);
        if let Some(found) = parameter_pattern().fullmatch(&formula, work)? {
            parameters.push((
                string(found.text(&formula, 2)),
                string(found.text(&formula, 3)),
            ));
        }
    }
    let mut names_seen: HashMap<String, usize> = HashMap::new();
    let mut suffix = vec![String::new()];
    let mut manifest = Vec::with_capacity(specs.len());
    for (position, (spec, diagnostic)) in specs.iter().zip(diagnostics).enumerate() {
        work.tick()?;
        let base_name = python_identifier(&spec.name);
        let seen = names_seen.entry(base_name.clone()).or_insert(0);
        let duplicate_index = *seen;
        *seen += 1;
        let function_name = if duplicate_index == 0 {
            base_name
        } else {
            format!("{base_name}_{}", duplicate_index + 1)
        };
        manifest.push(json!({
            "name": spec.name,
            "table": spec.table,
            "formula": spec.formula,
            "function": function_name,
            "status": diagnostic.status,
            "reason": diagnostic.reason,
        }));
        suffix.push(format!(
            "def {function_name}(df: pd.DataFrame, parameters: dict[str, Any] | None = None) -> Any:"
        ));
        suffix.push(format!(
            "    \"\"\"PY-MEASURE-{:03}: Versión Python de {}.\"\"\"",
            position + 1,
            spec.name
        ));
        suffix.push("    parameters = {**DEFAULT_PARAMETERS, **(parameters or {})}".to_owned());
        match &diagnostic.expression {
            Some(expression) => suffix.push(format!("    return {expression}")),
            None => {
                let message = if diagnostic.reason.is_empty() {
                    "Conversión Python no soportada"
                } else {
                    diagnostic.reason.as_str()
                };
                suffix.push(format!(
                    "    raise NotImplementedError({})",
                    repr_str(message)
                ));
            }
        }
        suffix.push(String::new());
    }
    Ok(Rendered {
        prefix: PREFIX.iter().map(|line| (*line).to_owned()).collect(),
        parameters,
        suffix,
        manifest,
    })
}
