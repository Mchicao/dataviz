use std::collections::BTreeMap;

use serde_json::Value;

use super::predicate::{
    Dialect, FieldResolver, Predicate, Translation, all_of, any_of, negate, parse, unsupported,
};
use super::{Policy, SecurityPlan};
use crate::ir_compiler::{items, text};
use crate::source_ast::SourceAst;

struct Columns<'a> {
    entities: &'a [Value],
    owner: &'a str,
}

impl FieldResolver for Columns<'_> {
    fn resolve(&self, table: Option<&str>, name: &str, _depth: usize) -> Translation<Predicate> {
        if table.is_some_and(|table| !same(table, self.owner)) {
            return unsupported("the filter reads another table");
        }
        let field = self
            .entities
            .iter()
            .find(|entity| same(text(entity, "name"), self.owner))
            .and_then(|entity| {
                items(entity, "fields")
                    .iter()
                    .find(|field| same(text(field, "name"), name))
            });
        match field {
            Some(field) if field["expression"].is_null() => Ok(Predicate::Field {
                entity: self.owner.to_owned(),
                name: text(field, "name").to_owned(),
                data_type: text(field, "data_type").to_owned(),
            }),
            Some(_) => unsupported("the filter uses a calculated column"),
            None => unsupported("the filter uses a column that is not in the model"),
        }
    }
}

fn same(left: &str, right: &str) -> bool {
    left.to_lowercase() == right.to_lowercase()
}

struct Role<'a> {
    name: &'a str,
    blocked: Option<&'static str>,
    filters: BTreeMap<String, &'a str>,
}

struct Table<'a> {
    owner: &'a str,
    source: String,
    allowed: Vec<Predicate>,
}

fn cannot_combine(tables: &[Table], left: usize, right: usize) -> bool {
    let covers = |wide: usize, narrow: usize| {
        tables.iter().all(|table| {
            table.allowed[wide] == Predicate::Bool(true)
                || table.allowed[narrow] == Predicate::Bool(false)
                || table.allowed[wide] == table.allowed[narrow]
        })
    };
    let different = tables
        .iter()
        .filter(|table| table.allowed[left] != table.allowed[right])
        .count();
    different > 1 && !covers(left, right) && !covers(right, left)
}

pub fn plan(source: &SourceAst, semantic_model: &Value) -> SecurityPlan {
    let entities = items(semantic_model, "entities");
    let known = |table: &str| {
        entities
            .iter()
            .map(|entity| text(entity, "name"))
            .find(|name| same(name, table))
    };
    let mut roles = Vec::new();
    for node in source.root.walk() {
        if node.origin_tag != "security_role" {
            continue;
        }
        let mut role = Role {
            name: &node.name,
            blocked: None,
            filters: BTreeMap::new(),
        };
        let permission = node
            .attribute("model_permission")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if permission.eq_ignore_ascii_case("none") {
            role.blocked = Some("the role has no read permission");
        }
        if node.has_truthy("object_permissions") {
            role.blocked = Some("the role hides tables or columns");
        }
        let permissions = node
            .attribute("table_permissions")
            .and_then(Value::as_array)
            .map_or(&[][..], Vec::as_slice);
        for permission in permissions {
            let filter = text(permission, "filter_expression");
            if filter.trim().trim_start_matches('=').trim().is_empty() {
                continue;
            }
            match known(text(permission, "table")) {
                Some(table) => {
                    role.filters.insert(table.to_owned(), filter);
                }
                None => role.blocked = Some("the role filters a table that was not migrated"),
            }
        }
        roles.push(role);
    }
    if roles.is_empty() {
        return SecurityPlan::default();
    }
    let mut tables = Vec::new();
    let mut review = Vec::new();
    for entity in entities {
        let owner = text(entity, "name");
        let columns = Columns { entities, owner };
        let mut source = Vec::new();
        let mut allowed = Vec::new();
        for role in &roles {
            let filter = role.filters.get(owner).copied();
            if let Some(filter) = filter {
                source.push(format!("{}: {}", role.name, filter.trim()));
            }
            let rows = match (role.blocked, filter) {
                (Some(reason), _) => unsupported(reason),
                (None, None) => Ok(Predicate::Bool(true)),
                (None, Some(filter)) => parse(filter, Dialect::Dax, &columns, 0),
            };
            allowed.push(rows.unwrap_or_else(|reason| {
                review.push((format!("{}: {owner}", role.name), reason));
                Predicate::Bool(false)
            }));
        }
        tables.push(Table {
            owner,
            source: source.join("\n"),
            allowed,
        });
    }
    let unlimited = (0..roles.len()).filter(|role| {
        tables
            .iter()
            .all(|table| table.allowed[*role] == Predicate::Bool(true))
    });
    let held = |role: usize| Predicate::Role(roles[role].name.to_owned());
    let pairs = (0..roles.len())
        .flat_map(|left| (left + 1..roles.len()).map(move |right| (left, right)))
        .filter(|(left, right)| cannot_combine(&tables, *left, *right))
        .collect::<Vec<_>>();
    let combined = any_of(unlimited.map(held).chain(
        [all_of(pairs.iter().map(|(left, right)| {
            negate(all_of([held(*left), held(*right)]))
        }))],
    ));
    let conflicts = pairs
        .iter()
        .map(|(left, right)| (roles[*left].name.to_owned(), roles[*right].name.to_owned()))
        .collect();
    let policies = tables
        .into_iter()
        .map(|table| {
            let granted = table
                .allowed
                .into_iter()
                .enumerate()
                .map(|(role, allowed)| all_of([held(role), allowed]));
            Policy {
                name: format!("{} roles", table.owner),
                entity: table.owner.to_owned(),
                source: table.source,
                predicate: Ok(all_of([combined.clone(), any_of(granted)])),
            }
        })
        .collect();
    SecurityPlan {
        policies,
        review,
        conflicts,
        ..SecurityPlan::default()
    }
}
