use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Value, json};

use crate::dataset::Datasets;
use crate::ir_compiler::{items, text};
use crate::notices::listed;
use crate::powerbi_runtime::warning;
use crate::related_tables::RelatedTable;
use crate::tableau_titles::FieldTitles;

const MAX_DEPTH: usize = 256;
const MAX_VISITS: usize = 1 << 23;
const MAX_OUTPUT: usize = 1 << 17;
const MIXED: &str = "a calculation adds up values that combine fields of two related tables";
const NESTED: &str = "a total inside another calculation adds up values of a related table";
const REPEATED: &str = "a related table has repeated rows that cannot be told apart";
const UNIDENTIFIED: &str = "the rows of a related table cannot be told apart";
const UNMATCHED: &str = "a sheet shows only a related table that has rows without a match";
const TOO_LARGE: &str =
    "a calculation that adds up values of a related table is too large to rewrite";
const REFUSED_SHEET: &str =
    "sheets that add up values of a related table that cannot be counted once are not shown";

type Tables = BTreeMap<String, Vec<RelatedTable>>;
type Outcome<T> = Result<T, &'static str>;

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Origin {
    Main,
    Related(String, usize),
    Total,
    Unknown,
}

impl Origin {
    fn is_related(&self) -> bool {
        matches!(self, Self::Related(..) | Self::Unknown)
    }
}

fn entity_or<'v>(expression: &'v Value, owner: &'v str) -> &'v str {
    match text(expression, "entity") {
        "" => owner,
        entity => entity,
    }
}

struct Model<'a> {
    tables: &'a Tables,
    metrics: BTreeMap<String, (String, Value)>,
    fields: BTreeMap<(String, String), Value>,
    origins: RefCell<BTreeMap<(String, usize, bool), BTreeSet<Origin>>>,
    related: RefCell<BTreeMap<(String, usize), bool>>,
    visits: Cell<usize>,
    output: Cell<usize>,
}

#[derive(Clone, Copy)]
struct Place<'a> {
    owner: &'a str,
    in_row: bool,
    in_total: bool,
    depth: usize,
}

impl<'a> Place<'a> {
    fn of(owner: &'a str) -> Self {
        Self {
            owner,
            in_row: false,
            in_total: false,
            depth: 0,
        }
    }

    fn row(owner: &'a str) -> Self {
        Self {
            in_row: true,
            ..Self::of(owner)
        }
    }

    fn deeper(self) -> Outcome<Self> {
        match self.depth < MAX_DEPTH {
            true => Ok(Self {
                depth: self.depth + 1,
                ..self
            }),
            false => Err(NESTED),
        }
    }
}

fn is_total(expression: &Value) -> bool {
    matches!(
        text(expression, "kind"),
        "agg" | "lod" | "window" | "modify"
    ) || items(expression, "children").iter().any(is_total)
}

fn with_children(expression: &Value, children: Vec<Value>) -> Value {
    let mut out = expression.clone();
    if !children.is_empty() {
        out["children"] = Value::Array(children);
    }
    out
}

fn node(kind: &str, name: &str, children: Vec<Value>) -> Value {
    json!({
        "children": children,
        "data_type": "unknown",
        "distinct": false,
        "entity": "",
        "kind": kind,
        "name": name,
        "op": "",
        "value": null,
    })
}

fn once_per_row(aggregate: &Value, argument: Value, key: &str) -> Value {
    let key = node("field_ref", key, Vec::new());
    let mut value = vec![argument];
    if text(&value[0], "kind") != "field_ref" {
        let mut is_present = node(
            "binary",
            "",
            vec![key.clone(), node("literal", "", Vec::new())],
        );
        is_present["op"] = "ne".into();
        is_present["data_type"] = "boolean".into();
        value.push(is_present);
    }
    let value = node("agg", "min", value);
    with_children(aggregate, vec![node("lod", "fixed", vec![value, key])])
}

impl<'a> Model<'a> {
    fn read(semantic_model: &Value, tables: &'a Tables) -> Self {
        let metrics = items(semantic_model, "metrics")
            .iter()
            .map(|metric| {
                (
                    text(metric, "name").to_owned(),
                    (
                        text(metric, "entity").to_owned(),
                        metric["expression"].clone(),
                    ),
                )
            })
            .collect();
        let mut fields = BTreeMap::new();
        for entity in items(semantic_model, "entities") {
            for field in items(entity, "fields") {
                if field["expression"].is_object() {
                    let name = (text(entity, "name"), text(field, "name"));
                    fields.insert(
                        (name.0.to_owned(), name.1.to_owned()),
                        field["expression"].clone(),
                    );
                }
            }
        }
        Self {
            tables,
            metrics,
            fields,
            origins: RefCell::default(),
            related: RefCell::default(),
            visits: Cell::new(MAX_VISITS),
            output: Cell::new(MAX_OUTPUT),
        }
    }

    fn visit(&self) -> bool {
        let remaining = self.visits.get().saturating_sub(1);
        self.visits.set(remaining);
        remaining > 0
    }

    fn produce(&self) -> bool {
        let remaining = self.output.get().saturating_sub(1);
        self.output.set(remaining);
        remaining > 0
    }

    fn measured(
        &self,
        key: String,
        owner: &str,
        expression: &Value,
        depth: usize,
        whole: bool,
        found: &mut BTreeSet<Origin>,
    ) {
        let key = (key, depth, whole);
        let cached = self.origins.borrow().get(&key).cloned();
        match cached {
            Some(origins) => found.extend(origins),
            None => {
                let mut origins = BTreeSet::new();
                self.origins(expression, owner, depth + 1, whole, &mut origins);
                found.extend(origins.iter().cloned());
                self.origins.borrow_mut().insert(key, origins);
            }
        }
    }

    fn adds(&self, key: String, owner: &str, expression: &Value, depth: usize) -> bool {
        let key = (key, depth);
        let cached = self.related.borrow().get(&key).copied();
        match cached {
            Some(found) => found,
            None => {
                let found = self.adds_related(expression, owner, depth + 1);
                self.related.borrow_mut().insert(key, found);
                found
            }
        }
    }

    fn row_value(&self, name: &str) -> Option<(&str, &Value)> {
        let (owner, expression) = self.metrics.get(name)?;
        let [value] = items(expression, "children") else {
            return None;
        };
        let is_plain = text(expression, "kind") == "agg"
            && matches!(
                text(expression, "name"),
                "sum" | "avg" | "min" | "max" | "median"
            );
        (is_plain && !is_total(value)).then_some((owner.as_str(), value))
    }

    fn origin(&self, owner: &str, field: &str) -> Origin {
        self.tables
            .get(owner)
            .and_then(|tables| tables.iter().position(|table| table.fields.contains(field)))
            .map_or(Origin::Main, |table| {
                Origin::Related(owner.to_owned(), table)
            })
    }

    fn field(
        &self,
        owner: &str,
        name: &str,
        depth: usize,
        whole: bool,
        found: &mut BTreeSet<Origin>,
    ) {
        let key = (owner.to_owned(), name.to_owned());
        match self.fields.get(&key) {
            Some(expression) => self.measured(
                format!("f\0{owner}\0{name}"),
                owner,
                expression,
                depth,
                whole,
                found,
            ),
            None => {
                found.insert(self.origin(owner, name));
            }
        }
    }

    fn origins(
        &self,
        expression: &Value,
        owner: &str,
        depth: usize,
        whole: bool,
        found: &mut BTreeSet<Origin>,
    ) {
        if depth > MAX_DEPTH || !self.visit() {
            found.insert(Origin::Unknown);
            return;
        }
        let name = text(expression, "name");
        let entity = entity_or(expression, owner);
        match text(expression, "kind") {
            "field_ref" => self.field(entity, name, depth, whole, found),
            "lookup_map" => self.field(owner, name, depth, whole, found),
            "set_membership" => {
                self.field(owner, text(expression, "entity"), depth, whole, found);
            }
            "measure_ref" if whole => {
                if let Some((owner, expression)) = self.metrics.get(name) {
                    self.measured(format!("m\0{name}"), owner, expression, depth, whole, found);
                }
            }
            "measure_ref" => match self.row_value(name) {
                Some((owner, value)) => {
                    self.measured(format!("m\0{name}"), owner, value, depth, whole, found)
                }
                None => {
                    found.insert(Origin::Total);
                }
            },
            "agg" | "lod" | "window" | "modify" if !whole => {
                found.insert(Origin::Total);
            }
            kind => {
                for child in items(expression, "children") {
                    self.origins(child, entity, depth + 1, whole, found);
                }
                if kind == "agg" && !reads_fields(expression) {
                    found.insert(Origin::Main);
                }
            }
        }
    }

    fn row_origins(&self, expression: &Value, owner: &str) -> BTreeSet<Origin> {
        let mut found = BTreeSet::new();
        self.origins(expression, owner, 0, false, &mut found);
        found
    }

    fn adds_related(&self, expression: &Value, owner: &str, depth: usize) -> bool {
        if depth > MAX_DEPTH || !self.visit() {
            return true;
        }
        let name = text(expression, "name");
        let entity = entity_or(expression, owner);
        match text(expression, "kind") {
            "measure_ref" => self
                .metrics
                .get(name)
                .is_some_and(|(owner, body)| self.adds(format!("m\0{name}"), owner, body, depth)),
            "field_ref" => self
                .fields
                .get(&(entity.to_owned(), name.to_owned()))
                .is_some_and(|body| self.adds(format!("f\0{entity}\0{name}"), entity, body, depth)),
            kind => {
                let children = items(expression, "children");
                let is_added = kind == "agg"
                    && counts_rows(name)
                    && children.first().is_some_and(|value| {
                        self.row_origins(value, entity)
                            .iter()
                            .any(Origin::is_related)
                    });
                is_added
                    || children
                        .iter()
                        .any(|child| self.adds_related(child, entity, depth + 1))
            }
        }
    }

    fn argument(&self, expression: &Value, depth: usize) -> Outcome<Value> {
        if depth > MAX_DEPTH {
            return Err(NESTED);
        }
        if !self.visit() || !self.produce() {
            return Err(TOO_LARGE);
        }
        if text(expression, "kind") == "measure_ref"
            && let Some((_, value)) = self.row_value(text(expression, "name"))
        {
            return self.argument(value, depth + 1);
        }
        let children = items(expression, "children")
            .iter()
            .map(|child| self.argument(child, depth + 1))
            .collect::<Outcome<_>>()?;
        Ok(with_children(expression, children))
    }

    fn rewrite(&self, expression: &mut Value, place: Place<'_>) -> Outcome<()> {
        if self.adds_related(expression, place.owner, 0) {
            *expression = self.rewritten(expression, place)?;
        }
        Ok(())
    }

    fn rewritten(&self, expression: &Value, place: Place<'_>) -> Outcome<Value> {
        let place = place.deeper()?;
        if !self.visit() {
            return Err(TOO_LARGE);
        }
        let kind = text(expression, "kind");
        let name = text(expression, "name");
        let children = items(expression, "children");
        if kind == "measure_ref" {
            if place.in_row
                && let Some((owner, value)) = self.row_value(name)
            {
                let origins = self.row_origins(value, owner);
                return match origins.iter().any(Origin::is_related) {
                    true => self.argument(value, place.depth),
                    false => Ok(expression.clone()),
                };
            }
            return match place.in_total && self.adds_related(expression, place.owner, 0) {
                true => Err(NESTED),
                false => Ok(expression.clone()),
            };
        }
        let mut inner = place;
        if kind == "agg" {
            inner.in_row = true;
            if counts_rows(name)
                && let Some(value) = children.first()
            {
                let owner = entity_or(expression, place.owner);
                let origins = self.row_origins(value, owner);
                if origins.iter().any(Origin::is_related) {
                    let mut origins = origins.into_iter();
                    let (Some(Origin::Related(source, at)), None, 1) =
                        (origins.next(), origins.next(), children.len())
                    else {
                        return Err(MIXED);
                    };
                    if source != owner {
                        return Err(MIXED);
                    }
                    let table = &self.tables[&source][at];
                    if place.in_total {
                        return Err(NESTED);
                    }
                    if table.is_repeated {
                        return Err(REPEATED);
                    }
                    let key = table.key.as_deref().ok_or(UNIDENTIFIED)?;
                    return Ok(once_per_row(expression, self.argument(value, 0)?, key));
                }
            }
        }
        if kind == "lod" || (kind == "modify" && name == "blend") {
            inner.in_total = true;
        }
        let entity = text(expression, "entity");
        if kind == "modify" && name == "blend" && !entity.is_empty() {
            inner.owner = entity;
        }
        let children = children
            .iter()
            .map(|child| self.rewritten(child, inner))
            .collect::<Outcome<_>>()?;
        Ok(with_children(expression, children))
    }
}

fn counts_rows(aggregate: &str) -> bool {
    !matches!(aggregate, "min" | "max" | "count_distinct")
}

fn reads_fields(expression: &Value) -> bool {
    matches!(
        text(expression, "kind"),
        "field_ref" | "measure_ref" | "lookup_map" | "set_membership"
    ) || items(expression, "children").iter().any(reads_fields)
}

#[derive(Default)]
struct Refused {
    metrics: BTreeMap<String, &'static str>,
    fields: BTreeMap<(String, String), &'static str>,
}

impl Refused {
    fn reason(&self, expression: &Value, owner: &str) -> Option<&'static str> {
        let name = text(expression, "name");
        let entity = entity_or(expression, owner);
        let found = match text(expression, "kind") {
            "measure_ref" => self.metrics.get(name),
            "field_ref" => self.fields.get(&(entity.to_owned(), name.to_owned())),
            "lookup_map" => self.fields.get(&(owner.to_owned(), name.to_owned())),
            _ => None,
        };
        found.copied().or_else(|| {
            items(expression, "children")
                .iter()
                .find_map(|child| self.reason(child, entity))
        })
    }

    fn spread(&mut self, rewritten: &Model<'_>) {
        loop {
            let metrics: Vec<_> = rewritten
                .metrics
                .iter()
                .filter(|(name, _)| !self.metrics.contains_key(*name))
                .filter_map(|(name, (owner, expression))| {
                    Some((name.clone(), self.reason(expression, owner)?))
                })
                .collect();
            let fields: Vec<_> = rewritten
                .fields
                .iter()
                .filter(|(name, _)| !self.fields.contains_key(*name))
                .filter_map(|(name, expression)| {
                    Some((name.clone(), self.reason(expression, &name.0)?))
                })
                .collect();
            if metrics.is_empty() && fields.is_empty() {
                return;
            }
            self.metrics.extend(metrics);
            self.fields.extend(fields);
        }
    }
}

fn rewrite_calculations(semantic_model: &mut Value, model: &Model<'_>) -> Refused {
    let mut refused = Refused::default();
    for metric in list_mut(semantic_model, "metrics") {
        let owner = text(metric, "entity").to_owned();
        let expression = metric.get_mut("expression");
        if let Some(Err(reason)) =
            expression.map(|expression| model.rewrite(expression, Place::of(&owner)))
        {
            refused
                .metrics
                .insert(text(metric, "name").to_owned(), reason);
        }
    }
    for entity in list_mut(semantic_model, "entities") {
        let owner = text(entity, "name").to_owned();
        for field in list_mut(entity, "fields") {
            if !field["expression"].is_object() {
                continue;
            }
            if let Err(reason) = model.rewrite(&mut field["expression"], Place::row(&owner)) {
                let name = (owner.clone(), text(field, "name").to_owned());
                refused.fields.insert(name, reason);
            }
        }
    }
    refused.spread(&Model::read(semantic_model, model.tables));
    if let Some(metrics) = semantic_model["metrics"].as_array_mut() {
        metrics.retain(|metric| !refused.metrics.contains_key(text(metric, "name")));
    }
    for entity in list_mut(semantic_model, "entities") {
        let owner = text(entity, "name").to_owned();
        if let Some(fields) = entity["fields"].as_array_mut() {
            fields.retain(|field| {
                let name = (owner.clone(), text(field, "name").to_owned());
                !refused.fields.contains_key(&name)
            });
        }
    }
    refused
}

fn list_mut<'v>(value: &'v mut Value, key: &str) -> impl Iterator<Item = &'v mut Value> {
    value
        .get_mut(key)
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
}

fn add_key_fields(semantic_model: &mut Value, tables: &Tables, datasets: &Datasets) {
    for entity in list_mut(semantic_model, "entities") {
        let owner = text(entity, "name").to_owned();
        let (Some(tables), Some(dataset)) = (tables.get(&owner), datasets.get(&owner)) else {
            continue;
        };
        for key in tables.iter().filter_map(|table| table.key.as_deref()) {
            let is_known = items(entity, "fields")
                .iter()
                .any(|field| text(field, "name") == key);
            let column = dataset.schema.iter().find(|column| column.name == key);
            let (false, Some(column)) = (is_known, column) else {
                continue;
            };
            let data_type = match column.data_type.as_str() {
                "int64" => "integer",
                "float64" => "decimal",
                "boolean" => "boolean",
                "date" => "date",
                "string" => "string",
                kind if kind.starts_with("timestamp") => "datetime",
                kind if kind.starts_with("decimal") => "decimal",
                _ => "unknown",
            };
            if let Some(fields) = entity["fields"].as_array_mut() {
                fields.push(json!({
                    "data_type": data_type,
                    "description": "",
                    "expression": null,
                    "hidden": true,
                    "is_key": false,
                    "name": key,
                    "nullable": true,
                    "source_column": key,
                }));
            }
        }
    }
}

fn query_expressions(query: &mut Value) -> impl Iterator<Item = &mut Value> {
    let mut found = Vec::new();
    if let Some(query) = query.as_object_mut() {
        for (section, value) in query {
            let entries = value.as_array_mut().into_iter().flatten();
            match section.as_str() {
                "group_by" => found.extend(entries),
                "select" | "filters" | "selections" | "sort_by" => {
                    found.extend(entries.filter_map(|entry| entry.get_mut("expression")));
                }
                _ => {}
            }
        }
    }
    found.into_iter()
}

fn rewrite_query(
    query: &mut Value,
    model: &Model<'_>,
    refused: &Refused,
) -> Outcome<BTreeSet<String>> {
    let owner = text(query, "from_datasource").to_owned();
    let mut origins = BTreeSet::new();
    for expression in query_expressions(query) {
        model.origins(expression, &owner, 0, true, &mut origins);
        model.rewrite(expression, Place::of(&owner))?;
        if let Some(reason) = refused.reason(expression, &owner) {
            return Err(reason);
        }
    }
    let related: Vec<_> = origins
        .iter()
        .filter_map(|origin| match origin {
            Origin::Related(source, table) => Some(&model.tables[source][*table]),
            _ => None,
        })
        .collect();
    let unmatched: BTreeSet<String> = related
        .iter()
        .filter(|table| table.is_unmatched)
        .map(|table| table.name.clone())
        .collect();
    if origins.contains(&Origin::Main) {
        return Ok(unmatched);
    }
    if !unmatched.is_empty() {
        return Err(UNMATCHED);
    }
    let filters = query.get_mut("filters").and_then(Value::as_array_mut);
    if let ([table], Some(filters)) = (related.as_slice(), filters)
        && let Some(key) = &table.key
    {
        filters.push(json!({
            "expression": node("field_ref", key, Vec::new()),
            "op": "ne",
            "values": [null],
        }));
    }
    Ok(unmatched)
}

pub(crate) struct Compiled<'a> {
    pub semantic_model: &'a mut Value,
    pub render_plan: &'a mut Value,
    pub presentation: &'a mut Value,
}

pub(crate) fn count_once(
    compiled: Compiled<'_>,
    tables: &Tables,
    datasets: &Datasets,
    titles: &FieldTitles,
) -> Vec<Value> {
    if tables.is_empty() {
        return Vec::new();
    }
    let Compiled {
        semantic_model,
        render_plan,
        presentation,
    } = compiled;
    let model = Model::read(semantic_model, tables);
    let refused = rewrite_calculations(semantic_model, &model);
    add_key_fields(semantic_model, tables, datasets);
    let mut names: BTreeMap<&str, BTreeSet<String>> = BTreeMap::new();
    for (name, reason) in &refused.metrics {
        names.entry(*reason).or_default().insert(titles.field(name));
    }
    for ((_, name), reason) in &refused.fields {
        names.entry(*reason).or_default().insert(titles.field(name));
    }
    let mut hidden = BTreeSet::new();
    let mut unmatched = BTreeSet::new();
    for visual in list_mut(render_plan, "visuals") {
        if !visual["query"].is_object() {
            continue;
        }
        match rewrite_query(&mut visual["query"], &model, &refused) {
            Ok(found) => unmatched.extend(found),
            Err(reason) => {
                let title = match text(visual, "title") {
                    "" => text(visual, "name"),
                    title => title,
                };
                names.entry(reason).or_default().insert(title.to_owned());
                hidden.insert(text(visual, "name").to_owned());
                visual["query"] = Value::Null;
            }
        }
    }
    for page in list_mut(presentation, "pages") {
        for visual in list_mut(page, "visuals") {
            if hidden.contains(text(visual, "visual_id")) {
                visual["bindings"] = json!([]);
                visual["properties"]["query_unavailable_reason"] = REFUSED_SHEET.into();
            }
        }
    }
    let mut messages: Vec<String> = names
        .iter()
        .map(|(reason, names)| {
            let names: Vec<_> = names.iter().map(String::as_str).collect();
            format!("Not migrated from Tableau: {reason} ({}).", listed(&names))
        })
        .collect();
    if !unmatched.is_empty() {
        let names: Vec<_> = unmatched.iter().map(String::as_str).collect();
        messages.push(format!(
            "Not migrated from Tableau: rows of related tables without a match in the main table ({}).",
            listed(&names)
        ));
    }
    messages
        .into_iter()
        .map(|message| warning("TABLEAU_FEATURE_NOT_MIGRATED", message))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dataset::{DatasetColumn, MaterializedDataset};
    use crate::related_tables;
    use crate::source_ast::{SourceAst, SourceNode};

    const WORKBOOK: &str = r#"<workbook><datasources><datasource name='ds'><connection class='federated'><cols><map key='[Región]' value='[Ventas].[Región]'/><map key='[Monto]' value='[Ventas].[Monto]'/><map key='[Región (Metas)]' value='[Metas].[Región]'/><map key='[Meta]' value='[Metas].[Meta]'/><map key='[Región (Año)]' value='[Año].[Región]'/><map key='[Cuota]' value='[Año].[Cuota]'/></cols></connection><object-graph><objects><object id='V_1'><properties context=''><relation name='Ventas' type='table'/></properties></object><object id='M_2'><properties context=''><relation name='Metas' type='table'/></properties></object><object id='A_3'><properties context=''><relation name='Año' type='table'/></properties></object></objects><relationships><relationship><expression op='='><expression op='[Región]'/><expression op='[Región (Metas)]'/></expression><first-end-point object-id='V_1'/><second-end-point object-id='M_2'/></relationship><relationship><expression op='='><expression op='[Región (Año)]'/><expression op='[Región]'/></expression><first-end-point object-id='A_3'/><second-end-point object-id='V_1'/></relationship></relationships></object-graph></datasource></datasources></workbook>"#;
    const MODEL: &str = r#"{"metrics":[{"name":"Monto","entity":"ds","expression":{"kind":"agg","name":"sum","children":[{"kind":"field_ref","name":"Monto"}]}},{"name":"Meta","entity":"ds","expression":{"kind":"agg","name":"sum","children":[{"kind":"field_ref","name":"Meta"}]}},{"name":"Promedio","entity":"ds","expression":{"kind":"agg","name":"avg","children":[{"kind":"field_ref","name":"Meta"}]}},{"name":"Mediana","entity":"ds","expression":{"kind":"agg","name":"median","children":[{"kind":"field_ref","name":"Meta"}]}},{"name":"Cuenta","entity":"ds","expression":{"kind":"agg","name":"count","children":[{"kind":"field_ref","name":"Meta"}]}},{"name":"Máximo","entity":"ds","expression":{"kind":"agg","name":"max","children":[{"kind":"measure_ref","name":"Meta"}]}},{"name":"Distintas","entity":"ds","expression":{"kind":"agg","name":"count_distinct","children":[{"kind":"field_ref","name":"Meta"}]}},{"name":"Cumple","entity":"ds","expression":{"kind":"binary","op":"ge","children":[{"kind":"agg","name":"sum","children":[{"kind":"measure_ref","name":"Monto"}]},{"kind":"agg","name":"sum","children":[{"kind":"measure_ref","name":"Meta"}]}]}},{"name":"Doble","entity":"ds","expression":{"kind":"agg","name":"sum","children":[{"kind":"binary","op":"mul","children":[{"kind":"measure_ref","name":"Meta"},{"kind":"literal","value":2}]}]}},{"name":"Mezcla","entity":"ds","expression":{"kind":"agg","name":"sum","children":[{"kind":"binary","op":"mul","children":[{"kind":"field_ref","name":"Meta"},{"kind":"field_ref","name":"Monto"}]}]}},{"name":"Cuota","entity":"ds","expression":{"kind":"agg","name":"sum","children":[{"kind":"field_ref","name":"Cuota"}]}},{"name":"Usa Cuota","entity":"ds","expression":{"kind":"binary","op":"div","children":[{"kind":"measure_ref","name":"Monto"},{"kind":"measure_ref","name":"Cuota"}]}},{"name":"Fijo","entity":"ds","expression":{"kind":"lod","name":"fixed","children":[{"kind":"agg","name":"sum","children":[{"kind":"field_ref","name":"Meta"}]},{"kind":"field_ref","name":"Región"}]}}],"entities":[{"name":"ds","fields":[{"name":"Región","expression":null},{"name":"Monto","expression":null},{"name":"Meta","expression":null},{"name":"Alta","expression":{"kind":"binary","op":"gt","children":[{"kind":"measure_ref","name":"Meta"},{"kind":"literal","value":5}]}}]}]}"#;
    const PLAN: &str = r#"{"visuals":[{"name":"metas","title":"metas","query":{"from_datasource":"ds","group_by":[{"kind":"field_ref","name":"Región"}],"filters":[],"select":[{"alias":"Región","expression":{"kind":"field_ref","name":"Región"}},{"alias":"Meta","expression":{"kind":"measure_ref","name":"Meta"}},{"alias":"propia","expression":{"kind":"agg","name":"avg","children":[{"kind":"field_ref","name":"Meta"}]}}]}},{"name":"cuotas","title":"cuotas","query":{"from_datasource":"ds","group_by":[{"kind":"field_ref","name":"Región"}],"filters":[],"select":[{"alias":"Región","expression":{"kind":"field_ref","name":"Región"}},{"alias":"Usa Cuota","expression":{"kind":"measure_ref","name":"Usa Cuota"}}]}},{"name":"solas","title":"solas","query":{"from_datasource":"ds","group_by":[{"kind":"field_ref","name":"Región (Metas)"}],"filters":[],"select":[{"alias":"Región (Metas)","expression":{"kind":"field_ref","name":"Región (Metas)"}},{"alias":"Meta","expression":{"kind":"measure_ref","name":"Meta"}}]}}]}"#;
    const PAGES: &str = r#"{"pages":[{"visuals":[{"visual_id":"metas","bindings":[{"field_name":"Meta"}],"properties":{}},{"visual_id":"cuotas","bindings":[{"field_name":"Meta"}],"properties":{}},{"visual_id":"solas","bindings":[{"field_name":"Meta"}],"properties":{}}]}]}"#;

    fn shape(expression: &Value) -> String {
        let name = match text(expression, "kind") {
            "binary" => text(expression, "op").to_owned(),
            "literal" => return expression["value"].to_string(),
            _ => text(expression, "name").to_owned(),
        };
        let children: Vec<_> = items(expression, "children").iter().map(shape).collect();
        match children.is_empty() {
            true => name,
            false => format!("{name}({})", children.join(",")),
        }
    }

    fn datasets(omitted: &[&str]) -> Datasets {
        let schema = [
            "Región",
            "Monto",
            "Región (Metas)",
            "Meta",
            "Región (Año)",
            "Cuota",
        ]
        .map(|name: &str| DatasetColumn {
            name: name.to_owned(),
            data_type: "string".to_owned(),
            nullable: true,
        })
        .to_vec();
        Datasets::from([(
            "ds".to_owned(),
            MaterializedDataset {
                name: "ds".to_owned(),
                parquet_path: "unused.parquet".into(),
                schema,
                row_count: 1,
                aliases: BTreeMap::new(),
                omitted_columns: omitted.iter().map(|name| (*name).to_owned()).collect(),
            },
        )])
    }

    fn sources(federation: Option<Value>) -> SourceAst {
        let mut source = SourceNode::power_bi("sn_ds".into(), "datasource", "datasource", "ds");
        source
            .attributes
            .extend(federation.map(|value| ("federation".to_owned(), value)));
        let mut root = SourceNode::power_bi("sn".into(), "document", "workbook", "w");
        root.children.push(source);
        SourceAst {
            origin_kind: "tableau".into(),
            root,
            provenance: None,
            metadata: serde_json::Map::new(),
        }
    }

    fn titles() -> FieldTitles {
        FieldTitles::read(&sources(None))
    }

    #[test]
    fn values_of_a_related_table_are_added_once_or_refused() {
        let [mut model, mut plan, mut pages] =
            [MODEL, PLAN, PAGES].map(|text| serde_json::from_str::<Value>(text).unwrap());
        let datasets = datasets(&["[A_3].[repeated rows]", "[Metas].[unmatched rows]"]);
        let tables = related_tables::find(WORKBOOK, &sources(None), &datasets);
        let warnings = count_once(
            Compiled {
                semantic_model: &mut model,
                render_plan: &mut plan,
                presentation: &mut pages,
            },
            &tables,
            &datasets,
            &titles(),
        );
        let shapes: Vec<_> = items(&model, "metrics")
            .iter()
            .map(|metric| format!("{}={}", text(metric, "name"), shape(&metric["expression"])))
            .collect();
        assert_eq!(
            shapes,
            [
                "Monto=sum(Monto)",
                "Meta=sum(fixed(min(Meta),Región (Metas)))",
                "Promedio=avg(fixed(min(Meta),Región (Metas)))",
                "Mediana=median(fixed(min(Meta),Región (Metas)))",
                "Cuenta=count(fixed(min(Meta),Región (Metas)))",
                "Máximo=max(Meta)",
                "Distintas=count_distinct(Meta)",
                "Cumple=ge(sum(Monto),sum(fixed(min(Meta),Región (Metas))))",
                "Doble=sum(fixed(min(mul(Meta,2),ne(Región (Metas),null)),Región (Metas)))"
            ]
        );
        let fields = items(&model["entities"][0], "fields");
        assert_eq!(shape(&fields[3]["expression"]), "gt(Meta,5)");
        assert_eq!(fields[4]["name"], "Región (Metas)");
        assert_eq!(fields[4]["hidden"], true);
        let visuals = items(&plan, "visuals");
        assert_eq!(
            shape(&visuals[0]["query"]["select"][2]["expression"]),
            "avg(fixed(min(Meta),Región (Metas)))"
        );
        assert!(visuals[1]["query"].is_null() && visuals[2]["query"].is_null());
        let shown = items(&pages["pages"][0], "visuals");
        assert_eq!(shown[0]["bindings"], json!([{"field_name": "Meta"}]));
        assert_eq!(shown[1]["bindings"], json!([]));
        assert_eq!(
            shown[1]["properties"]["query_unavailable_reason"],
            REFUSED_SHEET
        );
        let messages: Vec<_> = warnings
            .iter()
            .map(|warning| text(warning, "message"))
            .collect();
        assert_eq!(
            messages,
            [
                "Not migrated from Tableau: a calculation adds up values that combine fields of two related tables (Mezcla).",
                "Not migrated from Tableau: a related table has repeated rows that cannot be told apart (Cuota, Usa Cuota, cuotas).",
                "Not migrated from Tableau: a sheet shows only a related table that has rows without a match (solas).",
                "Not migrated from Tableau: a total inside another calculation adds up values of a related table (Fijo).",
                "Not migrated from Tableau: rows of related tables without a match in the main table (Metas)."
            ]
        );
    }

    #[test]
    fn a_sheet_of_one_related_table_shows_only_its_rows() {
        let [mut model, mut plan, mut pages] =
            [MODEL, PLAN, PAGES].map(|text| serde_json::from_str::<Value>(text).unwrap());
        let datasets = datasets(&[]);
        count_once(
            Compiled {
                semantic_model: &mut model,
                render_plan: &mut plan,
                presentation: &mut pages,
            },
            &related_tables::find(WORKBOOK, &sources(None), &datasets),
            &datasets,
            &titles(),
        );
        let visuals = items(&plan, "visuals");
        assert_eq!(visuals[0]["query"]["filters"], json!([]));
        let [filter] = items(&visuals[2]["query"], "filters") else {
            panic!("one filter");
        };
        assert_eq!(shape(&filter["expression"]), "Región (Metas)");
        assert_eq!(filter["op"], "ne");
        assert_eq!(filter["values"], json!([null]));
    }

    fn doubling(levels: usize, root: Value, nested: bool) -> Vec<Value> {
        let mut metrics = vec![json!({"name": "C0", "entity": "ds", "expression": root})];
        for level in 1..=levels {
            let previous = json!({"kind": "measure_ref", "name": format!("C{}", level - 1)});
            let mut body =
                json!({"kind": "binary", "op": "add", "children": [previous.clone(), previous]});
            if nested {
                body = json!({"kind": "agg", "name": "avg", "children": [body]});
            }
            metrics.push(json!({"name": format!("C{level}"), "entity": "ds", "expression": body}));
        }
        metrics
    }

    fn counted(mut model: Value, plan: Value) -> (Value, Value, Vec<Value>) {
        let datasets = datasets(&[]);
        let tables = related_tables::find(WORKBOOK, &sources(None), &datasets);
        let mut plan = plan;
        let mut pages = json!({"pages": []});
        let warnings = count_once(
            Compiled {
                semantic_model: &mut model,
                render_plan: &mut plan,
                presentation: &mut pages,
            },
            &tables,
            &datasets,
            &titles(),
        );
        (model, plan, warnings)
    }

    #[test]
    fn chained_calculations_are_read_once_per_depth() {
        let main = json!({"kind": "agg", "name": "sum", "children": [{"kind": "field_ref", "name": "Monto"}]});
        let mut metrics = doubling(34, main, false);
        metrics.push(json!({"name": "Meta", "entity": "ds", "expression": {
            "kind": "agg", "name": "sum", "children": [{"kind": "field_ref", "name": "Meta"}]}}));
        let model = json!({"metrics": metrics, "entities": [{"name": "ds", "fields": [
            {"name": "Región", "expression": null},
            {"name": "Monto", "expression": null},
            {"name": "Meta", "expression": null},
        ]}]});
        let plan = json!({"visuals": [{"name": "chain", "title": "chain", "query": {"from_datasource": "ds",
        "group_by": [{"kind": "field_ref", "name": "Región"}], "filters": [], "select": [
            {"alias": "c", "expression": {"kind": "measure_ref", "name": "C34"}},
            {"alias": "m", "expression": {"kind": "measure_ref", "name": "Meta"}},
        ]}}]});
        let (model, plan, warnings) = counted(model, plan);
        assert!(warnings.is_empty(), "{warnings:?}");
        let metrics = items(&model, "metrics");
        assert_eq!(metrics.len(), 36);
        assert_eq!(shape(&metrics[0]["expression"]), "sum(Monto)");
        assert_eq!(shape(&metrics[34]["expression"]), "add(C33,C33)");
        assert_eq!(
            shape(&metrics[35]["expression"]),
            "sum(fixed(min(Meta),Región (Metas)))"
        );
        let query = &plan["visuals"][0]["query"];
        assert_eq!(shape(&query["select"][0]["expression"]), "C34");
    }

    #[test]
    fn a_calculation_beyond_the_output_budget_is_refused() {
        let related = json!({"kind": "agg", "name": "sum", "children": [{"kind": "field_ref", "name": "Meta"}]});
        let mut metrics = doubling(13, related, true);
        let previous = json!({"kind": "measure_ref", "name": "C13"});
        metrics.push(json!({"name": "Wide", "entity": "ds", "expression": {"kind": "agg", "name": "avg", "children": [
            {"kind": "func", "name": "f", "children": vec![previous; 5]},
        ]}}));
        let model = json!({"metrics": metrics, "entities": [{"name": "ds", "fields": [
            {"name": "Monto", "expression": null},
            {"name": "Meta", "expression": null},
        ]}]});
        let (model, _, warnings) = counted(model, json!({"visuals": []}));
        let kept: Vec<_> = items(&model, "metrics")
            .iter()
            .map(|metric| text(metric, "name"))
            .collect();
        let expected: Vec<_> = (0..=13).map(|level| format!("C{level}")).collect();
        assert_eq!(kept, expected);
        assert_eq!(
            warnings
                .iter()
                .map(|warning| text(warning, "message"))
                .collect::<Vec<_>>(),
            [
                "Not migrated from Tableau: a calculation that adds up values of a related table is too large to rewrite (Wide)."
            ]
        );
    }

    #[test]
    fn extracts_record_the_table_of_each_column() {
        let recorded = r#"<workbook><datasources><datasource name='ds'><connection class='federated'/><extract enabled='true'><connection class='hyper'><metadata-records><metadata-record class='column'><remote-name>Región</remote-name><local-name>[Región]</local-name><parent-name>[M_1]</parent-name></metadata-record><metadata-record class='column'><remote-name>Región</remote-name><local-name>[Región (Metas)]</local-name><parent-name>[S_2]</parent-name></metadata-record><metadata-record class='column'><remote-name>Meta</remote-name><local-name>[Meta]</local-name><parent-name>[S_2]</parent-name></metadata-record></metadata-records></connection></extract><object-graph><objects><object id='M_1'><properties context=''><relation name='Main' type='table'/></properties></object><object id='S_2'><properties context=''><relation name='Mapper' type='table'/></properties></object></objects><relationships><relationship><expression op='='><expression op='[Región]'/><expression op='[Región (Metas)]'/></expression><first-end-point object-id='M_1'/><second-end-point object-id='S_2'/></relationship></relationships></object-graph></datasource></datasources></workbook>"#;
        let tables = related_tables::find(recorded, &sources(None), &datasets(&[]));
        let [table] = tables["ds"].as_slice() else {
            panic!("one related table");
        };
        assert_eq!(table.name, "Mapper");
        assert_eq!(table.key.as_deref(), Some("Región (Metas)"));
        assert!(table.fields.iter().eq(["Meta", "Región (Metas)"]));
    }

    #[test]
    fn the_base_relation_of_the_workbook_is_not_a_related_table() {
        let pair = WORKBOOK.replace("object-id='A_3'", "object-id='M_2'");
        let related = |federation: Value| {
            let found = related_tables::find(&pair, &sources(Some(federation)), &datasets(&[]));
            found["ds"]
                .iter()
                .map(|table| table.name.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(related(json!({"kind": "unsupported"})), ["Metas", "Año"]);
        assert_eq!(
            related(json!({"kind": "table", "name": "m"})),
            ["Ventas", "Año"]
        );
        assert_eq!(
            related(json!({"kind": "files", "root": {"kind": "table", "name": "Metas"}})),
            ["Ventas", "Año"]
        );
    }

    #[test]
    fn the_end_with_unique_keys_is_a_related_table() {
        let (head, tail) = WORKBOOK.split_once("</relationship>").unwrap();
        let (_, rest) = tail.split_once("</relationship>").unwrap();
        let one = format!("{head}</relationship>{rest}");
        let marked = one.replace(
            "<first-end-point object-id='V_1'",
            "<first-end-point object-id='V_1' unique-key='true'",
        );
        let federation = json!({"kind": "table", "name": "v"});
        for (workbook, related) in [(one, "Metas"), (marked, "Ventas")] {
            let source = sources(Some(federation.clone()));
            let found = related_tables::find(&workbook, &source, &datasets(&[]));
            assert_eq!(found["ds"][0].name, related);
        }
    }

    #[test]
    fn tables_that_are_not_related_change_nothing() {
        let joined = WORKBOOK.replace("object-graph", "other-graph");
        assert!(related_tables::find(&joined, &sources(None), &datasets(&[])).is_empty());
        assert!(related_tables::find(WORKBOOK, &sources(None), &Datasets::new()).is_empty());
    }
}
