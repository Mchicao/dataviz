use dataviz_service_core::ServiceResult;
use dataviz_service_insight::ZaiSettings;

pub fn settings_from(
    dotenv: &str,
    environment: impl Fn(&str) -> Option<String>,
) -> ServiceResult<ZaiSettings> {
    let value = |name: &str| environment(name).or_else(|| dotenv_value(dotenv, name));
    let base_url = value("ZAI_BASE_URL");
    let api_key = value("ZAI_API_KEY").unwrap_or_default();
    let model = value("ZAI_MODEL");
    let thinking = value("ZAI_REASONING_EFFORT");
    ZaiSettings::from_values(
        base_url.as_deref(),
        &api_key,
        model.as_deref(),
        thinking.as_deref(),
    )
}

fn dotenv_value(source: &str, name: &str) -> Option<String> {
    source.lines().rev().find_map(|line| {
        let line = line.trim_start();
        let line = line.strip_prefix("export ").map_or(line, str::trim_start);
        let (key, value) = line.split_once('=')?;
        (key.trim_end() == name).then(|| plain_value(value.trim()).to_owned())
    })
}

fn plain_value(value: &str) -> &str {
    for quote in ['\'', '"'] {
        if let Some((inner, _)) = value
            .strip_prefix(quote)
            .and_then(|rest| rest.split_once(quote))
        {
            return inner;
        }
    }
    value
        .match_indices('#')
        .find(|(index, _)| value[..*index].ends_with(char::is_whitespace))
        .map_or(value, |(index, _)| value[..index].trim_end())
}
