use std::collections::BTreeSet;

use serde_json::{Map, Value, json};

use crate::input::{Fields, scalar_key};

const MAX_QUESTION: usize = 500;
pub(super) const MAX_MEASURES: usize = 200;
pub(super) const MAX_FIELDS: usize = 500;
const MAX_MEMBERS: usize = 500;
const MAX_SYNONYMS: usize = 16;
const MAX_GROUPS: usize = 2;
const MAX_TOP: f64 = 1000.0;

struct Measure {
    name: String,
    entity: String,
}

struct Field {
    name: String,
    entity: String,
    temporal: bool,
    members: Vec<Value>,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Target {
    Measure(usize),
    Field(usize),
    Member(usize, usize),
    Grain(Grain),
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Grain {
    Year,
    Quarter,
    Month,
}

impl Grain {
    fn name(self) -> &'static str {
        match self {
            Self::Year => "year",
            Self::Quarter => "quarter",
            Self::Month => "month",
        }
    }

    fn parse(text: &str) -> Option<Self> {
        match text {
            "year" => Some(Self::Year),
            "quarter" => Some(Self::Quarter),
            "month" => Some(Self::Month),
            _ => None,
        }
    }
}

struct Phrase {
    tokens: Vec<String>,
    target: Target,
}

#[derive(Clone, PartialEq)]
struct Group {
    field: usize,
    grain: Option<Grain>,
}

#[derive(Clone)]
struct Filter {
    field: usize,
    values: Vec<Value>,
}

#[derive(Clone)]
struct Interpretation {
    measure: usize,
    groups: Vec<Group>,
    filters: Vec<Filter>,
    top: Option<(usize, bool)>,
}

fn fold(character: char) -> char {
    match character {
        'á' | 'à' | 'ä' | 'â' | 'ã' => 'a',
        'é' | 'è' | 'ë' | 'ê' => 'e',
        'í' | 'ì' | 'ï' | 'î' => 'i',
        'ó' | 'ò' | 'ö' | 'ô' | 'õ' => 'o',
        'ú' | 'ù' | 'ü' | 'û' => 'u',
        'ñ' => 'n',
        'ç' => 'c',
        other => other,
    }
}

fn stem(token: String) -> String {
    if token.len() > 3 && token.ends_with('s') && !token.ends_with("ss") {
        token[..token.len() - 1].to_owned()
    } else {
        token
    }
}

fn tokens(text: &str) -> Vec<String> {
    let mut spaced = String::with_capacity(text.len() + 8);
    let mut previous_lower = false;
    for character in text.chars() {
        if character.is_uppercase() && previous_lower {
            spaced.push(' ');
        }
        previous_lower = character.is_lowercase() || character.is_ascii_digit();
        spaced.extend(character.to_lowercase().map(fold));
    }
    spaced
        .split(|c: char| !c.is_alphanumeric())
        .filter(|token| !token.is_empty())
        .map(|token| stem(token.to_owned()))
        .collect()
}

fn names(entry: &Fields<'_>, name: &str) -> Result<Vec<String>, &'static str> {
    let mut all = vec![name.to_owned()];
    if let Some(synonyms) = entry.optional("synonyms") {
        let synonyms = synonyms.as_array().ok_or("invalid_synonyms")?;
        if synonyms.len() > MAX_SYNONYMS {
            return Err("invalid_synonyms");
        }
        for synonym in synonyms {
            let text = synonym.as_str().ok_or("invalid_synonyms")?;
            if text.trim().is_empty() || text.len() > 128 {
                return Err("invalid_synonyms");
            }
            all.push(text.to_owned());
        }
    }
    Ok(all)
}

fn entity(entry: &Fields<'_>) -> Result<String, &'static str> {
    entry.optional("entity").map_or(Ok(String::new()), |value| {
        value.as_str().map(str::to_owned).ok_or("invalid_entity")
    })
}

struct Catalog {
    measures: Vec<Measure>,
    fields: Vec<Field>,
    phrases: Vec<Phrase>,
}

fn catalog(input: &Fields<'_>) -> Result<Catalog, &'static str> {
    let mut phrases = Vec::new();
    let mut add = |text: &str, target: Target| {
        let tokens = tokens(text);
        if !tokens.is_empty() {
            phrases.push(Phrase { tokens, target });
        }
    };
    let raw_measures = input.array("measures")?;
    if raw_measures.is_empty() || raw_measures.len() > MAX_MEASURES {
        return Err("invalid_measures");
    }
    let mut measures = Vec::with_capacity(raw_measures.len());
    for (index, raw) in raw_measures.iter().enumerate() {
        let entry = Fields::new(
            raw.as_object().ok_or("invalid_measure")?,
            &["name", "entity", "synonyms"],
        )?;
        let name = entry.string("name")?;
        for text in names(&entry, name)? {
            add(&text, Target::Measure(index));
        }
        measures.push(Measure {
            name: name.to_owned(),
            entity: entity(&entry)?,
        });
    }
    let raw_fields = input.array("fields")?;
    if raw_fields.len() > MAX_FIELDS {
        return Err("invalid_fields");
    }
    let mut fields = Vec::with_capacity(raw_fields.len());
    for (index, raw) in raw_fields.iter().enumerate() {
        let entry = Fields::new(
            raw.as_object().ok_or("invalid_field")?,
            &["name", "entity", "data_type", "synonyms", "members"],
        )?;
        let name = entry.string("name")?;
        for text in names(&entry, name)? {
            add(&text, Target::Field(index));
        }
        let temporal = matches!(
            entry.optional("data_type").and_then(Value::as_str),
            Some("date" | "datetime")
        );
        let members = entry
            .optional("members")
            .map_or(Ok(Vec::new()), |members| {
                members.as_array().cloned().ok_or("invalid_members")
            })?;
        if members.len() > MAX_MEMBERS || members.iter().any(|m| scalar_key(m).is_none()) {
            return Err("invalid_members");
        }
        for (position, member) in members.iter().enumerate() {
            if let Some(text) = member.as_str() {
                add(text, Target::Member(index, position));
            } else if member.is_number() {
                add(&member.to_string(), Target::Member(index, position));
            }
        }
        fields.push(Field {
            name: name.to_owned(),
            entity: entity(&entry)?,
            temporal,
            members,
        });
    }
    for (words, grain) in [
        (
            &["year", "yearly", "annual", "ano", "anual"][..],
            Grain::Year,
        ),
        (
            &["quarter", "quarterly", "trimestre", "trimestral"][..],
            Grain::Quarter,
        ),
        (
            &["month", "monthly", "mes", "mese", "mensual"][..],
            Grain::Month,
        ),
    ] {
        for word in words {
            add(word, Target::Grain(grain));
        }
    }
    Ok(Catalog {
        measures,
        fields,
        phrases,
    })
}

fn rank(target: Target) -> u8 {
    match target {
        Target::Measure(_) | Target::Field(_) | Target::Grain(_) => 0,
        Target::Member(..) => 1,
    }
}

struct Mention {
    target: Target,
    start: usize,
}

enum Scan {
    Mentions(Vec<Mention>),
    Ambiguous(String, Vec<Target>),
}

fn scan(catalog: &Catalog, words: &[String]) -> Scan {
    let mut mentions = Vec::new();
    let mut start = 0;
    while start < words.len() {
        let rest = &words[start..];
        let mut best_len = 0;
        let mut best: BTreeSet<Target> = BTreeSet::new();
        for phrase in &catalog.phrases {
            let len = phrase.tokens.len();
            if len > rest.len() || rest[..len] != phrase.tokens[..] || len < best_len {
                continue;
            }
            if len > best_len {
                best_len = len;
                best.clear();
            }
            best.insert(phrase.target);
        }
        if best.is_empty() {
            start += 1;
            continue;
        }
        let top = best.iter().map(|t| rank(*t)).min().unwrap_or(0);
        let chosen = best
            .into_iter()
            .filter(|t| rank(*t) == top)
            .collect::<Vec<_>>();
        if chosen.len() > 1 {
            return Scan::Ambiguous(words[start..start + best_len].join(" "), chosen);
        }
        mentions.push(Mention {
            target: chosen[0],
            start,
        });
        start += best_len;
    }
    Scan::Mentions(mentions)
}

fn top_request(words: &[String]) -> Option<(usize, bool)> {
    const HIGH: &[&str] = &[
        "top", "mejore", "primero", "mayore", "highest", "largest", "biggest",
    ];
    const LOW: &[&str] = &["bottom", "peore", "ultimo", "menore", "lowest", "smallest"];
    words.windows(2).find_map(|pair| {
        let count = pair[1]
            .parse::<f64>()
            .ok()
            .filter(|n| *n >= 1.0 && *n <= MAX_TOP && n.fract() == 0.0)?;
        let descending = if HIGH.contains(&pair[0].as_str()) {
            true
        } else if LOW.contains(&pair[0].as_str()) {
            false
        } else {
            return None;
        };
        Some((count as usize, descending))
    })
}

fn is_follow_up(words: &[String]) -> bool {
    matches!(
        words.first().map(String::as_str),
        Some(
            "and"
                | "y"
                | "also"
                | "tambien"
                | "only"
                | "solo"
                | "now"
                | "ahora"
                | "what"
                | "how"
                | "que"
        )
    ) && !matches!(
        words.get(1).map(String::as_str),
        Some("is" | "are" | "es" | "son")
    )
}

fn restore_context(catalog: &Catalog, context: &Value) -> Option<Interpretation> {
    let context = context.as_object()?;
    let find_field = |item: &Value| {
        let entity = item.get("entity").and_then(Value::as_str).unwrap_or("");
        let name = item.get("name").and_then(Value::as_str)?;
        catalog
            .fields
            .iter()
            .position(|f| f.name == name && f.entity == entity)
    };
    let measure = context.get("measure")?;
    let measure_name = measure.get("name").and_then(Value::as_str)?;
    let measure_entity = measure.get("entity").and_then(Value::as_str).unwrap_or("");
    let measure = catalog
        .measures
        .iter()
        .position(|m| m.name == measure_name && m.entity == measure_entity)?;
    let mut groups = Vec::new();
    for item in context.get("group_by")?.as_array()?.iter().take(MAX_GROUPS) {
        let grain = match item.get("grain") {
            None | Some(Value::Null) => None,
            Some(value) => Some(Grain::parse(value.as_str()?)?),
        };
        groups.push(Group {
            field: find_field(item)?,
            grain,
        });
    }
    let raw_filters = context.get("filters")?.as_array()?;
    if raw_filters.len() > catalog.fields.len() {
        return None;
    }
    let mut filters = Vec::with_capacity(raw_filters.len());
    for item in raw_filters {
        let field = find_field(item)?;
        let values = item.get("values")?.as_array()?;
        if values.is_empty()
            || values.len() > MAX_MEMBERS
            || values
                .iter()
                .any(|v| !catalog.fields[field].members.contains(v))
        {
            return None;
        }
        filters.push(Filter {
            field,
            values: values.clone(),
        });
    }
    let top = match context.get("top") {
        None | Some(Value::Null) => None,
        Some(value) => {
            let count = value
                .get("count")?
                .as_u64()
                .filter(|n| (1..=1000).contains(n))?;
            Some((count as usize, value.get("direction")?.as_str()? == "desc"))
        }
    };
    Some(Interpretation {
        measure,
        groups,
        filters,
        top,
    })
}

fn interpretation_json(catalog: &Catalog, value: &Interpretation) -> Value {
    let measure = &catalog.measures[value.measure];
    json!({
        "measure": {"name": measure.name, "entity": measure.entity},
        "group_by": value.groups.iter().map(|g| {
            let field = &catalog.fields[g.field];
            json!({"name": field.name, "entity": field.entity, "grain": g.grain.map(Grain::name)})
        }).collect::<Vec<_>>(),
        "filters": value.filters.iter().map(|f| {
            let field = &catalog.fields[f.field];
            json!({"name": field.name, "entity": field.entity, "values": f.values})
        }).collect::<Vec<_>>(),
        "top": value.top.map(|(count, desc)| json!({"count": count, "direction": if desc { "desc" } else { "asc" }})),
    })
}

fn field_ref(field: &Field) -> Value {
    json!({"kind": "field_ref", "name": field.name, "entity": field.entity})
}

fn query(
    catalog: &Catalog,
    datasource: &str,
    value: &Interpretation,
) -> (Value, Vec<String>, String) {
    let measure = &catalog.measures[value.measure];
    let mut measure_expression = json!({"kind": "measure_ref", "name": measure.name});
    if !measure.entity.is_empty() {
        measure_expression["entity"] = json!(measure.entity);
    }
    let mut select = Vec::new();
    let mut group_by = Vec::new();
    let mut aliases = Vec::new();
    for group in &value.groups {
        let field = &catalog.fields[group.field];
        let (expression, alias) = match group.grain {
            Some(grain) => (
                json!({"kind": "func", "name": grain.name(), "children": [field_ref(field)]}),
                format!("{} ({})", field.name, grain.name()),
            ),
            None => (field_ref(field), field.name.clone()),
        };
        select.push(json!({"alias": alias, "expression": expression}));
        group_by.push(expression);
        aliases.push(alias);
    }
    let measure_alias = if aliases.contains(&measure.name) {
        format!("{} (value)", measure.name)
    } else {
        measure.name.clone()
    };
    select.push(json!({"alias": measure_alias, "expression": measure_expression.clone()}));
    let filters = value
        .filters
        .iter()
        .map(|filter| {
            let expression = field_ref(&catalog.fields[filter.field]);
            let values = filter
                .values
                .iter()
                .filter(|v| !v.is_null())
                .cloned()
                .collect::<Vec<_>>();
            let has_null = values.len() != filter.values.len();
            match (values.len(), has_null) {
                (0, _) => json!({"op": "is_null", "expression": expression, "values": []}),
                (1, false) => json!({"op": "eq", "expression": expression, "values": values}),
                _ if !has_null => json!({"op": "in", "expression": expression, "values": values}),
                _ => json!({"op": "in", "expression": expression, "values": filter.values}),
            }
        })
        .collect::<Vec<_>>();
    let temporal = value
        .groups
        .first()
        .is_some_and(|g| g.grain.is_some() || catalog.fields[g.field].temporal);
    let sort_by = match (value.top, value.groups.first()) {
        (Some((_, desc)), _) => vec![
            json!({"expression": measure_expression, "direction": if desc { "desc" } else { "asc" }}),
        ],
        (None, Some(_)) if temporal => vec![json!({"expression": group_by[0], "direction": "asc"})],
        (None, Some(_)) => vec![json!({"expression": measure_expression, "direction": "desc"})],
        (None, None) => Vec::new(),
    };
    let intent = match value.groups.len() {
        0 => "kpi_card",
        1 if temporal && value.top.is_none() => "line",
        1 => "bar",
        _ => "pivot_matrix",
    };
    (
        json!({
            "from_datasource": datasource,
            "select": select,
            "filters": filters,
            "group_by": group_by,
            "sort_by": sort_by,
            "limit": value.top.map(|(count, _)| count),
        }),
        aliases.into_iter().chain([measure_alias]).collect(),
        intent.to_owned(),
    )
}

fn candidates(catalog: &Catalog, targets: &[Target]) -> Vec<Value> {
    targets
        .iter()
        .map(|target| match *target {
            Target::Measure(i) => json!({"kind": "measure", "name": catalog.measures[i].name, "entity": catalog.measures[i].entity}),
            Target::Field(i) => json!({"kind": "field", "name": catalog.fields[i].name, "entity": catalog.fields[i].entity}),
            Target::Member(i, m) => json!({"kind": "member", "name": catalog.fields[i].name, "entity": catalog.fields[i].entity, "value": catalog.fields[i].members[m]}),
            Target::Grain(g) => json!({"kind": "grain", "name": g.name()}),
        })
        .collect()
}

pub(super) fn valid_question(question: &str, datasource: &str) -> bool {
    !question.trim().is_empty()
        && question.chars().count() <= MAX_QUESTION
        && !datasource.is_empty()
}

pub fn run(input: &Map<String, Value>) -> Result<Value, &'static str> {
    let fields = Fields::new(
        input,
        &[
            "operation",
            "question",
            "datasource",
            "measures",
            "fields",
            "context",
        ],
    )?;
    let question = fields.string("question")?;
    let datasource = fields.string("datasource")?;
    if !valid_question(question, datasource) {
        return Err("invalid_question");
    }
    let catalog = catalog(&fields)?;
    let words = tokens(question);
    let mentions = match scan(&catalog, &words) {
        Scan::Mentions(mentions) => mentions,
        Scan::Ambiguous(term, targets) => {
            return Ok(
                json!({"status": "ambiguous", "term": term, "candidates": candidates(&catalog, &targets)}),
            );
        }
    };
    let context = fields
        .optional("context")
        .and_then(|c| restore_context(&catalog, c));
    let measures = mentions
        .iter()
        .filter_map(|m| match m.target {
            Target::Measure(i) => Some(i),
            _ => None,
        })
        .collect::<BTreeSet<_>>();
    if measures.len() > 1 {
        let targets = measures
            .into_iter()
            .map(Target::Measure)
            .collect::<Vec<_>>();
        return Ok(
            json!({"status": "ambiguous", "term": "measure", "candidates": candidates(&catalog, &targets)}),
        );
    }
    let follow_up = context.is_some() && (measures.is_empty() || is_follow_up(&words));
    let measure = match (measures.first(), &context) {
        (Some(&measure), _) => measure,
        (None, Some(previous)) if follow_up => previous.measure,
        _ => {
            return Ok(json!({
                "status": "unrecognized",
                "suggestions": catalog.measures.iter().take(8).map(|m| m.name.clone()).collect::<Vec<_>>(),
            }));
        }
    };
    let mut groups: Vec<Group> = Vec::new();
    let mut filters: Vec<Filter> = Vec::new();
    let mut grains = Vec::new();
    for mention in &mentions {
        match mention.target {
            Target::Field(field) if !groups.iter().any(|g| g.field == field) => {
                groups.push(Group { field, grain: None });
            }
            Target::Member(field, member) => {
                let value = catalog.fields[field].members[member].clone();
                match filters.iter_mut().find(|f| f.field == field) {
                    Some(filter) if !filter.values.contains(&value) => filter.values.push(value),
                    Some(_) => {}
                    None => filters.push(Filter {
                        field,
                        values: vec![value],
                    }),
                }
            }
            Target::Grain(grain) => grains.push((grain, mention.start)),
            _ => {}
        }
    }
    for (grain, _) in grains {
        if let Some(group) = groups
            .iter_mut()
            .find(|g| catalog.fields[g.field].temporal && g.grain.is_none())
        {
            group.grain = Some(grain);
            continue;
        }
        let temporal = catalog
            .fields
            .iter()
            .enumerate()
            .filter(|(_, f)| f.temporal)
            .map(|(i, _)| Target::Field(i))
            .collect::<Vec<_>>();
        match temporal.as_slice() {
            [Target::Field(field)] => groups.push(Group {
                field: *field,
                grain: Some(grain),
            }),
            [] => {
                return Ok(
                    json!({"status": "unrecognized", "reason": "no_temporal_field", "suggestions": []}),
                );
            }
            _ => {
                return Ok(
                    json!({"status": "ambiguous", "term": grain.name(), "candidates": candidates(&catalog, &temporal)}),
                );
            }
        }
    }
    groups.retain(|g| g.grain.is_some() || !filters.iter().any(|f| f.field == g.field));
    if groups.len() > MAX_GROUPS {
        return Ok(
            json!({"status": "unrecognized", "reason": "too_many_groups", "suggestions": []}),
        );
    }
    let top = top_request(&words);
    let interpretation = match context.filter(|_| follow_up) {
        Some(mut previous) => {
            previous.measure = measure;
            if !groups.is_empty() {
                previous.groups = groups;
            }
            for filter in filters {
                previous.filters.retain(|f| f.field != filter.field);
                previous.filters.push(filter);
            }
            previous.groups.retain(|g| {
                g.grain.is_some() || !previous.filters.iter().any(|f| f.field == g.field)
            });
            if top.is_some() {
                previous.top = top;
            }
            if previous.groups.is_empty() {
                previous.top = None;
            }
            previous
        }
        None => Interpretation {
            measure,
            top: top.filter(|_| !groups.is_empty()),
            groups,
            filters,
        },
    };
    let (query, aliases, intent) = query(&catalog, datasource, &interpretation);
    Ok(json!({
        "status": "answered",
        "follow_up": follow_up,
        "interpretation": interpretation_json(&catalog, &interpretation),
        "query": query,
        "aliases": aliases,
        "intent": intent,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ask(question: &str, context: Value) -> Value {
        let input = json!({
            "operation": "ask", "question": question, "datasource": "orders", "context": context,
            "measures": [{"name": "Total Sales", "entity": "Orders", "synonyms": ["revenue", "ventas"]}, {"name": "Profit"}],
            "fields": [
                {"name": "Region", "entity": "Orders", "data_type": "string", "members": ["West", "East"], "synonyms": ["zona"]},
                {"name": "Segment", "entity": "Orders", "data_type": "string", "members": ["Consumer", "Corporate"]},
                {"name": "Order Date", "entity": "Orders", "data_type": "date"},
            ],
        });
        run(input.as_object().unwrap()).unwrap()
    }

    #[test]
    fn resolves_synonyms_filters_top_and_chart() {
        let answer = ask("Top 3 ventas por zona in Consumer", Value::Null);
        assert_eq!(answer["status"], "answered");
        assert_eq!(answer["intent"], "bar");
        assert_eq!(answer["query"]["limit"], 3);
        assert_eq!(answer["query"]["group_by"][0]["name"], "Region");
        assert_eq!(answer["query"]["filters"][0]["values"][0], "Consumer");
        assert_eq!(answer["query"]["sort_by"][0]["direction"], "desc");
    }

    #[test]
    fn follows_up_with_context_and_time_grain() {
        let first = ask("revenue by region", Value::Null);
        let next = ask("and only West by month", first["interpretation"].clone());
        assert_eq!(next["follow_up"], true);
        assert_eq!(next["intent"], "line");
        assert_eq!(next["query"]["group_by"][0]["kind"], "func");
        assert_eq!(next["query"]["group_by"][0]["name"], "month");
        assert_eq!(next["query"]["filters"][0]["values"][0], "West");
        assert_eq!(next["interpretation"]["measure"]["name"], "Total Sales");
    }

    #[test]
    fn a_follow_up_keeps_every_filter() {
        let ask = |question: &str, context: &Value| {
            let fields = (0..17)
                .map(|i| json!({"name": format!("F{i}"), "members": [format!("v{i}"), format!("w{i}")]}))
                .collect::<Vec<_>>();
            let input = json!({
                "operation": "ask", "question": question, "datasource": "orders", "context": context,
                "measures": [{"name": "Sales"}, {"name": "Profit"}], "fields": fields,
            });
            run(input.as_object().unwrap()).unwrap()
        };
        let members = (0..17).map(|i| format!("v{i}")).collect::<Vec<_>>();
        let first = ask(&format!("sales {}", members.join(" ")), &Value::Null);
        let next = ask("and profit", &first["interpretation"]);
        assert_eq!(next["follow_up"], true);
        assert_eq!(next["interpretation"]["measure"]["name"], "Profit");
        assert_eq!(next["query"]["filters"].as_array().unwrap().len(), 17);
        assert_eq!(next["query"]["filters"], first["query"]["filters"]);
        let changed = ask("only w16", &next["interpretation"]);
        assert_eq!(changed["query"]["filters"].as_array().unwrap().len(), 17);
        assert_eq!(changed["query"]["filters"][16]["values"], json!(["w16"]));
    }

    #[test]
    fn reports_ambiguity_and_unknown_questions() {
        assert_eq!(
            ask("profit and revenue", Value::Null)["status"],
            "ambiguous"
        );
        assert_eq!(
            ask("weather tomorrow", Value::Null)["status"],
            "unrecognized"
        );
        assert_eq!(ask("Profit", Value::Null)["intent"], "kpi_card");
    }
}
