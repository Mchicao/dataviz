use super::text::{fold, is_space};
use serde::Serialize;
use serde_json::Value;
use std::collections::HashSet;

pub const CONFLICT: &str = "field_identity_conflict";
pub const INVALID: &str = "calculation_invalid";
pub const SOURCE_MISSING: &str = "source_column_missing";
pub const TYPE_UNSUPPORTED: &str = "column_type_unsupported";

const REDACTED: &str = "[REDACTED]";

pub type Planned<T> = Result<T, &'static str>;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Binding {
    pub key: String,
    pub name: String,
    pub kind: &'static str,
}

#[derive(Serialize)]
pub struct Formula<'a> {
    name: &'a str,
    pub expression: &'a str,
}

pub struct Field<'a> {
    pub name: &'a str,
    definition: &'a Value,
}

impl<'a> Field<'a> {
    pub fn kind(&self) -> Planned<&'static str> {
        let declared = self.definition["dataType"]
            .as_str()
            .ok_or(TYPE_UNSUPPORTED)?;
        match declared.to_lowercase().as_str() {
            "int64" => Ok("int64"),
            "string" => Ok("text"),
            "boolean" => Ok("logical"),
            "double" => Ok("number"),
            "datetime" => Ok("datetime"),
            _ => Err(TYPE_UNSUPPORTED),
        }
    }

    pub fn source_column(&self) -> Planned<String> {
        self.definition["sourceColumn"]
            .as_str()
            .and_then(|source| source.strip_prefix('[')?.strip_suffix(']'))
            .map(|source| source.replace("]]", "]"))
            .ok_or(SOURCE_MISSING)
    }

    pub fn binding(&self) -> Planned<Binding> {
        Ok(Binding {
            key: self.name.to_owned(),
            name: self.name.to_owned(),
            kind: self.kind()?,
        })
    }

    fn formula(&self) -> Planned<Formula<'a>> {
        let expression = self.definition["expression"].as_str().ok_or(INVALID)?;
        if expression.chars().all(is_space) || expression.contains(REDACTED) {
            return Err(INVALID);
        }
        Ok(Formula {
            name: self.name,
            expression,
        })
    }
}

pub fn select<'a>(fields: &'a Value, kind: &str) -> Planned<Vec<Field<'a>>> {
    let fields = fields.as_array().ok_or(INVALID)?;
    if !fields.iter().all(Value::is_object) {
        return Err(INVALID);
    }
    let selected = fields
        .iter()
        .filter(|definition| definition["type"].as_str() == Some(kind))
        .map(|definition| match definition["name"].as_str() {
            Some(name) if !name.is_empty() => Ok(Field { name, definition }),
            _ => Err(INVALID),
        })
        .collect::<Planned<Vec<_>>>()?;
    let mut names = HashSet::new();
    if !selected.iter().all(|field| names.insert(fold(field.name))) {
        return Err(CONFLICT);
    }
    Ok(selected)
}

pub fn formulas<'a>(fields: &[Field<'a>]) -> Planned<Vec<Formula<'a>>> {
    fields.iter().map(Field::formula).collect()
}
