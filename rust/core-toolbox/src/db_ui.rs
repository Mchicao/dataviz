use crate::args::{Failure, Outcome, exact_keys, field, text};
use serde_json::{Map, Value, json};

const DRIVERS: [(&str, u16); 4] = [
    ("redshift", 5439),
    ("postgresql", 5432),
    ("sqlserver", 1433),
    ("oracle", 1521),
];
const DEFAULT_DRIVER: &str = "redshift";

fn valid(value: &Value) -> Option<&'static str> {
    let candidate = value.as_str()?;
    DRIVERS
        .iter()
        .find(|(name, _)| *name == candidate)
        .map(|(name, _)| *name)
}

fn resolve(prev: &Value, selected: &Value) -> &'static str {
    valid(selected)
        .or_else(|| valid(prev))
        .unwrap_or(DEFAULT_DRIVER)
}

fn form_fields(driver: &Value) -> Value {
    let resolved = resolve(&Value::Null, driver);
    let port = DRIVERS
        .iter()
        .find(|(name, _)| *name == resolved)
        .map_or(0, |(_, port)| *port);
    let item = |name: &str, label: &str, default_port: u16, secret: bool| json!({"name": name, "label": label, "default_port": default_port, "secret": secret});
    json!([
        item("server", "Servidor", 0, false),
        item("port", "Puerto", port, false),
        item("database", "Base de Datos", 0, false),
        item("username", "Usuario", 0, false),
        item("password", "Contraseña", 0, true),
    ])
}

pub fn run(args: &Map<String, Value>) -> Outcome {
    match text(args, "function")? {
        "resolve_driver_preference" => {
            exact_keys(args, &["function", "prev", "selected"])?;
            Ok(Value::from(resolve(
                field(args, "prev")?,
                field(args, "selected")?,
            )))
        }
        "driver_form_fields" => {
            exact_keys(args, &["function", "driver"])?;
            Ok(form_fields(field(args, "driver")?))
        }
        _ => Err(Failure::Reject("unsupported_function")),
    }
}
