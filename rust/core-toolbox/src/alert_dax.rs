use crate::args::{Failure, Outcome, exact_keys, field};
use crate::py::{str_of, truthy};
use serde_json::{Map, Value};

fn rule_value(rule: &Map<String, Value>, key: &str, default: &str) -> Result<String, Failure> {
    match rule.get(key) {
        Some(value) => str_of(value),
        None => Ok(default.to_owned()),
    }
}

pub fn message(args: &Map<String, Value>) -> Outcome {
    exact_keys(
        args,
        &[
            "table_name",
            "check_empty",
            "check_maintenance",
            "check_outdated",
            "date_column",
            "days_tolerance",
            "custom_message",
            "kpi_rules",
        ],
    )?;
    let table_name = str_of(field(args, "table_name")?)?;
    let date_column = field(args, "date_column")?;
    let outdated = truthy(field(args, "check_outdated")?) && truthy(date_column);
    let kpi_rules = field(args, "kpi_rules")?;
    let rules: Vec<&Map<String, Value>> = if truthy(kpi_rules) {
        kpi_rules
            .as_array()
            .ok_or("bad_kpi_rules")?
            .iter()
            .map(|rule| rule.as_object().ok_or(Failure::Reject("bad_kpi_rule")))
            .collect::<Result<_, _>>()?
    } else {
        Vec::new()
    };
    let mut dax = String::from("// Medida generada automáticamente por BI Bridge Studio\n");
    dax.push_str("VAR _ActivarMantenimiento = 0 -- Cambiar a 1 para activar manualmente\n");
    dax.push_str(&format!(
        "VAR _ConteoDatos = COUNTROWS('{table_name}') + 0\n"
    ));
    if outdated {
        let column = str_of(date_column)?;
        dax.push_str(&format!(
            "VAR _UltimaFecha = MAX('{table_name}'[{column}])\n"
        ));
        dax.push_str("VAR _DiasDesactualizado = DATEDIFF(_UltimaFecha, TODAY(), DAY)\n");
    }
    for (index, rule) in rules.iter().enumerate() {
        let expression = rule_value(rule, "expression", "None")?;
        let operator = rule_value(rule, "operator", "<")?;
        let threshold = rule_value(rule, "threshold", "0")?;
        dax.push_str(&format!(
            "VAR _KPIAlerta_{index} = ({expression}) {operator} {threshold}\n"
        ));
    }
    dax.push_str("\n// Criterios de Activación\n");
    let mut conditions: Vec<String> = Vec::new();
    let mut messages: Vec<String> = Vec::new();
    if truthy(field(args, "check_maintenance")?) {
        dax.push_str(
            "VAR _MsgMaint = IF(_ActivarMantenimiento = 1, \"🔧 MODO MANTENIMIENTO ACTIVO\", BLANK())\n",
        );
        conditions.push("_ActivarMantenimiento = 1".to_owned());
        messages.push("_MsgMaint".to_owned());
    }
    if truthy(field(args, "check_empty")?) {
        dax.push_str(
            "VAR _MsgEmpty = IF(_ConteoDatos = 0, \"🚫 LA TABLA NO TIENE DATOS\", BLANK())\n",
        );
        conditions.push("_ConteoDatos = 0".to_owned());
        messages.push("_MsgEmpty".to_owned());
    }
    if outdated {
        let tolerance = str_of(field(args, "days_tolerance")?)?;
        dax.push_str(&format!(
            "VAR _MsgOutdated = IF(_DiasDesactualizado > {tolerance}, \"📅 DATOS DESACTUALIZADOS (\" & _DiasDesactualizado & \" días)\", BLANK())\n"
        ));
        conditions.push(format!("_DiasDesactualizado > {tolerance}"));
        messages.push("_MsgOutdated".to_owned());
    }
    for (index, rule) in rules.iter().enumerate() {
        let fallback = format!("KPI fuera de rango ({})", index + 1);
        let rule_message = rule_value(rule, "message", &fallback)?;
        dax.push_str(&format!(
            "VAR _MsgKPI_{index} = IF(_KPIAlerta_{index}, \"⚠️ {rule_message}\", BLANK())\n"
        ));
        conditions.push(format!("_KPIAlerta_{index}"));
        messages.push(format!("_MsgKPI_{index}"));
    }
    dax.push_str("\nRETURN\n");
    let custom_message = field(args, "custom_message")?;
    if truthy(custom_message) {
        let condition = if conditions.is_empty() {
            "FALSE()".to_owned()
        } else {
            conditions.join(" || ")
        };
        let text = str_of(custom_message)?;
        dax.push_str(&format!("    IF({condition}, \"{text}\", BLANK())\n"));
    } else {
        dax.push_str(&format!(
            "    COMBINEVALUES(\" | \", {})\n",
            messages.join(", ")
        ));
    }
    Ok(Value::String(dax))
}

fn color(args: &Map<String, Value>, active: &str) -> Outcome {
    exact_keys(args, &["table_name", "measure_name_message"])?;
    let measure = str_of(field(args, "measure_name_message")?)?;
    let body = format!(
        "\nVAR _AlertaActiva = NOT(ISBLANK([{measure}]))\nRETURN\n    IF(\n        _AlertaActiva,\n        {active}\n        \"#FFFFFF00\" -- Transparente\n    )\n"
    );
    Ok(Value::String(crate::py::strip(&body).to_owned()))
}

pub fn color_text(args: &Map<String, Value>) -> Outcome {
    color(args, "\"#D64550\", -- Rojo")
}

pub fn color_bg(args: &Map<String, Value>) -> Outcome {
    color(
        args,
        "\"#FFFFFF\", -- Blanco Opaco (tapa el visual de atrás)",
    )
}
