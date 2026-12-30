use std::collections::{BTreeSet, HashMap, HashSet};

use dataviz_pycompat::truthy;
use dataviz_service_migration::source_ast::{SourceAst, SourceNode};
use dataviz_source_semantic::MAX_NESTING;
use serde_json::{Value, json};

use super::{
    any_of, attr_or_empty, first_match, items, logical_field_name, name_start, nesting,
    parse_localized_formula, with_children,
};

const SECONDARY_DIMENSION: &str = "dimension";
const SECONDARY_MEASURE: &str = "measure";
const UNPLACED_LINK: &str = "link";
const UNLINKED: &str = "unlinked";
const TEXT_TYPES: [&str; 6] = ["string", "boolean", "date", "datetime", "time", "binary"];

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or("")
}

fn list<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    value[key].as_array().map_or(&[], Vec::as_slice)
}

fn expression(kind: &str, name: &str, entity: &str, children: Vec<Value>) -> Value {
    json!({
        "kind": kind,
        "value": Value::Null,
        "data_type": "unknown",
        "name": name,
        "entity": entity,
        "op": "",
        "distinct": false,
        "children": children,
    })
}

fn is_blend(expression: &Value) -> bool {
    expression["kind"] == "modify" && expression["name"] == "blend"
}

fn walk<'a>(expression: &'a Value, visit: &mut impl FnMut(&'a Value)) {
    visit(expression);
    for child in list(expression, "children") {
        walk(child, visit);
    }
}

fn fields(expression: &Value) -> Vec<&Value> {
    let mut found = Vec::new();
    walk(expression, &mut |node| {
        if node["kind"] == "field_ref" {
            found.push(node);
        }
    });
    found
}

fn edit_fields(expression: &mut Value, edit: &impl Fn(&mut Value)) {
    if expression["kind"] == "field_ref" {
        edit(expression);
    }
    for child in expression["children"].as_array_mut().into_iter().flatten() {
        edit_fields(child, edit);
    }
}

fn is_written_per_row(expression: &Value) -> bool {
    !matches!(text(expression, "kind"), "agg" | "lod" | "window")
        && list(expression, "children").iter().all(is_written_per_row)
}

fn wrap(expression: &mut Value) -> bool {
    let owners: BTreeSet<&str> = fields(expression)
        .into_iter()
        .map(|field| text(field, "entity"))
        .collect();
    if owners.iter().all(|owner| owner.is_empty()) {
        return true;
    }
    if expression["kind"] == "agg" {
        let is_plain =
            owners.len() == 1 && list(expression, "children").iter().all(is_written_per_row);
        let owner = owners.first().map_or("", |owner| *owner).to_owned();
        if is_plain {
            let body = expression.take();
            *expression = self::expression("modify", "blend", &owner, vec![body]);
        }
        return is_plain;
    }
    !matches!(text(expression, "kind"), "field_ref" | "lod" | "window")
        && expression["children"]
            .as_array_mut()
            .is_some_and(|children| children.iter_mut().all(wrap))
}

pub(super) fn parse(node: &SourceNode, owner: &str, sources: &[&str]) -> Option<Value> {
    let formula = attr_or_empty(&node.attributes, "formula");
    let locale = attr_or_empty(&node.attributes, "workbook_locale");
    if let Some(expression) = parse_localized_formula(&formula, &[], &locale) {
        return Some(expression);
    }
    let is_measure = attr_or_empty(&node.attributes, "role").to_lowercase() != "dimension";
    if !is_measure || !formula.contains("].[") {
        return None;
    }
    let mut expression = parse_localized_formula(&formula, sources, &locale)?;
    edit_fields(&mut expression, &|field| {
        if field["entity"] == owner {
            field["entity"] = json!("");
        }
    });
    (wrap(&mut expression) && nesting(&expression) <= MAX_NESTING).then_some(expression)
}

pub(super) fn sources(ast: &SourceAst) -> Vec<&str> {
    datasources(ast)
        .map(|source| source.name.as_str())
        .collect()
}

fn datasources(ast: &SourceAst) -> impl Iterator<Item = &SourceNode> {
    ast.root
        .children
        .iter()
        .filter(|node| node.kind == "datasource" && node.name != "Parameters")
}

struct Column<'a> {
    node: &'a SourceNode,
    name: String,
    title: String,
}

fn columns<'a>(ast: &'a SourceAst, source: &str) -> Vec<Column<'a>> {
    datasources(ast)
        .filter(|datasource| datasource.name == source)
        .flat_map(|datasource| &datasource.children)
        .filter(|node| {
            matches!(node.kind.as_str(), "field" | "calculation")
                && !node.attributes.get("security_policy").is_some_and(truthy)
        })
        .map(|node| {
            let name = logical_field_name(&node.name);
            let caption = attr_or_empty(&node.attributes, "caption");
            let title = match caption.trim() {
                "" => name.clone(),
                caption => caption.to_owned(),
            };
            Column { node, name, title }
        })
        .collect()
}

fn metric<'a>(model: &'a Value, entity: &str, name: &str) -> Option<&'a Value> {
    let qualified = format!("{entity}.{name}");
    [qualified.as_str(), name].into_iter().find_map(|name| {
        list(model, "metrics")
            .iter()
            .find(|metric| metric["name"] == name && metric["entity"] == entity)
    })
}

fn field<'a>(model: &'a Value, entity: &str, name: &str) -> Option<&'a Value> {
    list(model, "entities")
        .iter()
        .find(|item| item["name"] == entity)
        .and_then(|item| {
            list(item, "fields")
                .iter()
                .find(|field| field["name"] == name)
        })
}

struct Owner<'a> {
    model: &'a Value,
    entity: &'a str,
    remaining: &'a std::cell::Cell<usize>,
}

impl Owner<'_> {
    fn visit(&self, depth: usize) -> bool {
        if depth > MAX_NESTING || self.remaining.get() == 0 {
            return false;
        }
        self.remaining.set(self.remaining.get() - 1);
        true
    }

    fn metric(&self, name: &str) -> Option<&Value> {
        list(self.model, "metrics")
            .iter()
            .find(|metric| metric["name"] == name && metric["entity"] == self.entity)
    }

    fn is_row_level(&self, expression: &Value, depth: usize) -> bool {
        if !self.visit(depth) {
            return false;
        }
        let children = list(expression, "children");
        match text(expression, "kind") {
            "agg" | "lod" | "window" | "modify" => false,
            "field_ref" => {
                let owner = text(expression, "entity");
                (owner.is_empty() || owner == self.entity)
                    && field(self.model, self.entity, text(expression, "name")).is_some_and(
                        |field| {
                            field["expression"].is_null()
                                || self.is_row_level(&field["expression"], depth + 1)
                        },
                    )
            }
            "measure_ref" => self.metric(text(expression, "name")).is_some_and(|metric| {
                let body = &metric["expression"];
                body["kind"] == "agg"
                    && matches!(list(body, "children"), [row] if self.is_row_level(row, depth + 1))
                    && !text(body, "name").starts_with("count")
            }),
            _ => children
                .iter()
                .all(|child| self.is_row_level(child, depth + 1)),
        }
    }

    fn is_aggregated(&self, expression: &Value, depth: usize) -> bool {
        if !self.visit(depth) {
            return false;
        }
        let children = list(expression, "children");
        match text(expression, "kind") {
            "agg" => {
                let is_number = !matches!(text(expression, "name"), "min" | "max")
                    || fields(expression)
                        .iter()
                        .all(|field| !TEXT_TYPES.contains(&text(field, "data_type")));
                is_number
                    && children
                        .iter()
                        .all(|child| self.is_row_level(child, depth + 1))
            }
            "measure_ref" => self
                .metric(text(expression, "name"))
                .is_some_and(|metric| self.is_aggregated(&metric["expression"], depth + 1)),
            "field_ref" | "lod" | "window" | "modify" | "set_membership" | "lookup_map" => false,
            _ => children
                .iter()
                .all(|child| self.is_aggregated(child, depth + 1)),
        }
    }
}

struct Pill {
    source: String,
    prefixes: Vec<String>,
    name: String,
}

fn declares(ast: &SourceAst, source: &str, name: &str) -> bool {
    datasources(ast)
        .filter(|datasource| datasource.name == source)
        .flat_map(|datasource| &datasource.children)
        .any(|node| {
            matches!(node.kind.as_str(), "field" | "calculation")
                && logical_field_name(&node.name) == name
        })
}

fn instance(ast: &SourceAst, source: &str, field: &str) -> Option<(Vec<String>, String)> {
    let parts: Vec<&str> = field.split(':').collect();
    let kind = (2..parts.len())
        .rev()
        .find(|index| matches!(parts[*index].to_lowercase().as_str(), "nk" | "ok" | "qk"))?;
    let start = if kind == 2 {
        1
    } else {
        (1..kind)
            .find(|start| declares(ast, source, &parts[*start..kind].join(":")))
            .unwrap_or_else(|| name_start(&parts, kind))
    };
    let prefixes = parts[..start].iter().map(|part| part.to_lowercase());
    Some((prefixes.collect(), parts[start..kind].join(":")))
}

fn placed_name(ast: &SourceAst, source: &str, reference: &str) -> String {
    let tail = reference
        .rsplit_once("].[")
        .map_or(reference, |(_, tail)| tail)
        .trim_matches(['[', ']']);
    instance(ast, source, tail).map_or_else(|| logical_field_name(reference), |(_, name)| name)
}

fn pill(ast: &SourceAst, reference: &str) -> Option<Pill> {
    let (source, field) = reference
        .strip_prefix('[')?
        .strip_suffix(']')?
        .split_once("].[")?;
    let (prefixes, name) =
        instance(ast, source, field).unwrap_or_else(|| (Vec::new(), field.to_owned()));
    Some(Pill {
        source: source.to_owned(),
        prefixes,
        name,
    })
}

fn operation(prefix: &str) -> Option<&'static str> {
    Some(match prefix {
        "sum" => "sum",
        "avg" => "avg",
        "min" => "min",
        "max" => "max",
        "med" | "median" => "median",
        "cnt" | "count" => "count",
        "cntd" | "ctd" => "count_distinct",
        _ => return None,
    })
}

fn is_measure_pill(pill: &Pill) -> bool {
    match pill.prefixes.as_slice() {
        [prefix] => {
            operation(prefix).is_some()
                || matches!(prefix.as_str(), "usr" | "std" | "stp" | "var" | "vrp")
                || prefix
                    .strip_prefix('p')
                    .is_some_and(|rank| rank.parse::<u8>().is_ok())
        }
        prefixes => prefixes.len() > 1,
    }
}

fn column_ref(entity: &str, name: &str, data_type: &str) -> Value {
    let mut column = expression("field_ref", name, entity, Vec::new());
    column["data_type"] = json!(data_type);
    column
}

fn year(column: &Value) -> Value {
    expression("func", "year", "", vec![column.clone()])
}

fn has_same_shape(left: &Value, right: &Value) -> bool {
    ["kind", "name", "op", "value"]
        .iter()
        .all(|key| left[*key] == right[*key])
        && list(left, "children").len() == list(right, "children").len()
        && list(left, "children")
            .iter()
            .zip(list(right, "children"))
            .all(|(left, right)| has_same_shape(left, right))
}

struct Link {
    left: Value,
    right: Value,
    read: Value,
}

impl Link {
    fn plain(left: Value, read: Value) -> Self {
        Self {
            left,
            right: read.clone(),
            read,
        }
    }

    fn is_placed(&self, placed: &[(String, String)]) -> bool {
        placed
            .iter()
            .any(|(prefix, field)| self.reads(prefix, field))
    }

    fn reads(&self, prefix: &str, name: &str) -> bool {
        match text(&self.left, "kind") {
            "func" => prefix == "yr" && text(&self.left["children"][0], "name") == name,
            _ => prefix == "none" && text(&self.left, "name") == name,
        }
    }
}

fn aliases(ast: &SourceAst, source: &str, name: &str) -> Vec<(Value, Value)> {
    columns(ast, source)
        .into_iter()
        .find(|column| column.name == name)
        .map(|column| {
            items(&column.node.attributes, "aliases")
                .iter()
                .map(|alias| (alias[0].clone(), alias[1].clone()))
                .collect()
        })
        .unwrap_or_default()
}

fn literal(value: Value) -> Value {
    let data_type = if value.is_null() { "unknown" } else { "string" };
    let mut literal = expression("literal", "", "", Vec::new());
    literal["value"] = value;
    literal["data_type"] = json!(data_type);
    literal
}

fn shown_as(value: &Value, aliases: &[(Value, Value)]) -> Value {
    aliases
        .iter()
        .find(|(key, _)| key == value)
        .map_or_else(|| value.clone(), |(_, label)| label.clone())
}

fn matched(read: &Value, from: &[(Value, Value)], to: &[(Value, Value)]) -> Value {
    let choice = expression("conditional", "", "", Vec::new());
    let mut seen: Vec<&Value> = Vec::new();
    let mut hidden = Vec::new();
    let mut tests = Vec::new();
    let mut sources = Vec::new();
    let values = to.iter().map(|(key, _)| key);
    for value in values.chain(from.iter().flat_map(|(key, label)| [key, label])) {
        if seen.contains(&value) {
            continue;
        }
        seen.push(value);
        let shown = shown_as(value, to);
        let source = match from.iter().find(|(_, label)| *label == shown) {
            Some((key, _)) => key.clone(),
            None if from.iter().any(|(key, _)| *key == shown) => Value::Null,
            None => shown,
        };
        if source != *value {
            let mut test = expression("binary", "", "", vec![read.clone(), literal(value.clone())]);
            test["op"] = json!("eq");
            test["data_type"] = json!("boolean");
            if source.is_null() {
                hidden.push(test);
            } else {
                tests.push(test);
                sources.push(literal(source));
            }
        }
    }
    let mut rest = read.clone();
    if !hidden.is_empty() {
        rest = with_children(&choice, vec![any_of(&hidden), literal(Value::Null), rest]);
    }
    tests.reverse();
    sources.reverse();
    sources.push(rest);
    first_match(&choice, &tests, &sources)
}

struct Linker<'a> {
    ast: &'a SourceAst,
    model: &'a Value,
    known: HashMap<(String, String), Vec<Link>>,
}

impl<'a> Linker<'a> {
    fn new(ast: &'a SourceAst, model: &'a Value) -> Self {
        Self {
            ast,
            model,
            known: HashMap::new(),
        }
    }

    fn links(&mut self, primary: &str, secondary: &str) -> &[Link] {
        let key = (primary.to_owned(), secondary.to_owned());
        if !self.known.contains_key(&key) {
            let links = self.read(primary, secondary);
            self.known.insert(key.clone(), links);
        }
        &self.known[&key]
    }

    fn conditions(&mut self, primary: &str, secondary: &str) -> Vec<Value> {
        self.links(primary, secondary)
            .iter()
            .map(|found| {
                let sides = vec![found.left.clone(), found.right.clone()];
                let mut link = expression("binary", "", "", sides);
                link["op"] = json!("eq");
                link["data_type"] = json!("boolean");
                link
            })
            .collect()
    }

    fn read(&self, primary: &str, secondary: &str) -> Vec<Link> {
        let mut links = Vec::new();
        let mut explicit = self.pairs(primary, secondary);
        if explicit.is_empty() {
            for (left, right) in self.same_names(primary, secondary) {
                self.link((primary, &left), (secondary, &right), &[], &mut links);
            }
        }
        explicit.retain(|(left, right)| left.prefixes == right.prefixes);
        for (left, right) in &explicit {
            self.link(
                (primary, &left.name),
                (secondary, &right.name),
                &left.prefixes,
                &mut links,
            );
        }
        links
    }

    fn pairs(&self, primary: &str, secondary: &str) -> Vec<(Pill, Pill)> {
        items(&self.ast.root.attributes, "blend_links")
            .iter()
            .flat_map(|link| list(link, "fields"))
            .filter_map(|pair| {
                let left = pill(self.ast, pair[0].as_str()?)?;
                let right = pill(self.ast, pair[1].as_str()?)?;
                if left.source == primary && right.source == secondary {
                    Some((left, right))
                } else if left.source == secondary && right.source == primary {
                    Some((right, left))
                } else {
                    None
                }
            })
            .collect()
    }

    fn same_names(&self, primary: &str, secondary: &str) -> Vec<(String, String)> {
        let dimensions = |source: &str| {
            let mut found: Vec<Column<'_>> = columns(self.ast, source);
            found.retain(|column| {
                attr_or_empty(&column.node.attributes, "role").to_lowercase() != "measure"
            });
            found
        };
        let (left, right) = (dimensions(primary), dimensions(secondary));
        let only = |columns: &[Column<'_>], title: &str| {
            let mut named = columns.iter().filter(|column| column.title == title);
            let first = named.next().map(|column| column.name.clone());
            first.filter(|_| named.next().is_none())
        };
        left.iter()
            .filter_map(|column| Some((only(&left, &column.title)?, only(&right, &column.title)?)))
            .collect()
    }

    fn link(
        &self,
        (primary, left): (&str, &str),
        (secondary, right): (&str, &str),
        prefixes: &[String],
        links: &mut Vec<Link>,
    ) {
        let (Some(from), Some(to)) = (
            field(self.model, primary, left),
            field(self.model, secondary, right),
        ) else {
            return;
        };
        let source = column_ref(primary, left, text(from, "data_type"));
        let target = column_ref(secondary, right, text(to, "data_type"));
        let is_date = matches!(text(from, "data_type"), "date" | "datetime");
        let mut found = Vec::new();
        let is_whole = prefixes.is_empty() || prefixes == ["none"];
        if is_whole {
            let ours = aliases(self.ast, primary, left);
            let theirs = aliases(self.ast, secondary, right);
            let is_text = [from, to]
                .iter()
                .all(|field| text(field, "data_type") == "string");
            if !is_text && !(ours.is_empty() && theirs.is_empty()) {
                return;
            }
            found.push(Link {
                right: matched(&target, &ours, &theirs),
                ..Link::plain(source.clone(), target.clone())
            });
        }
        if is_date && (is_whole || prefixes == ["yr"]) {
            found.push(Link::plain(year(&source), year(&target)));
        }
        if is_date && is_whole {
            found.extend(self.date_parts(primary, left, &target));
        }
        for link in found {
            if links.iter().all(|known| known.left != link.left) {
                links.push(link);
            }
        }
    }

    fn date_parts(&self, primary: &str, base: &str, target: &Value) -> Vec<Link> {
        let part = format!("{base} (");
        list(self.model, "entities")
            .iter()
            .filter(|entity| entity["name"] == primary)
            .flat_map(|entity| list(entity, "fields"))
            .filter(|field| {
                let read = fields(&field["expression"]);
                text(field, "name").starts_with(&part)
                    && field["expression"]["kind"] == "func"
                    && !read.is_empty()
                    && read.iter().all(|read| read["name"] == base)
            })
            .map(|field| {
                let mut moved = field["expression"].clone();
                edit_fields(&mut moved, &|read| *read = target.clone());
                let name = text(field, "name");
                Link::plain(column_ref(primary, name, text(field, "data_type")), moved)
            })
            .collect()
    }

    fn is_active(&mut self, primary: &str, link: &Pill, placed: &[(String, String)]) -> bool {
        let column = field(self.model, &link.source, &link.name);
        let mut shapes = vec![expression("field_ref", &link.name, "", Vec::new())];
        if link.prefixes == ["yr"] {
            shapes = vec![year(&shapes[0])];
        } else if let Some(column) = column.filter(|column| !column["expression"].is_null()) {
            shapes.push(column["expression"].clone());
        }
        self.links(primary, &link.source)
            .iter()
            .filter(|known| {
                shapes
                    .iter()
                    .any(|shape| has_same_shape(shape, &known.read))
            })
            .any(|known| known.is_placed(placed))
    }

    fn is_exact(&mut self, primary: &str, secondary: &str, placed: &[(String, String)]) -> bool {
        let pairs = self.pairs(primary, secondary);
        let mut wanted: Vec<(String, String)> = pairs
            .into_iter()
            .map(|(left, _)| {
                let prefix = left.prefixes.first().map_or("none", String::as_str);
                (prefix.to_owned(), left.name)
            })
            .collect();
        if wanted.is_empty() {
            let shared = self.same_names(primary, secondary).into_iter();
            wanted.extend(shared.map(|(left, _)| ("none".to_owned(), left)));
        }
        wanted.retain(|pill| placed.contains(pill));
        let links = self.links(primary, secondary);
        (placed.is_empty() || !links.is_empty())
            && wanted
                .iter()
                .all(|(prefix, name)| links.iter().any(|link| link.reads(prefix, name)))
    }
}

fn complete(expression: &mut Value, owner: &str, linker: &mut Linker<'_>) {
    if !is_blend(expression) {
        for child in expression["children"].as_array_mut().into_iter().flatten() {
            complete(child, owner, linker);
        }
        return;
    }
    let entity = text(expression, "entity").to_owned();
    let links = linker.conditions(owner, &entity);
    if let Some(children) = expression["children"].as_array_mut() {
        children.extend(links);
    }
}

pub(super) fn link_calculations(ast: &SourceAst, model: &mut Value) {
    if blended_metrics(model).is_empty() {
        return;
    }
    let known = model.clone();
    let mut linker = Linker::new(ast, &known);
    for metric in model["metrics"].as_array_mut().into_iter().flatten() {
        let owner = text(metric, "entity").to_owned();
        complete(&mut metric["expression"], &owner, &mut linker);
    }
}

pub(super) type Blended = HashMap<String, BTreeSet<String>>;

pub(super) fn blended_metrics(model: &Value) -> Blended {
    let mut blended = Blended::new();
    let mut readers: HashMap<&str, Vec<&str>> = HashMap::new();
    for metric in list(model, "metrics") {
        let name = text(metric, "name");
        let mut found = BTreeSet::new();
        walk(&metric["expression"], &mut |node| {
            if is_blend(node) {
                found.insert(text(node, "entity").to_owned());
            } else if node["kind"] == "measure_ref" {
                readers.entry(text(node, "name")).or_default().push(name);
            }
        });
        if !found.is_empty() {
            blended.insert(name.to_owned(), found);
        }
    }
    let mut pending: Vec<String> = blended.keys().cloned().collect();
    while let Some(name) = pending.pop() {
        let entities = blended[&name].clone();
        for reader in readers.get(name.as_str()).into_iter().flatten() {
            let known = blended.entry((*reader).to_owned()).or_default();
            if !entities.is_subset(known) {
                known.extend(entities.iter().cloned());
                pending.push((*reader).to_owned());
            }
        }
    }
    blended
}

pub(super) fn queried_blends(query: &Value, blended: &Blended) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    for item in list(query, "select") {
        walk(&item["expression"], &mut |node| {
            if node["kind"] == "measure_ref"
                && let Some(entities) = blended.get(text(node, "name"))
            {
                found.extend(entities.iter().cloned());
            }
        });
    }
    found
}

struct Sheet {
    primary: String,
    is_disaggregated: bool,
    blended: BTreeSet<String>,
    dimensions: Vec<(String, String)>,
    measures: HashSet<String>,
    unavailable: Option<&'static str>,
}

struct Lowering<'a> {
    remaining: std::cell::Cell<usize>,
    linker: Linker<'a>,
    blended: Blended,
    used: HashSet<String>,
    metrics: Vec<Value>,
    columns: Vec<(String, SourceNode)>,
    made: HashMap<(String, String), Option<String>>,
}

impl Lowering<'_> {
    fn secondary(&self, reference: &str, sheet: &Sheet) -> Option<Pill> {
        pill(self.linker.ast, reference)
            .filter(|pill| pill.source != sheet.primary && pill.source != "Parameters")
    }

    fn metric(&mut self, primary: &str, reference: &str, pill: &Pill) -> Option<String> {
        let key = (primary.to_owned(), reference.to_owned());
        if let Some(known) = self.made.get(&key) {
            return known.clone();
        }
        let made = self.build(primary, pill);
        self.made.insert(key, made.clone());
        made
    }

    fn body(&self, pill: &Pill) -> Option<(Value, &'static str)> {
        let [prefix] = pill.prefixes.as_slice() else {
            return None;
        };
        let model = self.linker.model;
        let source = pill.source.as_str();
        let owner = Owner {
            model,
            entity: source,
            remaining: &self.remaining,
        };
        let metric = metric(model, source, &pill.name);
        let number = |data_type: &str| match data_type {
            "integer" => Some("integer"),
            data_type if TEXT_TYPES.contains(&data_type) => None,
            _ => Some("decimal"),
        };
        let own = |metric: &Value| {
            let name = text(metric, "name");
            Some((
                expression("measure_ref", name, "", Vec::new()),
                number(text(metric, "data_type"))?,
            ))
        };
        let (body, data_type) = if prefix == "usr" {
            own(metric?)?
        } else {
            let operation = operation(prefix)?;
            let (body, data_type) = if let Some(field) = field(model, source, &pill.name) {
                let data_type = text(field, "data_type");
                let column = column_ref(source, &pill.name, data_type);
                (expression("agg", operation, "", vec![column]), data_type)
            } else {
                let metric = metric?;
                let mut body = metric["expression"].clone();
                let is_rows = body["kind"] == "agg"
                    && matches!(list(&body, "children"), [row] if owner.is_row_level(row, 0));
                if is_rows {
                    body["name"] = json!(operation);
                    edit_fields(&mut body, &|field| field["entity"] = json!(source));
                    (body, text(metric, "data_type"))
                } else if operation == "sum" {
                    own(metric)?
                } else {
                    return None;
                }
            };
            let data_type = match operation {
                "count" | "count_distinct" => "integer",
                "avg" | "median" => "decimal",
                _ => number(data_type)?,
            };
            (body, data_type)
        };
        owner.is_aggregated(&body, 0).then_some((body, data_type))
    }

    fn build(&mut self, primary: &str, pill: &Pill) -> Option<String> {
        let (body, data_type) = self.body(pill)?;
        let ast = self.linker.ast;
        let source = datasources(ast).find(|source| source.name == pill.source)?;
        let label = match attr_or_empty(&source.attributes, "caption").trim() {
            "" => source.name.clone(),
            caption => caption.to_owned(),
        };
        let column = columns(ast, &pill.source)
            .into_iter()
            .find(|column| column.name == pill.name)?;
        let detail = match pill.prefixes[0].as_str() {
            "usr" | "sum" => label,
            prefix => format!("{label}, {}", operation(prefix).unwrap_or(prefix)),
        };
        let base = format!("{} ({detail})", column.title).replace(['[', ']', ':', '.'], " ");
        let mut name = base.clone();
        let mut index = 1;
        while !self.used.insert(name.clone()) {
            index += 1;
            name = format!("{base} {index}");
        }
        let is_taken = columns(ast, primary)
            .iter()
            .any(|known| known.title == column.title || known.name == column.title)
            || self.columns.iter().any(|(owner, known)| {
                owner == primary && known.attributes.get("caption") == Some(&json!(column.title))
            });
        let title = if is_taken { &name } else { &column.title };
        let description = if is_taken { "" } else { title.as_str() };
        let mut children = vec![body];
        children.extend(self.linker.conditions(primary, &pill.source));
        self.metrics.push(json!({
            "name": name,
            "expression": expression("modify", "blend", &pill.source, children),
            "entity": primary,
            "data_type": data_type,
            "format_string": "",
            "description": description,
            "hidden": false,
        }));
        self.blended
            .insert(name.clone(), BTreeSet::from([pill.source.clone()]));
        let mut node = column.node.clone();
        node.node_id = format!("{}:{name}", node.node_id);
        node.kind = "field".into();
        node.origin_tag = "column".into();
        node.name = format!("[{name}]");
        node.raw_payload = None;
        node.children = Vec::new();
        let format = node.attributes.get("default-format").cloned();
        node.attributes = serde_json::Map::new();
        node.attributes.insert("caption".into(), json!(title));
        node.attributes.insert("role".into(), json!("measure"));
        node.attributes.insert("datatype".into(), json!("real"));
        if let Some(format) = format.filter(|_| !counts(&pill.prefixes[0])) {
            node.attributes.insert("default-format".into(), format);
        }
        self.columns.push((primary.to_owned(), node));
        Some(name)
    }

    fn note(&self, reference: &str, sheet: &mut Sheet) {
        let name = placed_name(self.linker.ast, &sheet.primary, reference);
        if let Some(metric) = metric(self.linker.model, &sheet.primary, &name)
            && let Some(entities) = self.blended.get(text(metric, "name"))
        {
            sheet.blended.extend(entities.iter().cloned());
        }
    }

    fn lower(&mut self, reference: &str, sheet: &mut Sheet) -> Option<String> {
        let Some(pill) = self.secondary(reference, sheet) else {
            self.note(reference, sheet);
            return None;
        };
        if !is_measure_pill(&pill) || sheet.is_disaggregated {
            return None;
        }
        let name = self.metric(&sheet.primary, reference, &pill)?;
        sheet.blended.insert(pill.source);
        Some(format!("usr:{name}:qk"))
    }

    fn place(&mut self, pills: &mut Value, sheet: &mut Sheet, is_grouped: bool) {
        for item in pills.as_array_mut().into_iter().flatten() {
            let Some(reference) = item.as_str().map(str::to_owned) else {
                continue;
            };
            if let Some(name) = self.lower(&reference, sheet) {
                sheet.measures.insert(reference);
                *item = json!(name);
            } else if let Some(pill) = self.secondary(&reference, sheet) {
                sheet.unavailable.get_or_insert(if is_measure_pill(&pill) {
                    SECONDARY_MEASURE
                } else {
                    SECONDARY_DIMENSION
                });
            } else if is_grouped
                && let Some((prefix @ ("none" | "yr"), _)) = reference.split_once(':')
            {
                let name = placed_name(self.linker.ast, &sheet.primary, &reference);
                sheet.dimensions.push((prefix.to_owned(), name));
            }
        }
    }

    fn list_measures(&mut self, pills: &mut Value, sheet: &mut Sheet) {
        let Some(items) = pills.as_array_mut() else {
            return;
        };
        for item in std::mem::take(items) {
            let reference = item.as_str().unwrap_or("").to_owned();
            let is_placed_count = sheet.measures.contains(&reference)
                && self.secondary(&reference, sheet).is_some_and(|pill| {
                    metric(self.linker.model, &pill.source, &pill.name).is_none()
                });
            if is_placed_count {
                continue;
            }
            items.push(match self.lower(&reference, sheet) {
                Some(name) => json!(format!("[{}].[{name}]", sheet.primary)),
                None => item,
            });
        }
    }

    fn place_layer(&mut self, layer: &mut Value, sheet: &mut Sheet) {
        if let Some(encodings) = layer.get_mut("encodings").and_then(Value::as_object_mut) {
            for pills in encodings.values_mut() {
                self.place(pills, sheet, false);
            }
        }
        for key in ["axis", "target"] {
            if let Some(reference) = layer.get_mut(key) {
                let mut pill = Value::Array(vec![reference.take()]);
                self.place(&mut pill, sheet, false);
                *reference = pill[0].take();
            }
        }
    }

    fn rename(&self, item: Option<&mut Value>, sheet: &Sheet) {
        let Some(item) = item else {
            return;
        };
        let key = (
            sheet.primary.clone(),
            item.as_str().unwrap_or("").to_owned(),
        );
        if let Some(Some(name)) = self.made.get(&key) {
            *item = json!(format!("[{}].[usr:{name}:qk]", sheet.primary));
        }
    }

    fn sheet(&mut self, node: &mut SourceNode) {
        let Some(blend) = node.attributes.get("blend").cloned() else {
            return;
        };
        let primary = text(&blend, "primary").to_owned();
        let mut sheet = Sheet {
            is_disaggregated: node.has_truthy("disaggregated"),
            primary,
            blended: BTreeSet::new(),
            dimensions: Vec::new(),
            measures: HashSet::new(),
            unavailable: None,
        };
        for key in ["rows", "columns", "unread_pills"] {
            if let Some(pills) = node.attributes.get_mut(key) {
                self.place(pills, &mut sheet, key != "unread_pills");
            }
        }
        if let Some(encodings) = node
            .attributes
            .get_mut("encodings")
            .and_then(Value::as_object_mut)
        {
            for pills in encodings.values_mut() {
                self.place(pills, &mut sheet, true);
            }
        }
        if let Some(pills) = node.attributes.get_mut("measure_values") {
            self.list_measures(pills, &mut sheet);
        }
        for layer in node
            .attributes
            .get_mut("panes")
            .and_then(|panes| panes.get_mut("layers"))
            .and_then(Value::as_array_mut)
            .into_iter()
            .flatten()
        {
            self.place_layer(layer, &mut sheet);
        }
        for filter in node.children.iter_mut().filter(|n| n.kind == "filter") {
            if logical_field_name(&filter.name) != "Measure Names" {
                continue;
            }
            for item in filter
                .attributes
                .get_mut("values")
                .and_then(Value::as_array_mut)
                .into_iter()
                .flatten()
            {
                let reference = item.as_str().unwrap_or("").to_owned();
                if let Some(name) = self.lower(&reference, &mut sheet) {
                    *item = json!(format!("[{}].[{name}]", sheet.primary));
                } else if self.secondary(&reference, &sheet).is_some() {
                    sheet.unavailable.get_or_insert(SECONDARY_MEASURE);
                }
            }
        }
        for sort in node
            .attributes
            .get_mut("sorts")
            .and_then(Value::as_array_mut)
            .into_iter()
            .flatten()
        {
            let reference = text(sort, "using").to_owned();
            if let Some(name) = self.lower(&reference, &mut sheet) {
                sort["using"] = json!(format!("[{}].[{name}]", sheet.primary));
            }
        }
        for format in node
            .attributes
            .get_mut("formats")
            .and_then(Value::as_array_mut)
            .into_iter()
            .flatten()
        {
            self.rename(format.get_mut("field"), &sheet);
        }
        for pane in node.children.iter_mut().filter(|n| n.kind == "visual") {
            for axis in ["x-axis-name", "y-axis-name"] {
                self.rename(pane.attributes.get_mut(axis), &sheet);
            }
        }
        for reference in list(&blend, "unplaced").iter().filter_map(Value::as_str) {
            if let Some(link) = pill(self.linker.ast, reference)
                && sheet.blended.contains(&link.source)
                && !self
                    .linker
                    .is_active(&sheet.primary, &link, &sheet.dimensions)
            {
                sheet.unavailable.get_or_insert(UNPLACED_LINK);
            }
        }
        for source in &sheet.blended {
            if !self
                .linker
                .is_exact(&sheet.primary, source, &sheet.dimensions)
            {
                sheet.unavailable.get_or_insert(UNLINKED);
            }
        }
        let mut sources = vec![json!(sheet.primary)];
        sources.extend(
            items(&node.attributes, "datasources")
                .iter()
                .filter(|name| *name == "Parameters")
                .cloned(),
        );
        node.attributes.insert("datasources".into(), json!(sources));
        node.attributes
            .insert("blended_sources".into(), json!(sheet.blended));
        if let Some(reason) = sheet.unavailable {
            node.attributes
                .insert("blend_unavailable".into(), json!(reason));
        }
    }
}

fn counts(prefix: &str) -> bool {
    operation(prefix).is_some_and(|operation| operation.starts_with("count"))
}

pub(super) fn lower_sheets(ast: &SourceAst, model: &mut Value) -> Option<SourceAst> {
    let is_blended = |node: &SourceNode| node.attributes.contains_key("blend");
    if !ast.root.children.iter().any(is_blended) {
        return None;
    }
    let mut lowered = ast.clone();
    let known = model.clone();
    let names = |items: &Value, key: &str| -> Vec<String> {
        list(items, key)
            .iter()
            .map(|item| text(item, "name").to_owned())
            .collect()
    };
    let mut used: HashSet<String> = names(&known, "metrics").into_iter().collect();
    used.extend(names(&known, "parameters"));
    for entity in list(&known, "entities") {
        used.extend(names(entity, "fields"));
    }
    let mut lowering = Lowering {
        remaining: std::cell::Cell::new(100_000),
        linker: Linker::new(ast, &known),
        blended: blended_metrics(&known),
        used,
        metrics: Vec::new(),
        columns: Vec::new(),
        made: HashMap::new(),
    };
    for node in lowered
        .root
        .children
        .iter_mut()
        .filter(|n| n.kind == "page")
    {
        lowering.sheet(node);
    }
    if let Some(metrics) = model["metrics"].as_array_mut() {
        metrics.append(&mut lowering.metrics);
    }
    for (owner, column) in lowering.columns {
        if let Some(source) = lowered
            .root
            .children
            .iter_mut()
            .find(|node| node.kind == "datasource" && node.name == owner)
        {
            source.children.push(column);
        }
    }
    Some(lowered)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_references_share_the_blend_budget() {
        let leaf = expression("measure_ref", "Leaf", "", vec![]);
        let root = expression("binary", "", "", vec![leaf.clone(), leaf]);
        let model = json!({"metrics":[{"entity":"ds","name":"Leaf","expression":{"kind":"agg","name":"sum","children":[{"kind":"literal"}]}}]});
        let remaining = std::cell::Cell::new(13);
        let owner = Owner {
            model: &model,
            entity: "ds",
            remaining: &remaining,
        };
        assert!(owner.is_aggregated(&root, 0));
        assert!(!owner.is_aggregated(&root, 0));
        assert!(!owner.is_row_level(&json!({"kind":"literal"}), 0));
    }

    fn chosen(expression: &Value, read: &str) -> Value {
        let children = list(expression, "children");
        match text(expression, "kind") {
            "conditional" if chosen(&children[0], read) == true => chosen(&children[1], read),
            "conditional" => chosen(&children[2], read),
            "binary" if expression["op"] == "or" => {
                json!(children.iter().any(|test| chosen(test, read) == true))
            }
            "binary" => json!(children[1]["value"] == read),
            "field_ref" => json!(read),
            _ => expression["value"].clone(),
        }
    }

    #[test]
    fn many_aliases_stay_shallow_and_read_the_same_values() {
        let aliases = |key: &str| -> Vec<(Value, Value)> {
            (0..60)
                .map(|n| (json!(format!("{key}{n}")), json!(format!("Label {n}"))))
                .collect()
        };
        let read = column_ref("Targets", "Region", "string");
        let right = matched(&read, &aliases("ours"), &aliases("theirs"));
        assert!(nesting(&right) <= 20, "{}", nesting(&right));
        for n in [0, 1, 29, 30, 59] {
            let ours = json!(format!("ours{n}"));
            assert_eq!(chosen(&right, &format!("theirs{n}")), ours);
            assert_eq!(chosen(&right, &format!("Label {n}")), ours);
            assert_eq!(chosen(&right, &format!("ours{n}")), Value::Null);
        }
        assert_eq!(chosen(&right, "other"), "other");
        walk(&right, &mut |node| {
            if node["kind"] == "conditional" {
                let answers = &list(node, "children")[1..];
                let is_empty =
                    |answer: &Value| answer["kind"] == "literal" && answer["value"].is_null();
                assert!(!answers.iter().all(is_empty));
            }
        });
        assert_eq!(matched(&read, &[], &[]), read);
    }
}
