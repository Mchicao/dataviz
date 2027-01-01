mod aggregations;
mod compiler;
mod inline_values;
mod stacking;
pub use aggregations::add_role_aggregations;
pub use compiler::{SHARED_FORMAT_KINDS, analysis_plan, needs_operands, role_formats, role_labels};
pub use inline_values::{
    MAX_INLINE_VALUES, RankedValue, check_inline_values, inline_reference, inline_roles,
    ranked_values,
};
pub use stacking::{Layer, stacking};

use serde::de::{MapAccess, Visitor};
use serde::{Deserialize, Deserializer};
use serde_json::{Map, Value, json, value::RawValue};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fmt;
use std::io::{self, Write};

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
pub const MAX_BYTES: usize = 64 * 1024 * 1024;
const MAX_OUTPUT_ESTIMATE: usize = 4 * 1024 * 1024 * 1024;
pub const MAX_NODES: usize = 4_000_000;
pub const MAX_DEPTH: usize = 120;
pub const MAX_STRING: usize = 262_144;

#[derive(Debug, PartialEq)]
pub enum RankedBy<'a> {
    Measure(&'a str, &'a str),
    Aggregate(&'static str, &'a str),
}

pub fn ranks_by_aggregate(function: &str) -> bool {
    matches!(function, "sum" | "avg" | "count" | "count_distinct")
}

pub fn ranking_args<'a>(scope: &str, values: &'a [Value]) -> Option<(u64, RankedBy<'a>)> {
    let [count, metric] = values else { return None };
    let n = count.as_u64()?;
    let metric = metric.as_str()?;
    let ranked = match aggregate_filter(metric) {
        Some((function, field)) if ranks_by_aggregate(function) => {
            RankedBy::Aggregate(function, field)
        }
        _ => {
            let (owner, name) = metric.strip_prefix("measure:")?.split_once('.')?;
            RankedBy::Measure(owner, name)
        }
    };
    (scope == "visual" && (1..=10000).contains(&n)).then_some((n, ranked))
}

pub const AGGREGATE_FILTER: &str = "aggregate:";

pub fn aggregate_filter(target: &str) -> Option<(&'static str, &str)> {
    let (function, field) = target.strip_prefix(AGGREGATE_FILTER)?.split_once(':')?;
    ["sum", "avg", "count_distinct", "min", "max", "count"]
        .into_iter()
        .find(|name| *name == function)
        .map(|name| (name, field))
}

pub fn compares_measures(operator: &str, values: &[Value]) -> bool {
    match values {
        [] => operator == "is_not_null",
        [value] => {
            value.is_number() && matches!(operator, "eq" | "ne" | "gt" | "gte" | "lt" | "lte")
        }
        _ => false,
    }
}

pub fn chooses_table_values(measure: &Value, operator: &str, values: &[Value]) -> bool {
    measure["kind"] == "window"
        && measure["op"]
            .as_str()
            .is_some_and(|op| op.starts_with("along:"))
        && matches!(operator, "eq" | "ne" | "in" | "not_in")
        && !values.is_empty()
        && values
            .iter()
            .all(|value| value.is_number() || value.is_boolean() || value.is_string())
}

const DATE_PARTS: [&str; 6] = ["year", "quarter", "month", "week", "weekday", "day"];

pub fn is_date_part(expression: &Value) -> bool {
    let name = expression["name"].as_str().unwrap_or("").to_lowercase();
    match expression["kind"].as_str() {
        Some("func") => DATE_PARTS.contains(&name.as_str()),
        Some("field_ref") => {
            name.ends_with("year")
                || name
                    .strip_suffix(')')
                    .and_then(|name| name.rsplit_once('('))
                    .is_some_and(|(_, part)| DATE_PARTS.contains(&part))
        }
        _ => false,
    }
}

pub fn ranking_predicate(count: u64, column: Value, measure: Value) -> Value {
    json!({"op":"lte","values":[count],"expression":{"kind":"modify","name":"rank_desc","entity":"",
           "value":null,"data_type":"unknown","op":"","distinct":false,"children":[column,measure]}})
}

struct Pairs<'a>(Vec<(String, &'a RawValue)>);

impl<'de> Deserialize<'de> for Pairs<'de> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct ObjectVisitor;
        impl<'de> Visitor<'de> for ObjectVisitor {
            type Value = Pairs<'de>;
            fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
                formatter.write_str("bounded JSON object")
            }
            fn visit_map<A: MapAccess<'de>>(
                self,
                mut access: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                let mut pairs = Vec::new();
                let mut keys = HashSet::new();
                while let Some((key, value)) = access.next_entry::<String, &RawValue>()? {
                    if pairs.len() >= MAX_NODES
                        || key.len() > MAX_STRING
                        || !keys.insert(key.clone())
                    {
                        return Err(serde::de::Error::custom("invalid object"));
                    }
                    pairs.push((key, value));
                }
                Ok(Pairs(pairs))
            }
        }
        deserializer.deserialize_map(ObjectVisitor)
    }
}

pub fn preflight(input: &[u8]) -> Result<()> {
    if input.is_empty() || input.len() > MAX_BYTES {
        return Err("byte bound".into());
    }
    let mut quoted = false;
    let mut escaped = false;
    let mut depth = 0_usize;
    let mut nodes = 1_usize;
    for byte in input {
        if quoted {
            if escaped {
                escaped = false;
            } else if *byte == b'\\' {
                escaped = true;
            } else if *byte == b'"' {
                quoted = false;
            }
        } else {
            match byte {
                b'"' => quoted = true,
                b'{' | b'[' => {
                    depth += 1;
                    nodes += 1;
                }
                b'}' | b']' => {
                    depth = depth.checked_sub(1).ok_or("invalid nesting")?;
                }
                b',' | b':' => nodes += 1,
                _ => {}
            }
            if depth > MAX_DEPTH || nodes > MAX_NODES {
                return Err("structural bound".into());
            }
        }
    }
    if quoted || depth != 0 {
        return Err("invalid JSON".into());
    }
    Ok(())
}

fn strict(raw: &RawValue, depth: usize, nodes: &mut usize) -> Result<Value> {
    *nodes += 1;
    if depth > MAX_DEPTH || *nodes > MAX_NODES {
        return Err("structural bound".into());
    }
    match raw.get().as_bytes().first() {
        Some(b'{') => {
            let pairs: Pairs<'_> = serde_json::from_str(raw.get())?;
            let mut result = Map::new();
            for (key, value) in pairs.0 {
                result.insert(key, strict(value, depth + 1, nodes)?);
            }
            Ok(Value::Object(result))
        }
        Some(b'[') => {
            let values: Vec<&RawValue> = serde_json::from_str(raw.get())?;
            let mut result = Vec::new();
            for value in values {
                result.push(strict(value, depth + 1, nodes)?);
            }
            Ok(Value::Array(result))
        }
        _ => {
            let value: Value = serde_json::from_str(raw.get())?;
            match &value {
                Value::String(text) if text.len() > MAX_STRING => return Err("string bound".into()),
                Value::Number(number) if number.to_string().len() > 1024 => {
                    return Err("number bound".into());
                }
                Value::Number(number)
                    if !number.is_i64()
                        && !number.is_u64()
                        && number.to_string().contains(['.', 'e', 'E'])
                        && !number.as_f64().is_some_and(f64::is_finite) =>
                {
                    return Err("nonfinite".into());
                }
                _ => {}
            }
            Ok(value)
        }
    }
}

pub fn parse(input: &[u8]) -> Result<Value> {
    preflight(input)?;
    let raw: &RawValue = serde_json::from_slice(input)?;
    strict(raw, 0, &mut 0)
}

fn keys<'a>(
    value: &'a Value,
    required: &[&str],
    optional: &[&str],
) -> Result<&'a Map<String, Value>> {
    let object = value.as_object().ok_or("object required")?;
    if required.iter().any(|key| !object.contains_key(*key))
        || object
            .keys()
            .any(|key| !required.contains(&key.as_str()) && !optional.contains(&key.as_str()))
    {
        return Err("closed shape".into());
    }
    Ok(object)
}

fn items<'a>(value: &'a Value, key: &str, cap: usize) -> Result<&'a [Value]> {
    let values = value[key].as_array().ok_or("array required")?;
    if values.len() > cap {
        return Err("collection bound".into());
    }
    Ok(values)
}

fn text(value: &Value, key: &str) -> Result<()> {
    value[key]
        .as_str()
        .ok_or("string required")
        .map(|_| ())
        .map_err(Into::into)
}

pub fn validate_display(visual: &Value) -> Result<()> {
    let props = &visual["properties"];
    if let Some(style) = props.get("map_style")
        && (visual["intent"] != "map" || style != "density")
    {
        return Err("invalid map style".into());
    }
    if visual["intent"] == "shape" && visual["bindings"].as_array().is_some_and(|v| !v.is_empty()) {
        return Err("shape cannot have bindings".into());
    }
    let Some(shape) = props.get("shape") else {
        return Ok(());
    };
    keys(
        shape,
        &["form"],
        &[
            "fill",
            "stroke",
            "fill_opacity",
            "stroke_width",
            "rotation",
            "text",
        ],
    )?;
    if visual["intent"] != "shape"
        || !matches!(
            shape["form"].as_str(),
            Some(
                "rectangle"
                    | "rounded_rectangle"
                    | "ellipse"
                    | "triangle"
                    | "line"
                    | "arrow"
                    | "pentagon"
                    | "hexagon"
                    | "chevron"
                    | "star"
                    | "heart"
                    | "speech_bubble"
            )
        )
    {
        return Err("invalid shape form".into());
    }
    for key in ["fill", "stroke"] {
        if let Some(color) = shape.get(key)
            && !is_hex_color(color)
        {
            return Err("invalid shape color".into());
        }
    }
    for (key, lo, hi) in [
        ("fill_opacity", 0., 1.),
        ("stroke_width", 0., 1024.),
        ("rotation", -360., 360.),
    ] {
        if let Some(n) = shape.get(key)
            && !n.as_f64().is_some_and(|v| (lo..=hi).contains(&v))
        {
            return Err("invalid shape number".into());
        }
    }
    if let Some(text) = shape.get("text")
        && !text.as_str().is_some_and(|s| s.chars().count() <= 4096)
    {
        return Err("invalid shape text".into());
    }
    Ok(())
}

fn image_reference(value: &Value) -> Result<()> {
    keys(value, &["alt", "fit"], &["sha256", "content_type", "href"])?;
    if !value["alt"]
        .as_str()
        .is_some_and(|s| s.chars().count() <= 512)
        || !matches!(
            value["fit"].as_str(),
            Some("contain" | "cover" | "fill" | "none")
        )
    {
        return Err("invalid image presentation".into());
    }
    if let Some(link) = value.get("href")
        && !link.as_str().is_some_and(|url| {
            url.len() <= 2048 && (url.starts_with("https://") || url.starts_with("http://"))
        })
    {
        return Err("invalid image hyperlink".into());
    }
    if value.get("sha256").is_some() || value.get("content_type").is_some() {
        let digest = value["sha256"].as_str().ok_or("missing image digest")?;
        if digest.len() != 64
            || !digest
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
            || !matches!(
                value["content_type"].as_str(),
                Some("image/png" | "image/jpeg" | "image/gif" | "image/webp" | "image/svg+xml")
            )
        {
            return Err("invalid image reference".into());
        }
    }
    Ok(())
}

fn boolean(value: &Value, key: &str) -> Result<()> {
    value[key]
        .as_bool()
        .ok_or("boolean required")
        .map(|_| ())
        .map_err(Into::into)
}

fn expression(value: &Value, depth: usize) -> Result<()> {
    if depth > 52 {
        return Err("expression depth".into());
    }
    keys(
        value,
        &[
            "kind",
            "name",
            "entity",
            "value",
            "data_type",
            "op",
            "distinct",
            "children",
        ],
        &[],
    )?;
    for key in ["kind", "name", "entity", "data_type", "op"] {
        text(value, key)?;
    }
    boolean(value, "distinct")?;
    if ![
        "literal",
        "field_ref",
        "parameter_ref",
        "measure_ref",
        "principal",
        "unary",
        "binary",
        "func",
        "agg",
        "modify",
        "conditional",
        "lod",
        "window",
        "lookup_map",
        "set_membership",
        "opaque",
    ]
    .contains(&value["kind"].as_str().ok_or("kind")?)
    {
        return Err("expression kind".into());
    }
    for child in items(value, "children", 1024)? {
        expression(child, depth + 1)?;
    }
    Ok(())
}

pub fn filter_reach<'a>(
    entities: impl Iterator<Item = &'a str>,
    active_relationships: impl Iterator<Item = [&'a str; 4]>,
) -> BTreeMap<&'a str, BTreeSet<&'a str>> {
    let mut filtered_by: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for [from, to, cardinality, cross_filter] in active_relationships {
        filtered_by.entry(from).or_default().insert(to);
        if cross_filter != "single" || !matches!(cardinality, "many_to_one" | "many_to_many") {
            filtered_by.entry(to).or_default().insert(from);
        }
    }
    entities
        .map(|entity| {
            let mut reached = BTreeSet::new();
            let mut pending = vec![entity];
            while let Some(next) = pending.pop() {
                for source in filtered_by.get(next).into_iter().flatten() {
                    if *source != entity && reached.insert(*source) {
                        pending.push(source);
                    }
                }
            }
            (entity, reached)
        })
        .collect()
}

const MAX_LOOKUP_DEPTH: usize = 4;
const MAX_SPREAD_DEPTH: usize = 8;
const MAX_PATH_STEPS: usize = 20_000;

struct FilterStep<'a> {
    table: &'a str,
    one_row: bool,
}

#[derive(Clone, Copy)]
struct Reached {
    paths: usize,
    one_row: bool,
    near: bool,
}

struct FilterPaths<'a, 'g> {
    steps: &'g BTreeMap<&'a str, Vec<FilterStep<'a>>>,
    links: &'g BTreeMap<[&'a str; 2], usize>,
    trail: Vec<&'a str>,
    found: BTreeMap<&'a str, Reached>,
    budget: usize,
}

impl FilterPaths<'_, '_> {
    fn follow(&mut self, one_row: bool, near: bool) -> Option<()> {
        let table = *self.trail.last()?;
        for step in self.steps.get(table).into_iter().flatten() {
            self.budget = self.budget.checked_sub(1)?;
            if self.trail.contains(&step.table) {
                continue;
            }
            let near = near
                && self.trail.len() <= MAX_SPREAD_DEPTH
                && self.links.get(&pair(table, step.table)) == Some(&1);
            let one_row = one_row && near && step.one_row && self.trail.len() <= MAX_LOOKUP_DEPTH;
            let reached = self.found.entry(step.table).or_insert(Reached {
                paths: 0,
                one_row,
                near,
            });
            reached.paths += 1;
            reached.one_row &= one_row;
            reached.near &= near;
            self.trail.push(step.table);
            self.follow(one_row, near)?;
            self.trail.pop();
        }
        Some(())
    }
}

fn pair<'a>(left: &'a str, right: &'a str) -> [&'a str; 2] {
    [left.min(right), left.max(right)]
}

pub fn related_lookups<'a>(
    lookups: &Value,
    active_relationships: impl Iterator<Item = [&'a str; 4]>,
) -> Option<Value> {
    lookups_over(lookups, active_relationships, |found| found.one_row)
}

pub fn spread_lookups<'a>(
    lookups: &Value,
    active_relationships: impl Iterator<Item = [&'a str; 4]>,
) -> Option<Value> {
    lookups_over(lookups, active_relationships, |found| {
        found.near && !found.one_row
    })
}

fn lookups_over<'a>(
    lookups: &Value,
    active_relationships: impl Iterator<Item = [&'a str; 4]>,
    accepted: impl Fn(Reached) -> bool,
) -> Option<Value> {
    let mut steps: BTreeMap<&str, Vec<FilterStep>> = BTreeMap::new();
    let mut links: BTreeMap<[&str; 2], usize> = BTreeMap::new();
    for [from, to, cardinality, cross_filter] in active_relationships {
        *links.entry(pair(from, to)).or_default() += 1;
        steps.entry(from).or_default().push(FilterStep {
            table: to,
            one_row: matches!(cardinality, "many_to_one" | "one_to_one"),
        });
        if cross_filter != "single" || cardinality != "many_to_one" {
            steps.entry(to).or_default().push(FilterStep {
                table: from,
                one_row: matches!(cardinality, "one_to_one" | "one_to_many"),
            });
        }
    }
    let mut related = Map::new();
    for table in steps.keys() {
        let mut paths = FilterPaths {
            steps: &steps,
            links: &links,
            trail: vec![*table],
            found: BTreeMap::new(),
            budget: MAX_PATH_STEPS,
        };
        if paths.follow(true, true).is_none() {
            continue;
        }
        let added: Vec<&str> = paths
            .found
            .into_iter()
            .filter(|(name, found)| {
                found.paths == 1 && accepted(*found) && !looks_up(lookups, table, name)
            })
            .map(|(name, _)| name)
            .collect();
        if !added.is_empty() {
            related.insert((*table).to_owned(), json!(added));
        }
    }
    (!related.is_empty()).then_some(Value::Object(related))
}

pub fn bridged_lookups<'a>(active_relationships: impl Iterator<Item = &'a Value>) -> Option<Value> {
    let mut links: BTreeMap<[&str; 2], usize> = BTreeMap::new();
    let mut linked: BTreeMap<&str, Vec<(&str, bool)>> = BTreeMap::new();
    for relationship in active_relationships {
        let [from, to] =
            ["from_entity", "to_entity"].map(|key| relationship[key].as_str().unwrap_or_default());
        *links.entry(pair(from, to)).or_default() += 1;
        let one_key = ["from_fields", "to_fields"].into_iter().all(|key| {
            relationship[key]
                .as_array()
                .is_some_and(|names| names.len() == 1)
        });
        if one_key
            && relationship["cardinality"] == "many_to_one"
            && relationship["join_key_mode"] != "date_part"
        {
            linked
                .entry(to)
                .or_default()
                .push((from, relationship["cross_filter"] == "both"));
        }
    }
    let mut found: BTreeMap<&str, BTreeMap<&str, usize>> = BTreeMap::new();
    for (bridge, tables) in linked {
        let once: Vec<(&str, bool)> = tables
            .into_iter()
            .filter(|(table, _)| links.get(&pair(table, bridge)) == Some(&1))
            .collect();
        for (fact, _) in &once {
            for (entity, _) in once.iter().filter(|(name, both)| *both && name != fact) {
                *found.entry(*fact).or_default().entry(*entity).or_default() += 1;
            }
        }
    }
    let bridged: Map<String, Value> = found
        .into_iter()
        .filter_map(|(fact, entities)| {
            let names: Vec<&str> = entities
                .into_iter()
                .filter(|(_, bridges)| *bridges == 1)
                .map(|(name, _)| name)
                .collect();
            (!names.is_empty()).then(|| (fact.to_owned(), json!(names)))
        })
        .collect();
    (!bridged.is_empty()).then_some(Value::Object(bridged))
}

fn looks_up(lookups: &Value, fact: &str, entity: &str) -> bool {
    lookups[fact]
        .as_array()
        .is_some_and(|names| names.iter().any(|name| name == entity))
}

pub fn query_sources(query: &Value) -> Vec<String> {
    let listed = query["facts"].as_array();
    listed
        .into_iter()
        .flatten()
        .chain(listed.is_none().then_some(&query["from_datasource"]))
        .map(|name| name.as_str().unwrap_or_default().to_owned())
        .collect()
}

pub fn filters_sources(
    reach: &BTreeMap<&str, BTreeSet<&str>>,
    from: &[String],
    to: &[String],
) -> bool {
    to.iter().any(|target| {
        from.iter().any(|source| {
            source == target
                || reach
                    .get(target.as_str())
                    .is_none_or(|tables| tables.contains(source.as_str()))
        })
    })
}

pub struct FilterScope {
    sources: BTreeSet<String>,
    filtered_by: Option<BTreeSet<String>>,
}

impl FilterScope {
    pub fn for_visual(sources: &BTreeSet<String>, filter_reach: &Value) -> Self {
        let mut filtered_by = sources.clone();
        for source in sources {
            let Some(reach) = filter_reach[source.as_str()].as_array() else {
                return Self {
                    sources: sources.clone(),
                    filtered_by: None,
                };
            };
            filtered_by.extend(reach.iter().filter_map(Value::as_str).map(str::to_owned));
        }
        Self {
            sources: sources.clone(),
            filtered_by: (!sources.is_empty()).then_some(filtered_by),
        }
    }

    pub fn ranks_hidden(&self, function: &str, entity: &str) -> bool {
        function == "sum" && self.sources.contains(entity)
    }

    pub fn excludes_field(&self, entity: &str) -> bool {
        self.filtered_by
            .as_ref()
            .is_some_and(|tables| !tables.contains(entity))
    }
}

pub fn visual_source<'a>(
    sources: &'a BTreeSet<String>,
    all_aggregated: bool,
    native_type: &str,
    lookups: &Value,
) -> Option<&'a str> {
    if native_type == "multiRowCard" && all_aggregated {
        let mut facts = sources.iter().filter(|s| lookups.get(s.as_str()).is_some());
        if let Some(fact) = facts.next()
            && facts.next().is_none()
        {
            return Some(fact);
        }
    }
    query_source(sources, lookups)
}

pub fn query_source<'a>(sources: &'a BTreeSet<String>, lookups: &Value) -> Option<&'a str> {
    if sources.len() == 1 {
        return sources.first().map(String::as_str);
    }
    let mut candidates = sources.iter().filter(|fact| {
        let Some(fields) = lookups.get(fact.as_str()).and_then(Value::as_array) else {
            return false;
        };
        let dimensions: HashSet<_> = fields.iter().filter_map(Value::as_str).collect();
        sources
            .iter()
            .all(|s| s == *fact || dimensions.contains(s.as_str()))
    });
    let fact = candidates.next()?;
    candidates.next().is_none().then_some(fact.as_str())
}

pub const MAX_FACTS: usize = 8;

pub fn disconnected(
    groups: &BTreeSet<String>,
    used: &BTreeSet<String>,
    filter_reach: &Value,
) -> BTreeSet<String> {
    let stands_alone = |table: &String| {
        filter_reach.as_object().is_some_and(|reach| {
            reach
                .get(table)
                .and_then(Value::as_array)
                .is_some_and(Vec::is_empty)
                && !reach
                    .keys()
                    .any(|other| looks_up(filter_reach, other, table))
        })
    };
    let read = groups.intersection(used);
    read.filter(|table| stands_alone(table)).cloned().collect()
}

pub fn query_facts(
    read: &BTreeSet<String>,
    groups: &BTreeSet<String>,
    apart: &BTreeSet<String>,
    lookups: &Value,
    bridged: &Value,
    related: Option<&Value>,
) -> std::result::Result<Vec<String>, String> {
    let facts: Vec<String> = read
        .iter()
        .filter(|entity| {
            !groups.contains(*entity) && !read.iter().any(|other| looks_up(lookups, other, entity))
        })
        .cloned()
        .collect();
    if facts.len() < 2 {
        return Err("visual query requires exactly one unambiguous entity; cross-source joins are not inferred".into());
    }
    if facts.len() > MAX_FACTS {
        return Err(format!(
            "visual query reads more than {MAX_FACTS} fact tables"
        ));
    }
    let reached = |fact: &String, table: &String| fact == table || looks_up(lookups, fact, table);
    let linked = groups.difference(apart);
    let missing = linked.clone().find_map(|group| {
        let fact = facts
            .iter()
            .find(|fact| !reached(fact, group) && !looks_up(bridged, fact, group))?;
        Some((group, fact))
    });
    if let Some((group, fact)) = missing {
        let repeated = related.is_some_and(|related| {
            let near = |fact: &String, table: &String| {
                reached(fact, table) || looks_up(related, fact, table)
            };
            let holds_groups = |fact: &String| {
                linked
                    .clone()
                    .all(|group| near(fact, group) || looks_up(bridged, fact, group))
            };
            facts.iter().any(holds_groups)
                && !facts
                    .iter()
                    .any(|fact| read.difference(apart).all(|table| near(fact, table)))
        });
        if !repeated {
            return Err(format!(
                "grouping by a field of '{group}' needs one active many-to-one path from '{fact}'"
            ));
        }
    }
    Ok(facts)
}

pub fn needs_a_measure(filters: &[Value]) -> bool {
    filters.iter().any(|filter| {
        filter["op"] == "is_not_null"
            && matches!(
                filter["expression"]["kind"].as_str(),
                Some("agg" | "measure_ref")
            )
    })
}

pub fn independent_axes<'a>(
    sources: &'a BTreeSet<String>,
    groups: &BTreeSet<String>,
    apart: &BTreeSet<String>,
    measure_inputs: &BTreeSet<String>,
) -> Option<&'a str> {
    if sources.len() == 2 && sources == groups && groups == apart && measure_inputs == groups {
        return sources.first().map(String::as_str);
    }
    None
}

pub fn related_source<'a>(
    sources: &'a BTreeSet<String>,
    read: &BTreeSet<String>,
    groups: &BTreeSet<String>,
    apart: &BTreeSet<String>,
    lookups: &Value,
    related: &Value,
    spread: &Value,
) -> Option<&'a str> {
    let measured: BTreeSet<&String> = read.difference(groups).collect();
    let joined: Vec<&'a String> = sources
        .iter()
        .filter(|table| measured.is_empty() || !apart.contains(*table))
        .collect();
    let covering: Vec<&'a String> = joined
        .iter()
        .copied()
        .filter(|fact| {
            (measured.is_empty() || measured.contains(fact))
                && joined.iter().all(|other| {
                    other == fact
                        || looks_up(lookups, fact, other)
                        || looks_up(related, fact, other)
                        || (!measured.is_empty()
                            && groups.contains(*other)
                            && looks_up(spread, fact, other))
                })
        })
        .collect();
    let shown: Vec<&'a String> = covering
        .iter()
        .copied()
        .filter(|fact| groups.contains(*fact))
        .collect();
    match (covering.as_slice(), shown.as_slice()) {
        ([fact], _) | (_, [fact]) => Some(fact.as_str()),
        _ => None,
    }
}

pub fn constant_source<'a>(
    owner: &str,
    tables: impl Iterator<Item = &'a str>,
    filter_reach: &Value,
) -> Option<&'a str> {
    let mut first = None;
    for table in tables {
        if filter_reach[table].as_array().is_none_or(|t| !t.is_empty()) {
            continue;
        }
        if table == owner {
            return Some(table);
        }
        first = first.or(Some(table));
    }
    first
}

fn reads_aggregate(filter: &Value) -> bool {
    matches!(
        filter["expression"]["kind"].as_str(),
        Some("agg" | "measure_ref" | "modify")
    )
}

pub fn reads_rows_only(filters: &[Value]) -> bool {
    !filters.iter().any(reads_aggregate)
}

pub const RANKED_FACTS: &str =
    "a ranked value over several related facts has no exact query translation";

pub const HIDDEN_RANKING: &str =
    "ranking by a field outside the visual has no exact query translation";

pub fn is_hidden_ranking_exact(query: &Value) -> bool {
    let filters = query["filters"].as_array().map_or(&[][..], Vec::as_slice);
    let groups = query["group_by"].as_array().map_or(&[][..], Vec::as_slice);
    let hidden = filters
        .iter()
        .map(|filter| &filter["expression"])
        .find(|e| {
            e["kind"] == "modify" && e["name"] == "rank_desc" && !groups.contains(&e["children"][0])
        });
    hidden.is_none_or(|rank| {
        query["facts"].is_null()
            && rank["children"][1]["children"][0]["entity"] == query["from_datasource"]
            && filters
                .iter()
                .filter(|filter| reads_aggregate(filter))
                .count()
                == 1
    })
}

pub fn constant_value(value: &Value) -> Value {
    json!({"kind":"modify","name":"all_selected","entity":"","value":null,"data_type":"unknown",
        "op":"","distinct":false,"children":[value]})
}

pub fn nonnegative_integer(value: &Value) -> bool {
    value.as_number().is_some_and(|number| {
        let text = number.to_string();
        !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit())
    })
}

pub fn custom_spec(value: &Value) -> Result<dataviz_custom_visual::CustomVisualSpec> {
    dataviz_custom_visual::parse_spec(value).map_err(|error| match error {
        dataviz_custom_visual::Error::Value(message)
        | dataviz_custom_visual::Error::Type(message) => message.into(),
    })
}

const MAX_FORMATTING_ENTRIES: usize = 256;
const MAX_FORMATTING_BYTES: usize = 64 << 10;

pub fn fits_native_formatting(entries: &[Value]) -> bool {
    entries.len() <= MAX_FORMATTING_ENTRIES
        && serde_json::to_vec(entries).is_ok_and(|bytes| bytes.len() <= MAX_FORMATTING_BYTES)
}

fn check_native_formatting(value: &Value) -> Result<()> {
    let entries = value.as_array().ok_or("native formatting")?;
    for entry in entries {
        keys(entry, &["card", "properties"], &["selector"])?;
        text(entry, "card")?;
        if !entry["properties"].is_object()
            || entry
                .get("selector")
                .is_some_and(|value| !value.is_object())
        {
            return Err("native formatting".into());
        }
    }
    if !fits_native_formatting(entries) {
        return Err("native formatting".into());
    }
    Ok(())
}

pub const VISUAL_PROPERTIES: [&str; 15] = [
    "color_scale",
    "shape",
    "map_style",
    "image",
    "query_limit",
    "data_reduction",
    "custom_visual_spec",
    "sort_by_columns",
    "pbir_visual_type",
    "analysis_target",
    "shown_by_action",
    "keep_blank_rows",
    "display_style",
    "native_formatting",
    "inline_values",
];

const SECONDARY_ROLES: [&str; 6] = ["series", "color", "column", "tooltip", "size", "label"];
const DATA_REDUCTION_DEFAULTS: [(&str, &str, Option<u64>); 31] = [
    ("tableEx", "window", Some(500)),
    ("matrix", "window", Some(500)),
    ("pivotTable", "window", Some(500)),
    ("slicer", "window", Some(200)),
    ("multiRowCard", "window", Some(200)),
    ("barChart", "window", Some(500)),
    ("clusteredBarChart", "window", Some(500)),
    ("stackedBarChart", "window", Some(500)),
    ("hundredPercentStackedBarChart", "window", Some(500)),
    ("columnChart", "window", Some(500)),
    ("clusteredColumnChart", "window", Some(500)),
    ("stackedColumnChart", "window", Some(500)),
    ("hundredPercentStackedColumnChart", "window", Some(500)),
    ("lineStackedColumnComboChart", "window", Some(500)),
    ("lineClusteredColumnComboChart", "window", Some(500)),
    ("ribbonChart", "window", Some(500)),
    ("pieChart", "top", Some(1000)),
    ("donutChart", "top", Some(1000)),
    ("filledMap", "top", Some(500)),
    ("shapeMap", "top", Some(500)),
    ("map", "top", Some(3500)),
    ("azureMap", "top", Some(30000)),
    ("funnel", "top", Some(3500)),
    ("treemap", "top", Some(500)),
    ("waterfallChart", "top", Some(3500)),
    ("kpi", "bottom", Some(3500)),
    ("lineChart", "line_sampling", None),
    ("areaChart", "line_sampling", None),
    ("stackedAreaChart", "line_sampling", None),
    ("hundredPercentStackedAreaChart", "line_sampling", None),
    ("scatterChart", "high_density_sampling", Some(3500)),
];

const ANALYSIS_TYPES: [&str; 3] = ["keyDriversVisual", "decompositionTreeVisual", "qnaVisual"];

pub fn blank_rules(mut query: Value, native_type: &str, keeps_blank_rows: bool) -> Value {
    if native_type.is_empty() || ANALYSIS_TYPES.contains(&native_type) {
        return query;
    }
    let groups = query["group_by"].as_array().map_or(&[][..], Vec::as_slice);
    let measured = query["select"].as_array().is_some_and(|items| {
        items
            .iter()
            .any(|item| !groups.contains(&item["expression"]) && !is_sort_key(item))
    });
    let omits = !groups.is_empty() && measured && !keeps_blank_rows;
    let sorted = query["sort_by"]
        .as_array()
        .is_some_and(|keys| !keys.is_empty());
    for (key, wanted) in [("omit_blank_rows", omits), ("blanks_as_zero", sorted)] {
        if wanted {
            query[key] = Value::Bool(true);
        }
    }
    query
}

const LINE_COMBOS: [&str; 2] = [
    "lineClusteredColumnComboChart",
    "lineStackedColumnComboChart",
];

const SHOWN_PARTS: [&str; 3] = ["show_category_labels", "show_data_labels", "show_title"];

fn is_hex_color(color: &Value) -> bool {
    color.as_str().is_some_and(|s| {
        s == "transparent"
            || ((s.len() == 7 || s.len() == 9)
                && s.starts_with('#')
                && s[1..].bytes().all(|b| b.is_ascii_hexdigit()))
    })
}

const STYLED_PARTS: [&str; 4] = [
    "font_family",
    "underline",
    "title_background_color",
    "color",
];

pub fn supplemental_measure<'a>(properties: &'a Value, query: &Value) -> Option<&'a str> {
    let scale = &properties["color_scale"];
    let name = scale["input"].as_str()?.strip_prefix("measure:")?;
    (scale["supplemental"] == true
        && !name.is_empty()
        && name != "__format_color"
        && query.get("facts").is_none()
        && !query["group_by"].as_array()?.is_empty()
        && !query["select"]
            .as_array()?
            .iter()
            .any(|item| item["alias"] == name || item["alias"] == "__format_color"))
    .then_some(name)
}

pub fn apply_display(visual: &mut Value, properties: &Value) {
    if properties["color_scale"]["supplemental"] == true
        && let Some(item) = visual["query"]["select"]
            .as_array()
            .and_then(|select| select.last())
        && item["alias"] == "__format_color"
        && item["expression"]["kind"] == "measure_ref"
        && properties["color_scale"]["input"]
            == format!(
                "measure:{}",
                item["expression"]["name"].as_str().unwrap_or_default()
            )
        && visual["data_roles"].get("color").is_none()
    {
        visual["data_roles"]["color"] = json!("measure:__format_color");
    }
    if properties["pbir_visual_type"] == "lineStackedColumnComboChart" {
        visual["stacked"] = Value::Bool(true);
    }
    for (key, value) in properties["display_style"]
        .as_object()
        .into_iter()
        .flatten()
    {
        if matches!(
            key.as_str(),
            "background_color"
                | "text_color"
                | "font_size_pt"
                | "bold"
                | "italic"
                | "text_align"
                | "vertical_align"
        ) || SHOWN_PARTS.contains(&key.as_str())
        {
            visual["properties"][key] = value.clone();
        } else if key == "totals" {
            visual[key] = exact_totals(&visual["query"], value);
        } else if !STYLED_PARTS.contains(&key.as_str()) {
            visual[key] = value.clone();
        }
    }
}

fn is_sort_key(item: &Value) -> bool {
    item["alias"]
        .as_str()
        .and_then(|name| name.strip_prefix("__sort_"))
        .is_some_and(|index| !index.is_empty() && index.bytes().all(|byte| byte.is_ascii_digit()))
}

fn exact_totals(query: &Value, asked: &Value) -> Value {
    let list = |key: &str| query[key].as_array().map_or(&[][..], Vec::as_slice);
    let shows = |axis: &str| {
        asked[axis]
            .as_array()
            .is_some_and(|items| !items.is_empty())
    };
    let groups = list("group_by");
    let is_measured = list("select")
        .iter()
        .any(|item| !is_sort_key(item) && !groups.contains(&item["expression"]));
    if !is_measured || groups.is_empty() || !(shows("rows") || shows("columns")) {
        return json!({"rows": [], "columns": []});
    }
    if !reads_rows_only(list("filters")) {
        return json!({"rows": [], "columns": [], "unavailable": true});
    }
    asked.clone()
}

pub fn loses_totals(visual: &Value) -> bool {
    visual["totals"]["unavailable"] == true
}

fn check_totals(totals: &Value) -> Result<()> {
    keys(totals, &["rows", "columns"], &["row_position"])?;
    if totals
        .get("row_position")
        .is_some_and(|position| !matches!(position.as_str(), Some("top" | "bottom")))
    {
        return Err("row subtotal position".into());
    }
    for axis in ["rows", "columns"] {
        let levels = totals[axis].as_array().ok_or("totals")?;
        let is_ordered = levels
            .windows(2)
            .all(|pair| pair[0].as_u64() < pair[1].as_u64());
        if !is_ordered
            || !levels
                .iter()
                .all(|level| level.as_u64().is_some_and(|n| n < 64))
        {
            return Err("totals".into());
        }
    }
    Ok(())
}

fn is_solid(value: &Value) -> bool {
    is_hex_color(value) && value.as_str().is_some_and(|color| color.len() == 7)
}

const MAX_CELL_ICONS: usize = 16;

fn is_icon_name(value: &Value) -> bool {
    value.as_str().is_some_and(|name| {
        name.len() <= 64
            && name.starts_with(|first: char| first.is_ascii_alphabetic())
            && name.bytes().all(|byte| byte.is_ascii_alphanumeric())
    })
}

fn is_icon_limit(limit: &Value) -> bool {
    let number = |key: &str| limit[key].as_f64().filter(|number| number.is_finite());
    limit.as_object().is_some_and(|map| map.len() == 1)
        && (number("value").is_some()
            || number("percent").is_some_and(|share| (0.0..=1.0).contains(&share)))
}

fn is_icon_rule(rule: &Value) -> bool {
    let bounds = ["gt", "gte", "lt", "lte"];
    let Ok(entries) = keys(rule, &["icon"], &bounds) else {
        return false;
    };
    let has = |key: &str| entries.contains_key(key);
    is_icon_name(&rule["icon"])
        && entries.len() > 1
        && !(has("gt") && has("gte"))
        && !(has("lt") && has("lte"))
        && bounds
            .iter()
            .all(|key| entries.get(*key).is_none_or(is_icon_limit))
}

pub fn fits_cell_icons(icons: &Value) -> bool {
    keys(icons, &["layout", "rules"], &[]).is_ok()
        && ["before", "after", "only"]
            .iter()
            .any(|layout| icons["layout"] == *layout)
        && icons["rules"].as_array().is_some_and(|rules| {
            (1..=MAX_CELL_ICONS).contains(&rules.len()) && rules.iter().all(is_icon_rule)
        })
}

fn check_cell_formats(formats: &Value) -> Result<()> {
    let entries = formats.as_object().ok_or("cell formats")?;
    if !(1..=MAX_FORMATTING_ENTRIES).contains(&entries.len()) {
        return Err("cell formats".into());
    }
    for (field, format) in entries {
        if !matches!(field.split_once(':'), Some(("field" | "measure", name)) if !name.is_empty() && !name.contains(['\r', '\n']))
            || keys(format, &[], &["bars", "scale", "icons"])?.is_empty()
        {
            return Err("cell format".into());
        }
        if let Some(bars) = format.get("bars") {
            keys(bars, &["positive"], &["negative", "reverse"])?;
            if !is_solid(&bars["positive"])
                || !bars.get("negative").is_none_or(is_solid)
                || !bars.get("reverse").is_none_or(Value::is_boolean)
            {
                return Err("cell bars".into());
            }
        }
        if let Some(scale) = format.get("scale") {
            keys(scale, &["min", "max"], &["null_as_zero"])?;
            if !is_solid(&scale["min"])
                || !is_solid(&scale["max"])
                || !scale.get("null_as_zero").is_none_or(Value::is_boolean)
            {
                return Err("cell scale".into());
            }
        }
        if !format.get("icons").is_none_or(fits_cell_icons) {
            return Err("cell icons".into());
        }
    }
    Ok(())
}

fn check_display_style(style: &Value) -> Result<()> {
    keys(
        style,
        &[],
        &[
            "slicer_style",
            "selection_mode",
            "show_category_labels",
            "show_data_labels",
            "show_title",
            "background_color",
            "text_color",
            "font_size_pt",
            "bold",
            "italic",
            "text_align",
            "vertical_align",
            "second_axis",
            "horizontal",
            "connect_by",
            "font_family",
            "underline",
            "title_background_color",
            "color",
            "totals",
            "cell_formats",
        ],
    )?;
    if let Some(totals) = style.get("totals") {
        check_totals(totals)?;
    }
    if let Some(formats) = style.get("cell_formats") {
        check_cell_formats(formats)?;
    }
    let named = |key: &str, names: &[&str]| {
        style
            .get(key)
            .is_none_or(|value| value.as_str().is_some_and(|name| names.contains(&name)))
    };
    let axis = &style["second_axis"];
    if !axis.is_null() {
        keys(axis, &[], &["show", "start", "end"])?;
    }
    if !named("slicer_style", &["dropdown", "list", "buttons", "range"])
        || !named("selection_mode", &["single", "multi", "range"])
        || !SHOWN_PARTS
            .iter()
            .all(|key| style[*key].is_null() || style[*key].is_boolean())
        || !style.get("background_color").is_none_or(is_hex_color)
        || !["text_color", "color"]
            .iter()
            .all(|key| style.get(*key).is_none_or(is_solid))
        || !style.get("title_background_color").is_none_or(is_hex_color)
        || !style.get("font_family").is_none_or(|font| {
            font.as_str()
                .is_some_and(|name| (1..=128).contains(&name.len()))
        })
        || style
            .get("font_size_pt")
            .is_some_and(|v| v.as_f64().is_none_or(|n| !(1.0..=400.0).contains(&n)))
        || ["bold", "italic", "underline"]
            .iter()
            .any(|k| style.get(*k).is_some_and(|v| !v.is_boolean()))
        || !named("text_align", &["left", "center", "right"])
        || !named("vertical_align", &["top", "middle", "bottom"])
        || !(style["horizontal"].is_null() || style["horizontal"].is_boolean())
        || !style.get("connect_by").is_none_or(|field| {
            field
                .as_str()
                .is_some_and(|name| name.starts_with("field:"))
        })
        || !(axis["show"].is_null() || axis["show"].is_boolean())
        || !["start", "end"]
            .iter()
            .all(|key| axis[*key].is_null() || axis[*key].is_number())
    {
        return Err("display style".into());
    }
    Ok(())
}

#[derive(Default)]
pub struct ComboRoles {
    lines: BTreeSet<String>,
    columns: BTreeSet<String>,
    legend: BTreeSet<String>,
}

impl ComboRoles {
    pub fn add(&mut self, role: &str, alias: &str, hidden_sort: Option<usize>) {
        match role {
            "comparison_metric" => {
                self.lines.insert(alias.to_owned());
            }
            "y_axis" => {
                self.columns.insert(alias.to_owned());
            }
            "series" | "color" => {
                self.legend.insert(alias.to_owned());
                if let Some(index) = hidden_sort {
                    self.legend.insert(format!("__sort_{index}"));
                }
            }
            _ => {}
        }
    }

    pub fn restore_lines(&self, mut query: Value, native_type: &str) -> Value {
        let select = query["select"].as_array().map_or(&[][..], Vec::as_slice);
        let named = |item: &Value, names: &BTreeSet<String>| {
            item["alias"]
                .as_str()
                .is_some_and(|name| names.contains(name))
        };
        let legend: Vec<Value> = select
            .iter()
            .filter(|item| named(item, &self.legend) && item["expression"]["kind"] == "field_ref")
            .map(|item| item["expression"].clone())
            .collect();
        if legend.is_empty() || !LINE_COMBOS.contains(&native_type) {
            return query;
        }
        let lines: Vec<(usize, Value)> = select
            .iter()
            .enumerate()
            .filter(|(_, item)| {
                named(item, &self.lines)
                    && !named(item, &self.columns)
                    && item["expression"]["kind"] != "field_ref"
            })
            .map(|(index, item)| (index, item["expression"].clone()))
            .collect();
        for (index, line) in lines {
            let mut children = vec![line.clone()];
            children.extend(legend.iter().cloned());
            let restored = json!({"kind":"modify","value":null,"data_type":"unknown","name":"restore_filter",
                "entity":"","op":"","distinct":false,"children":children});
            query["select"][index]["expression"] = restored.clone();
            for key in query["sort_by"].as_array_mut().into_iter().flatten() {
                if key["expression"] == line {
                    key["expression"] = restored.clone();
                }
            }
        }
        query
    }
}

pub fn initial_window(mut query: Value, reduction: Option<&Value>) -> Value {
    if reduction.is_some_and(|r| r["paged"] == true) {
        query["offset"] = Value::from(0);
    }
    query
}

pub fn data_reduction(
    pbir_type: &str,
    roles: &[(String, String)],
    aggregates: &[Option<&str>],
    saved: Option<&Value>,
    ordered: bool,
) -> Map<String, Value> {
    let mut output = Map::new();
    let dimensions: Vec<&str> = roles
        .iter()
        .enumerate()
        .filter(|(index, (_, reference))| {
            reference.starts_with("field:") && aggregates.get(*index).copied().flatten().is_none()
        })
        .map(|(_, (role, _))| role.as_str())
        .collect();
    if dimensions.is_empty() {
        return output;
    }
    let default = DATA_REDUCTION_DEFAULTS
        .iter()
        .find(|(name, _, _)| *name == pbir_type);
    let (algorithm, count, source, mut secondary) = match (saved.filter(|v| v.is_object()), default)
    {
        (Some(saved), _) => {
            let count = match saved.get("count") {
                None | Some(Value::Null) => json!(default.and_then(|(_, _, n)| *n).unwrap_or(1000)),
                Some(value) => value.clone(),
            };
            let algorithm = saved.get("algorithm").cloned().unwrap_or(Value::Null);
            (
                algorithm,
                count,
                "saved",
                saved.get("secondary") == Some(&Value::Bool(true)),
            )
        }
        (None, Some((_, algorithm, count))) => {
            (json!(algorithm), json!(count), "documented_default", false)
        }
        (None, None) => return output,
    };
    secondary = secondary
        || dimensions.iter().any(|role| {
            let base = match role.rsplit_once('_') {
                Some((base, suffix))
                    if !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit()) =>
                {
                    base
                }
                _ => role,
            };
            SECONDARY_ROLES.contains(&base)
        });
    let mut reduction = Map::new();
    reduction.insert("algorithm".to_owned(), algorithm.clone());
    reduction.insert("count".to_owned(), count.clone());
    reduction.insert("source".to_owned(), json!(source));
    let window = algorithm == "window";
    let reason = if !(window || algorithm == "top") {
        "data reduction algorithm has no exact query translation"
    } else if secondary {
        "data reduction over several grouping axes has no exact query translation"
    } else if dimensions.len() > 1 && pbir_type != "tableEx" {
        "data reduction over a grouping hierarchy has no exact query translation"
    } else if !ordered {
        "data reduction without a source sort has no deterministic query translation"
    } else {
        reduction.insert("applied".to_owned(), Value::Bool(true));
        reduction.insert("paged".to_owned(), Value::Bool(window));
        output.insert("data_reduction".to_owned(), Value::Object(reduction));
        output.insert("query_limit".to_owned(), count);
        return output;
    };
    reduction.insert("applied".to_owned(), Value::Bool(false));
    reduction.insert("reason".to_owned(), json!(reason));
    output.insert("data_reduction".to_owned(), Value::Object(reduction));
    output
}

fn validate(request: &Value) -> Result<()> {
    keys(
        request,
        &[
            "protocol",
            "model",
            "presentation",
            "interaction",
            "casefold",
            "repr_escapes",
        ],
        &[],
    )?;
    if request["protocol"] != "dataviz.render_plan.v1" {
        return Err("protocol".into());
    }
    if request["casefold"]
        .as_object()
        .ok_or("casefold")?
        .values()
        .any(|v| !v.is_string())
    {
        return Err("casefold".into());
    }
    if request["repr_escapes"]
        .as_object()
        .ok_or("repr escapes")?
        .iter()
        .any(|(key, value)| key.chars().count() != 1 || !value.is_string())
    {
        return Err("repr escapes".into());
    }
    let model = &request["model"];
    keys(
        model,
        &[
            "schema_version",
            "name",
            "entities",
            "metrics",
            "parameters",
            "filters",
        ],
        &[
            "lookups",
            "related_lookups",
            "spread_lookups",
            "bridged_lookups",
            "filter_reach",
        ],
    )?;
    if model["schema_version"] != "2.0.0" {
        return Err("model version".into());
    }
    text(model, "name")?;
    let mut fields = 0;
    for entity in items(model, "entities", 4096)? {
        keys(entity, &["name", "hidden", "fields"], &[])?;
        text(entity, "name")?;
        boolean(entity, "hidden")?;
        for field in items(entity, "fields", 65_536)? {
            fields += 1;
            if fields > 65_536 {
                return Err("field bound".into());
            }
            keys(field, &["name", "hidden", "expression"], &[])?;
            text(field, "name")?;
            boolean(field, "hidden")?;
            if !field["expression"].is_null() {
                expression(&field["expression"], 0)?;
            }
        }
    }
    for metric in items(model, "metrics", 16_384)? {
        keys(
            metric,
            &["name", "hidden", "entity", "expression", "format_string"],
            &[],
        )?;
        for key in ["name", "entity", "format_string"] {
            text(metric, key)?;
        }
        boolean(metric, "hidden")?;
        expression(&metric["expression"], 0)?;
    }
    for parameter in items(model, "parameters", 4096)? {
        keys(parameter, &["name"], &[])?;
        text(parameter, "name")?;
    }
    for filter in items(model, "filters", 4096)? {
        keys(
            filter,
            &["name", "target", "operator", "values", "applies_to"],
            &["context"],
        )?;
        if filter.get("context").is_some() {
            boolean(filter, "context")?;
        }
        text(filter, "name")?;
        text(filter, "operator")?;
        expression(&filter["target"], 0)?;
        items(filter, "values", 65_536)?;
        if items(filter, "applies_to", 4096)?
            .iter()
            .any(|v| !v.is_string())
        {
            return Err("scope".into());
        }
    }
    let maximum_entity = items(model, "entities", 4096)?
        .iter()
        .filter_map(|entity| entity["name"].as_str())
        .map(str::len)
        .max()
        .unwrap_or(0);
    if request["presentation"].is_null() {
        let mut estimate = 1024;
        for metric in items(model, "metrics", 16_384)? {
            if metric["hidden"] != true {
                estimate += 512 + serde_json::to_vec(metric)?.len() * 6;
            }
        }
        for entity in items(model, "entities", 4096)? {
            if entity["hidden"] == true {
                continue;
            }
            estimate += 512;
            for field in items(entity, "fields", 65_536)? {
                if field["hidden"] != true {
                    estimate += 128
                        + 6 * (entity["name"].as_str().ok_or("entity")?.len()
                            + 2 * field["name"].as_str().ok_or("field")?.len());
                }
            }
            if estimate > MAX_OUTPUT_ESTIMATE {
                return Err("output estimate".into());
            }
        }
        if estimate > MAX_OUTPUT_ESTIMATE {
            return Err("output estimate".into());
        }
    }
    let mut visual_count: usize = 0;
    let mut bindings = 0;
    let mut generated = 0;
    if !request["presentation"].is_null() {
        let presentation = &request["presentation"];
        keys(presentation, &["pages"], &[])?;
        for page in items(presentation, "pages", 512)? {
            keys(page, &["page_id", "name", "display_name", "visuals"], &[])?;
            for key in ["page_id", "name", "display_name"] {
                text(page, key)?;
            }
            for visual in items(page, "visuals", 4096)? {
                visual_count += 1;
                if visual_count > 4096 {
                    return Err("visual bound".into());
                }
                keys(
                    visual,
                    &[
                        "visual_id",
                        "intent",
                        "title",
                        "is_visible",
                        "geometry",
                        "bindings",
                        "properties",
                    ],
                    &["tab_order"],
                )?;
                if visual
                    .get("tab_order")
                    .is_some_and(|order| order.as_i64().is_none())
                {
                    return Err("tab_order".into());
                }
                for key in ["visual_id", "intent", "title"] {
                    text(visual, key)?;
                }
                boolean(visual, "is_visible")?;
                let geometry = &visual["geometry"];
                keys(
                    geometry,
                    &["x", "y", "width", "height", "z_index", "layout_mode"],
                    &[],
                )?;
                for key in ["x", "y", "width", "height"] {
                    if !geometry[key].is_number()
                        || !geometry[key].as_f64().is_some_and(f64::is_finite)
                    {
                        return Err("geometry".into());
                    }
                }
                if !nonnegative_integer(&geometry["z_index"]) {
                    return Err("z_index".into());
                }
                text(geometry, "layout_mode")?;
                let known: Vec<&str> =
                    [&VISUAL_PROPERTIES[..], &["query_unavailable_reason"]].concat();
                keys(&visual["properties"], &[], &known)?;
                validate_display(visual)?;
                if let Some(style) = visual["properties"].get("display_style") {
                    check_display_style(style)?;
                }
                if let Some(entries) = visual["properties"].get("native_formatting") {
                    check_native_formatting(entries)?;
                }
                check_inline_values(visual)?;
                if visual["properties"]
                    .get("keep_blank_rows")
                    .is_some_and(|flag| flag != true)
                {
                    return Err("keep blank rows".into());
                }
                if visual["properties"]
                    .get("shown_by_action")
                    .is_some_and(|flag| flag != true)
                {
                    return Err("shown by action".into());
                }
                if let Some(image) = visual["properties"].get("image") {
                    image_reference(image)?;
                }
                if !visual["properties"]["custom_visual_spec"].is_null()
                    && visual["intent"] == "custom_visual"
                {
                    custom_spec(&visual["properties"]["custom_visual_spec"])?;
                }
                let list = items(visual, "bindings", 1024)?;
                bindings += list.len();
                if bindings > 65_536 {
                    return Err("binding bound".into());
                }
                for binding in list {
                    keys(
                        binding,
                        &[
                            "field_name",
                            "role",
                            "aggregation",
                            "sort_order",
                            "format_string",
                        ],
                        &["binding_id", "display_name"],
                    )?;
                    for key in ["field_name", "role"] {
                        text(binding, key)?;
                    }
                    for key in [
                        "binding_id",
                        "aggregation",
                        "sort_order",
                        "format_string",
                        "display_name",
                    ] {
                        if !binding[key].is_null() {
                            text(binding, key)?;
                        }
                    }
                }
                generated += 2048
                    + serde_json::to_vec(visual)?.len() * 8
                    + serde_json::to_vec(&model["filters"])?.len() * 6
                    + maximum_entity
                        * 6
                        * (list.len() * 3 + model["filters"].as_array().map_or(0, Vec::len));
                if generated > MAX_OUTPUT_ESTIMATE {
                    return Err("output estimate".into());
                }
            }
        }
    }
    if visual_count.saturating_mul(
        fields
            + model["metrics"].as_array().map_or(0, Vec::len)
            + model["filters"].as_array().map_or(0, Vec::len),
    ) > 200_000_000
    {
        return Err("work estimate".into());
    }
    validate_interaction(&request["interaction"], visual_count, &mut generated)?;
    Ok(())
}

fn validate_interaction(value: &Value, visuals: usize, generated: &mut usize) -> Result<()> {
    if value.is_null() {
        return Ok(());
    }
    keys(value, &["pages", "global_filters"], &[])?;
    for filter in items(value, "global_filters", 4096)? {
        condition(filter)?;
    }
    let mut outputs = 0;
    for page in items(value, "pages", 512)? {
        keys(
            page,
            &[
                "page_id",
                "filters",
                "cross_filters",
                "drills",
                "navigations",
                "selections",
                "tooltips",
            ],
            &[],
        )?;
        text(page, "page_id")?;
        for filter in items(page, "filters", 4096)? {
            condition(filter)?;
        }
        for (key, id, required, optional) in [
            (
                "cross_filters",
                "rule_id",
                &[
                    "rule_id",
                    "source_visual_id",
                    "target_visual_ids",
                    "behavior",
                ][..],
                &[][..],
            ),
            (
                "drills",
                "drill_id",
                &["drill_id", "target_visual_id"][..],
                &[][..],
            ),
            (
                "navigations",
                "action_id",
                &["action_id", "trigger_source_id", "target_page_id", "kind"][..],
                &[][..],
            ),
            ("selections", "selection_id", &["selection_id"][..], &[][..]),
            ("tooltips", "tooltip_id", &["tooltip_id"][..], &[][..]),
        ] {
            for item in items(page, key, 65_536)? {
                keys(item, required, optional)?;
                text(item, id)?;
                for field in required {
                    if *field != "target_visual_ids"
                        && !(*field == "target_page_id" && item[*field].is_null())
                    {
                        text(item, field)?;
                    }
                }
                outputs += if key == "cross_filters" {
                    let targets = items(item, "target_visual_ids", 4096)?;
                    if targets.iter().any(|v| !v.is_string()) {
                        return Err("target".into());
                    }
                    if !["none", "filter", "highlight"]
                        .contains(&item["behavior"].as_str().ok_or("behavior")?)
                    {
                        return Err("behavior".into());
                    }
                    for target in targets {
                        *generated += 256
                            + 6 * (item["rule_id"].as_str().ok_or("rule")?.len()
                                + item["source_visual_id"].as_str().ok_or("source")?.len()
                                + 2 * target.as_str().ok_or("target")?.len());
                        if *generated > MAX_OUTPUT_ESTIMATE {
                            return Err("interaction output estimate".into());
                        }
                    }
                    targets.len()
                } else {
                    1
                };
                if outputs > 262_144 {
                    return Err("interaction output bound".into());
                }
            }
        }
    }
    *generated += serde_json::to_vec(value)?.len() * (visuals + 2);
    if *generated > MAX_OUTPUT_ESTIMATE {
        return Err("output estimate".into());
    }
    Ok(())
}

pub fn is_unselected_slicer(condition: &Value) -> bool {
    condition["is_interactive_slicer"] == true
        && matches!(condition["operator"].as_str(), Some("equals" | "in"))
        && condition["values"].as_array().is_none_or(Vec::is_empty)
}

fn entries<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    value[key].as_array().map_or(&[], Vec::as_slice)
}

pub fn is_unreached_slicer(condition: &Value, page: &Value, presentation: &Value) -> bool {
    if condition["is_interactive_slicer"] != true
        || !entries(condition, "target_visual_ids").is_empty()
    {
        return false;
    }
    let filter_id = condition["filter_id"].as_str().unwrap_or_default();
    let visuals: Vec<&str> = entries(presentation, "pages")
        .iter()
        .filter(|shown| shown["page_id"] == page["page_id"])
        .flat_map(|shown| entries(shown, "visuals"))
        .filter_map(|visual| visual["visual_id"].as_str())
        .collect();
    let owner = visuals.iter().find(|id| {
        filter_id.strip_prefix(**id).is_some_and(|rest| {
            rest.is_empty()
                || rest.strip_prefix("::").is_some_and(|part| {
                    !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit())
                })
        })
    });
    owner.is_some_and(|owner| {
        visuals.iter().all(|id| {
            id == owner
                || entries(page, "cross_filters").iter().any(|rule| {
                    rule["source_visual_id"] == **owner
                        && matches!(rule["behavior"].as_str(), Some("none" | "highlight"))
                        && entries(rule, "target_visual_ids")
                            .iter()
                            .any(|target| target == *id)
                })
        })
    })
}

fn condition(value: &Value) -> Result<()> {
    keys(
        value,
        &[
            "filter_id",
            "scope",
            "target_visual_ids",
            "target_field",
            "operator",
            "values",
        ],
        &["is_unselected"],
    )?;
    if value.get("is_unselected").is_some_and(|flag| flag != true) {
        return Err("unselected".into());
    }
    for key in ["filter_id", "scope", "target_field", "operator"] {
        text(value, key)?;
    }
    if items(value, "target_visual_ids", 4096)?
        .iter()
        .any(|v| !v.is_string())
    {
        return Err("target".into());
    }
    if items(value, "values", 65_536)?
        .iter()
        .any(|v| v.is_array() || v.is_object())
    {
        return Err("scalar".into());
    }
    Ok(())
}

struct Output(Vec<u8>);

impl Write for Output {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.0.len() + bytes.len() > MAX_BYTES {
            return Err(io::Error::other("output bound"));
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub fn compile(request: &Value) -> Result<Value> {
    value_budget(request, 0, &mut 0, &mut 0)?;
    validate(request)?;
    compiler::compile(
        &request["model"],
        (!request["presentation"].is_null()).then_some(&request["presentation"]),
        (!request["interaction"].is_null()).then_some(&request["interaction"]),
        &request["casefold"],
        &request["repr_escapes"],
    )
}

fn value_budget(value: &Value, depth: usize, nodes: &mut usize, bytes: &mut usize) -> Result<()> {
    *nodes += 1;
    if depth > MAX_DEPTH || *nodes > MAX_NODES {
        return Err("value budget".into());
    }
    match value {
        Value::String(text) => {
            if text.len() > MAX_STRING {
                return Err("string budget".into());
            }
            *bytes += text.len();
        }
        Value::Number(number) => {
            let raw = number.to_string();
            if raw.len() > 1024
                || raw.contains(['.', 'e', 'E']) && !number.as_f64().is_some_and(f64::is_finite)
            {
                return Err("number budget".into());
            }
            *bytes += raw.len();
        }
        Value::Array(items) => {
            for item in items {
                value_budget(item, depth + 1, nodes, bytes)?;
            }
        }
        Value::Object(items) => {
            for (key, item) in items {
                if key.len() > MAX_STRING {
                    return Err("key budget".into());
                }
                *bytes += key.len();
                value_budget(item, depth + 1, nodes, bytes)?;
            }
        }
        _ => {}
    }
    if *bytes > MAX_BYTES || *nodes * 256 + *bytes * 8 > 1536 * 1024 * 1024 {
        return Err("memory estimate".into());
    }
    Ok(())
}

pub fn execute_bytes(input: &[u8]) -> Vec<u8> {
    let result = parse(input).and_then(|request| compile(&request));
    let mut output = Output(Vec::new());
    if let Ok(body) = result
        && serde_json::to_writer(
            &mut output,
            &json!({"protocol":"dataviz.render_plan.v1","status":"ok","body":body}),
        )
        .is_ok()
    {
        return output.0;
    }
    br#"{"protocol":"dataviz.render_plan.v1","status":"error"}"#.to_vec()
}
