use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashSet};

use dataviz_service_core::{ServiceError, ServiceResult};
use roxmltree::{Document, Node};
use serde_json::{Value, json};

use super::predicate::{
    Dialect, FieldResolver, MAX_POLICY_WORK, Predicate, TOO_MUCH_WORK, Translation, Work, all_of,
    any_of, compare, negate, nodes, once_excluded_roles_have_members, unsupported,
};
use super::{Policy, SecurityPlan};
use crate::ir_compiler::{items, text};
use crate::tableau_xml::{attr, bare, brackets, child_text, children, datasource_name};

const MAX_REFERENCES: usize = 32;
const IDENTITY_FUNCTIONS: [&str; 8] = [
    "ISCURRENTUSER",
    "ISUSERNAME",
    "ISFULLNAME",
    "ISMEMBEROF",
    "USERNAME",
    "FULLNAME",
    "USERDOMAIN",
    "USERATTRIBUTE",
];

fn calls_identity(source: &str) -> bool {
    let upper = source.to_uppercase();
    IDENTITY_FUNCTIONS.iter().any(|name| {
        upper.match_indices(name).any(|(at, _)| {
            let before = upper[..at].chars().next_back();
            before.is_none_or(|c| !c.is_alphanumeric() && c != '_')
                && upper[at + name.len()..].trim_start().starts_with('(')
        })
    })
}

#[derive(Default)]
struct Source<'a, 'i> {
    name: String,
    title: String,
    formulas: BTreeMap<String, String>,
    captions: BTreeMap<String, String>,
    instances: BTreeMap<String, (String, String)>,
    groups: BTreeMap<String, Node<'a, 'i>>,
    types: BTreeMap<String, String>,
}

struct Workbook<'a, 'i> {
    sources: Vec<Source<'a, 'i>>,
    semantic_model: &'a Value,
    hidden: RefCell<BTreeMap<String, BTreeMap<String, String>>>,
    translated: RefCell<BTreeMap<(String, String, usize), Translation<Predicate>>>,
    work: Work,
}

struct Scope<'w, 'a, 'i> {
    workbook: &'w Workbook<'a, 'i>,
    source: &'w Source<'a, 'i>,
}

impl<'a, 'i> Source<'a, 'i> {
    fn collect(&mut self, container: Node<'a, 'i>) {
        for column in children(container, "column") {
            let name = bare(attr(column, "name")).to_owned();
            if let Some(formula) = children(column, "calculation")
                .map(|calculation| attr(calculation, "formula"))
                .find(|formula| !formula.is_empty())
            {
                self.formulas
                    .entry(name.clone())
                    .or_insert_with(|| formula.to_owned());
            }
            let caption = attr(column, "caption");
            if !caption.is_empty() {
                self.captions
                    .entry(caption.to_owned())
                    .or_insert_with(|| name.clone());
            }
            self.types
                .entry(name)
                .or_insert_with(|| attr(column, "datatype").to_owned());
        }
        for instance in children(container, "column-instance") {
            self.instances
                .entry(bare(attr(instance, "name")).to_owned())
                .or_insert_with(|| {
                    (
                        bare(attr(instance, "column")).to_owned(),
                        attr(instance, "derivation").to_owned(),
                    )
                });
        }
        for group in children(container, "group") {
            self.groups
                .entry(bare(attr(group, "name")).to_owned())
                .or_insert(group);
        }
    }

    fn base<'s>(&'s self, reference: &'s str) -> (&'s str, &'s str) {
        if let Some((column, derivation)) = self.instances.get(reference) {
            return (column, derivation);
        }
        let mut parts = reference.splitn(2, ':');
        if let (Some(derivation), Some(rest)) = (parts.next(), parts.next())
            && let Some((name, _)) = rest.rsplit_once(':')
            && !self.types.contains_key(reference)
        {
            let name = match name.rsplit_once(':') {
                Some((column, _)) if !self.has(name) && self.has(column) => column,
                _ => name,
            };
            return (name, derivation);
        }
        (reference, "None")
    }

    fn has(&self, name: &str) -> bool {
        self.types.contains_key(name) || self.groups.contains_key(name)
    }

    fn sensitive(&self, name: &str) -> bool {
        let mut pending = vec![name.to_owned()];
        let mut seen = HashSet::new();
        while let Some(name) = pending.pop() {
            let (name, _) = self.base(&name);
            let name = self.captions.get(name).map_or(name, String::as_str);
            if !seen.insert(name.to_owned()) {
                continue;
            }
            if let Some(group) = self.groups.get(name)
                && self.secures(*group)
            {
                return true;
            }
            if let Some(formula) = self.formulas.get(name) {
                if calls_identity(formula) {
                    return true;
                }
                pending.extend(brackets(formula));
            }
        }
        false
    }

    fn secures(&self, group: Node<'_, '_>) -> bool {
        attr(group, "ui-builder").eq_ignore_ascii_case("identity-set")
            || group
                .descendants()
                .any(|node| calls_identity(attr(node, "expression")))
    }
}

impl<'w, 'a, 'i> Scope<'w, 'a, 'i> {
    fn reference(
        &self,
        table: Option<&str>,
        name: &str,
        depth: usize,
        nested: bool,
    ) -> Translation<Predicate> {
        if table.is_some_and(|table| table != self.source.name) {
            return unsupported("the policy reads a parameter or another data source");
        }
        let (name, derivation) = self.source.base(name);
        if !matches!(derivation, "" | "None" | "none" | "io") {
            return unsupported("the policy uses a derived date or number");
        }
        let name = if self.source.has(name) {
            name
        } else {
            self.source.captions.get(name).map_or(name, String::as_str)
        };
        if let Some(formula) = self.source.formulas.get(name) {
            if depth >= MAX_REFERENCES {
                return unsupported("calculations are nested too deeply");
            }
            return self
                .workbook
                .calculation(self, formula, name, depth, nested);
        }
        if self.source.groups.contains_key(name) {
            return unsupported("the policy uses a set inside a calculation");
        }
        self.workbook.field(self.source, name)
    }
}

impl FieldResolver for Scope<'_, '_, '_> {
    fn resolve(&self, table: Option<&str>, name: &str, depth: usize) -> Translation<Predicate> {
        self.reference(table, name, depth, true)
    }
}

impl<'a, 'i> Workbook<'a, 'i> {
    fn calculation(
        &self,
        scope: &Scope<'_, 'a, 'i>,
        formula: &str,
        name: &str,
        depth: usize,
        nested: bool,
    ) -> Translation<Predicate> {
        if self.work.is_exhausted() {
            return unsupported(TOO_MUCH_WORK);
        }
        let key = (scope.source.name.clone(), name.to_owned(), depth);
        let cached = self.translated.borrow().get(&key).cloned();
        match cached {
            Some(found) => {
                if let Ok(predicate) = &found
                    && nested
                    && !self.work.charge(nodes(predicate))
                {
                    return unsupported(TOO_MUCH_WORK);
                }
                found
            }
            None => {
                let found = self.work.parse(formula, Dialect::Tableau, scope, depth + 1);
                self.translated.borrow_mut().insert(key, found.clone());
                found
            }
        }
    }

    fn field(&self, source: &Source<'a, 'i>, name: &str) -> Translation<Predicate> {
        let entity = items(self.semantic_model, "entities")
            .iter()
            .find(|entity| text(entity, "name") == source.name)
            .ok_or_else(|| {
                super::predicate::Unsupported("the data source was not migrated".into())
            })?;
        let data_type = match items(entity, "fields")
            .iter()
            .find(|field| text(field, "name") == name)
        {
            Some(field) if !field["expression"].is_null() => {
                return unsupported("the policy uses a calculated field");
            }
            Some(field) => text(field, "data_type").to_owned(),
            None => {
                let kind = match source.types.get(name).map(String::as_str) {
                    Some("string") => "string",
                    Some("integer") => "integer",
                    Some("real") => "decimal",
                    Some("boolean") => "boolean",
                    Some("date") => "date",
                    Some("datetime") => "datetime",
                    _ => return unsupported(format!("the field \"{name}\" is not in the source")),
                };
                self.hidden
                    .borrow_mut()
                    .entry(source.name.clone())
                    .or_default()
                    .insert(name.to_owned(), kind.to_owned());
                kind.to_owned()
            }
        };
        Ok(Predicate::Field {
            entity: source.name.clone(),
            name: name.to_owned(),
            data_type,
        })
    }

    fn members(
        &self,
        scope: &Scope<'_, 'a, 'i>,
        node: Node<'a, 'i>,
        inherited: &str,
    ) -> Translation<Predicate> {
        let level = match attr(node, "level") {
            "" => inherited,
            level => level,
        };
        let nested = || {
            children(node, "groupfilter")
                .map(|child| self.members(scope, child, level))
                .collect::<Translation<Vec<_>>>()
        };
        match attr(node, "function") {
            "union" => Ok(any_of(nested()?)),
            "intersection" | "crossjoin" => Ok(all_of(nested()?)),
            "except" => {
                let mut parts = nested()?.into_iter();
                let first = parts.next().ok_or_else(|| {
                    super::predicate::Unsupported("the exclusion list is empty".into())
                })?;
                Ok(all_of([first, negate(any_of(parts))]))
            }
            "level-members" => Ok(Predicate::Bool(true)),
            "empty-level" => Ok(Predicate::Bool(false)),
            "filter" => {
                let expression = attr(node, "expression");
                let condition = self.work.parse(expression, Dialect::Tableau, scope, 0)?;
                let condition = compare("eq", condition, Predicate::Bool(true), Dialect::Tableau)?;
                Ok(all_of(nested()?.into_iter().chain([condition])))
            }
            "member" => {
                let raw = attr(node, "member");
                if raw == "%all%" {
                    return Ok(Predicate::Bool(true));
                }
                let level = self.level(scope, level)?;
                compare("eq", level, literal(raw)?, Dialect::Tableau)
            }
            "range" => {
                let level = self.level(scope, level)?;
                let bound = |op, name| match attr(node, name) {
                    "" => Ok(Predicate::Bool(true)),
                    raw => compare(op, level.clone(), literal(raw)?, Dialect::Tableau),
                };
                Ok(all_of([bound("ge", "from")?, bound("le", "to")?]))
            }
            other => unsupported(format!("the \"{other}\" selection is not supported")),
        }
    }

    fn level(&self, scope: &Scope<'_, 'a, 'i>, level: &str) -> Translation<Predicate> {
        match brackets(level).as_slice() {
            [name] => scope.reference(None, name, 0, false),
            [table, name] => scope.reference(Some(table), name, 0, false),
            _ => unsupported("the filtered field is not clear"),
        }
    }

    fn selection(&self, scope: &Scope<'_, 'a, 'i>, node: Node<'a, 'i>) -> Translation<Predicate> {
        children(node, "groupfilter")
            .map(|group| self.members(scope, group, ""))
            .collect::<Translation<Vec<_>>>()
            .map(all_of)
    }
}

fn literal(raw: &str) -> Translation<Predicate> {
    if let Some(text) = raw
        .strip_prefix('"')
        .and_then(|raw| raw.strip_suffix('"'))
        .filter(|_| raw.len() >= 2)
    {
        return Ok(Predicate::Text(text.replace("\"\"", "\"")));
    }
    match raw.to_ascii_lowercase().as_str() {
        "true" => Ok(Predicate::Bool(true)),
        "false" => Ok(Predicate::Bool(false)),
        _ if raw.parse::<f64>().is_ok_and(f64::is_finite) => Ok(Predicate::Number(raw.to_owned())),
        _ => unsupported(format!("the value {raw} is not supported")),
    }
}

pub fn plan(xml: &str, semantic_model: &Value) -> ServiceResult<SecurityPlan> {
    let document = Document::parse(xml.trim_start_matches('\u{feff}'))
        .map_err(|_| ServiceError::bad_request("The Tableau workbook is not valid XML."))?;
    let root = document.root_element();
    let mut sources: Vec<Source> = Vec::new();
    for datasource in children(root, "datasources").flat_map(|list| children(list, "datasource")) {
        let name = datasource_name(datasource);
        if name.is_empty() || name == "Parameters" {
            continue;
        }
        let mut source = Source {
            name: name.to_owned(),
            title: match attr(datasource, "caption") {
                "" => name.to_owned(),
                caption => caption.to_owned(),
            },
            ..Source::default()
        };
        source.collect(datasource);
        for record in datasource
            .descendants()
            .filter(|node| node.has_tag_name("metadata-record") && attr(*node, "class") == "column")
        {
            let local = bare(child_text(record, "local-name"));
            if !local.is_empty() {
                source
                    .types
                    .entry(local.to_owned())
                    .or_insert_with(|| child_text(record, "local-type").to_owned());
            }
        }
        sources.push(source);
    }
    for dependencies in root
        .descendants()
        .filter(|node| node.has_tag_name("datasource-dependencies"))
    {
        let owner = attr(dependencies, "datasource");
        if let Some(source) = sources.iter_mut().find(|source| source.name == owner) {
            source.collect(dependencies);
        }
    }
    let workbook = Workbook {
        sources,
        semantic_model,
        hidden: RefCell::default(),
        translated: RefCell::default(),
        work: Work::with_limit(MAX_POLICY_WORK),
    };
    let mut result = SecurityPlan::default();
    let mut applied: BTreeSet<(String, String)> = BTreeSet::new();
    let mut seen: BTreeSet<(String, String)> = BTreeSet::new();
    for filter in root
        .descendants()
        .filter(|node| node.has_tag_name("filter"))
    {
        let owner = filter
            .ancestors()
            .find(|node| {
                node.has_tag_name("datasource")
                    && node.parent().is_some_and(|p| p.has_tag_name("datasources"))
            })
            .map(datasource_name);
        let column = match attr(filter, "column") {
            "" => attr(filter, "name"),
            column => column,
        };
        let parts = brackets(column);
        let (owner, reference) = match (parts.as_slice(), owner) {
            ([source, name], _) => (source.as_str(), name.as_str()),
            ([name], Some(owner)) => (owner, name.as_str()),
            _ => continue,
        };
        let Some(source) = workbook.sources.iter().find(|source| source.name == owner) else {
            continue;
        };
        let conditions: Vec<&str> = filter
            .descendants()
            .flat_map(|node| node.attributes())
            .map(|attribute| attribute.value())
            .collect();
        let sensitive = source.sensitive(reference)
            || conditions.iter().any(|value| {
                calls_identity(value) || brackets(value).iter().any(|name| source.sensitive(name))
            });
        if !sensitive {
            continue;
        }
        result
            .secured_filters
            .insert((source.name.clone(), attr(filter, "column").to_owned()));
        let scope = Scope {
            workbook: &workbook,
            source,
        };
        let (base, _) = source.base(reference);
        let base = source.captions.get(base).map_or(base, String::as_str);
        let (name, predicate) = match source.groups.get(base) {
            Some(group) => {
                applied.insert((source.name.clone(), base.to_owned()));
                let excluded = filter
                    .descendants()
                    .any(|node| attr(node, "member").eq_ignore_ascii_case("false"));
                let predicate = if excluded {
                    unsupported("the filter keeps the users outside the set")
                } else if children(*group, "groupfilter").next().is_none() {
                    unsupported("the user filter has no members")
                } else {
                    workbook.selection(&scope, *group)
                };
                (base.to_owned(), predicate)
            }
            None => {
                let label = source
                    .captions
                    .iter()
                    .find(|(_, name)| *name == base)
                    .map_or(base, |(caption, _)| caption);
                let class = attr(filter, "class");
                let predicate = if class.is_empty() || class == "categorical" {
                    workbook.selection(&scope, filter)
                } else {
                    unsupported("only selection filters are supported")
                };
                (label.to_owned(), predicate)
            }
        };
        let predicate = match (workbook.work.is_exhausted(), predicate) {
            (true, Ok(_)) => unsupported(TOO_MUCH_WORK),
            (_, found) => found,
        };
        if predicate == Ok(Predicate::Bool(true)) {
            continue;
        }
        let key = (source.name.clone(), format!("{predicate:?}"));
        if !seen.insert(key) {
            continue;
        }
        let description = source.formulas.get(base).cloned().unwrap_or_default();
        result.policies.push(Policy {
            name: format!("{name} ({})", source.title),
            entity: source.name.clone(),
            source: description,
            predicate: predicate.map(once_excluded_roles_have_members),
        });
    }
    for source in &workbook.sources {
        for (name, group) in &source.groups {
            if source.secures(*group) && !applied.contains(&(source.name.clone(), name.clone())) {
                result.ignored.push(name.clone());
            }
        }
    }
    result.hidden_fields = workbook
        .hidden
        .into_inner()
        .into_iter()
        .map(|(owner, fields)| {
            let fields = fields
                .into_iter()
                .map(|(name, data_type)| {
                    json!({
                        "name": name, "data_type": data_type, "description": "",
                        "expression": null, "hidden": true, "is_key": false,
                        "nullable": true, "source_column": name,
                    })
                })
                .collect();
            (owner, fields)
        })
        .collect();
    Ok(result)
}
