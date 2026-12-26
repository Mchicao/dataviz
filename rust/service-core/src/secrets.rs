pub fn read_secret(name: &str) -> Result<String, String> {
    let direct = non_empty(std::env::var(name).ok());
    let file = non_empty(std::env::var(format!("{name}_FILE")).ok());
    let value = match (direct, file) {
        (Some(value), None) => value,
        (None, Some(path)) => {
            std::fs::read_to_string(path).map_err(|_| format!("{name}_FILE could not be read"))?
        }
        _ => return Err(format!("Set exactly one of {name} or {name}_FILE")),
    };
    let value = value.trim();
    if value.is_empty() {
        return Err(format!("{name} must not be empty"));
    }
    Ok(value.to_owned())
}

fn non_empty(value: Option<String>) -> Option<String> {
    value.filter(|text| !text.is_empty())
}
