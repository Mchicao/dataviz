use serde::de::{self, Deserializer, MapAccess, Visitor};
use serde::{Deserialize, Serialize};
use std::fmt;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub csv_text: String,
    pub tables: Option<Tables>,
    pub steps: Vec<Step>,
    pub limit: Option<u64>,
    pub offset: Option<u64>,
    pub include_csv: Option<bool>,
}

#[derive(Debug, Default)]
pub struct Tables(pub Vec<(String, String)>);

impl<'de> Deserialize<'de> for Tables {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_map(TablesVisitor)
    }
}

struct TablesVisitor;

impl<'de> Visitor<'de> for TablesVisitor {
    type Value = Tables;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a map from table alias to CSV text")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Tables, A::Error> {
        let mut entries: Vec<(String, String)> = Vec::new();
        while let Some((alias, text)) = map.next_entry::<String, String>()? {
            if entries.len() >= crate::limits::MAX_TABLES {
                return Err(de::Error::custom("too many auxiliary tables"));
            }
            if entries.iter().any(|(existing, _)| *existing == alias) {
                return Err(de::Error::custom("duplicate table alias"));
            }
            entries.push((alias, text));
        }
        Ok(Tables(entries))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PhysicalType {
    String,
    Int64,
    Decimal,
    Date,
    Boolean,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FilterOperator {
    Eq,
    Ne,
    Contains,
    Gt,
    Gte,
    Lt,
    Lte,
    IsNull,
    NotNull,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JoinHow {
    Inner,
    Left,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArithmeticOperator {
    Add,
    Subtract,
    Multiply,
    Divide,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Step {
    Rename {
        column: String,
        to: String,
    },
    Remove {
        columns: Vec<String>,
    },
    Select {
        columns: Vec<String>,
    },
    Deduplicate {
        columns: Vec<String>,
    },
    Filter {
        column: String,
        operator: FilterOperator,
        value: Option<String>,
    },
    Replace {
        column: String,
        from: String,
        to: String,
    },
    Split {
        column: String,
        delimiter: String,
        into: Vec<String>,
    },
    Combine {
        columns: Vec<String>,
        delimiter: String,
        to: String,
    },
    ChangeType {
        column: String,
        physical_type: PhysicalType,
        nullable: Option<bool>,
        precision: Option<u8>,
        scale: Option<u8>,
    },
    Trim {
        column: String,
    },
    Skip {
        count: u64,
    },
    Append {
        table: String,
    },
    Join {
        table: String,
        left_on: String,
        right_on: String,
        how: JoinHow,
    },
    Unpivot {
        columns: Vec<String>,
        attribute: String,
        value: String,
    },
    Pivot {
        column: String,
        values_from: String,
    },
    Calculate {
        left: String,
        right: String,
        operator: ArithmeticOperator,
        to: String,
    },
    Sort {
        column: String,
        descending: Option<bool>,
    },
}
