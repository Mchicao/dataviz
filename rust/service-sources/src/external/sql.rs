use std::collections::BTreeMap;

use chrono::{NaiveDate, NaiveDateTime};
use dataviz_service_core::external_source::{
    ColumnRef, ColumnType, Comparison, ExternalSource, JoinKind, Relation, RowFilter,
    SourceConnector, SourceLiteral,
};
use dataviz_service_core::{ServiceError, ServiceResult};

use crate::types::PhysicalType;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeType {
    Text,
    Named,
    Integer,
    Numeric { scale: Option<u16> },
    Float,
    Boolean,
    Date,
    Timestamp,
    ZonedTimestamp,
    Unsupported,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dialect {
    Postgres,
    SqlServer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Cast {
    Text,
    Integer,
    Float,
    Boolean,
    Date,
    Timestamp,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Projection {
    pub name: String,
    pub sql: String,
    pub physical: PhysicalType,
}

pub struct Statement<'a> {
    source: &'a ExternalSource,
    dialect: Dialect,
    aliases: BTreeMap<&'a str, String>,
}

fn invalid(message: &str) -> ServiceError {
    ServiceError::new(message, 422, "EXTERNAL_SOURCE_INVALID")
}

fn skip_comment(characters: &mut std::iter::Peekable<std::str::Chars<'_>>) -> bool {
    let mut open = 1_usize;
    while let Some(character) = characters.next() {
        match (character, characters.peek()) {
            ('*', Some('/')) => {
                characters.next();
                open -= 1;
                if open == 0 {
                    return true;
                }
            }
            ('/', Some('*')) => {
                characters.next();
                open += 1;
            }
            _ => {}
        }
    }
    false
}

fn dollar_quote(rest: &str) -> Option<&str> {
    let tag = rest.split_once('$')?.0;
    let named = tag
        .chars()
        .all(|c| c.is_alphanumeric() || c == '_' || !c.is_ascii());
    (named && !tag.starts_with(|c: char| c.is_ascii_digit())).then_some(tag)
}

fn closes_its_parentheses(sql: &str, dialect: Dialect) -> bool {
    match dialect {
        Dialect::SqlServer => balanced(sql, dialect, false),
        Dialect::Postgres => [false, true]
            .into_iter()
            .all(|escapes| balanced(sql, dialect, escapes)),
    }
}

fn balanced(sql: &str, dialect: Dialect, escapes: bool) -> bool {
    let mut characters = sql.chars().peekable();
    let mut depth = 0_usize;
    let mut word = String::new();
    while let Some(character) = characters.next() {
        let before = std::mem::take(&mut word);
        let mut escaped = false;
        let quote = match character {
            '\'' => {
                escaped =
                    dialect == Dialect::Postgres && (escapes || before.eq_ignore_ascii_case("e"));
                character
            }
            '"' => character,
            '[' if dialect == Dialect::SqlServer => ']',
            '$' if dialect == Dialect::Postgres && before.is_empty() => {
                let rest = characters.clone().collect::<String>();
                if let Some(tag) = dollar_quote(&rest) {
                    let closing = format!("${tag}$");
                    let body = &rest[tag.len() + 1..];
                    let Some(end) = body.find(&closing) else {
                        return false;
                    };
                    let skipped = &rest[..tag.len() + 1 + end + closing.len()];
                    for _ in skipped.chars() {
                        characters.next();
                    }
                }
                continue;
            }
            '-' if characters.peek() == Some(&'-') => {
                while let Some(character) = characters.next() {
                    match character {
                        '\n' => break,
                        '\r' if characters.peek() == Some(&'\n') => {}
                        '\r' if dialect == Dialect::Postgres => break,
                        '\r' | '\u{b}' | '\u{c}' | '\u{85}' | '\u{2028}' | '\u{2029}'
                            if dialect == Dialect::SqlServer =>
                        {
                            return false;
                        }
                        _ => {}
                    }
                }
                continue;
            }
            '/' if characters.peek() == Some(&'*') => {
                characters.next();
                if !skip_comment(&mut characters) {
                    return false;
                }
                continue;
            }
            '(' => {
                depth += 1;
                continue;
            }
            ')' => {
                let Some(outer) = depth.checked_sub(1) else {
                    return false;
                };
                depth = outer;
                continue;
            }
            _ => {
                if character.is_alphanumeric()
                    || matches!(character, '_' | '$')
                    || !character.is_ascii()
                {
                    word = before;
                    word.push(character);
                }
                continue;
            }
        };
        loop {
            match characters.next() {
                None => return false,
                Some('\\') if escaped => {
                    characters.next();
                }
                Some(character) if character == quote => {
                    if characters.peek() != Some(&quote) {
                        break;
                    }
                    characters.next();
                }
                Some(_) => {}
            }
        }
    }
    depth == 0
}

impl Dialect {
    pub fn of(connector: SourceConnector) -> Self {
        match connector {
            SourceConnector::SqlServer => Self::SqlServer,
            _ => Self::Postgres,
        }
    }

    fn identifier(self, name: &str) -> ServiceResult<String> {
        if name.is_empty() || name.contains('\0') {
            return Err(invalid("The data source has an invalid name."));
        }
        Ok(match self {
            Self::Postgres => format!("\"{}\"", name.replace('"', "\"\"")),
            Self::SqlServer => format!("[{}]", name.replace(']', "]]")),
        })
    }

    fn text(self, value: &str) -> ServiceResult<String> {
        let folded = self == Self::SqlServer && value.contains(['\r', '\n']);
        if value.contains('\0') || folded {
            return Err(invalid("The data source filter has an invalid value."));
        }
        let quoted = value.replace('\'', "''");
        Ok(match self {
            Self::SqlServer => format!("N'{quoted}'"),
            Self::Postgres if quoted.contains('\\') => {
                format!("E'{}'", quoted.replace('\\', "\\\\"))
            }
            Self::Postgres => format!("'{quoted}'"),
        })
    }

    fn literal(self, value: &SourceLiteral) -> ServiceResult<String> {
        let wrong = || invalid("The data source filter has an invalid value.");
        let text = literal(value, |value| self.text(value))?;
        Ok(match (self, value) {
            (Self::Postgres, _) => text,
            (Self::SqlServer, SourceLiteral::Boolean(value)) => {
                format!("CAST({} AS bit)", u8::from(*value))
            }
            (Self::SqlServer, SourceLiteral::Date(value)) => {
                let date = NaiveDate::parse_from_str(value, "%Y-%m-%d").map_err(|_| wrong())?;
                format!("CAST('{date}' AS date)")
            }
            (Self::SqlServer, SourceLiteral::DateTime(_)) => {
                let moment = text
                    .strip_prefix("TIMESTAMP '")
                    .and_then(|text| text.strip_suffix('\''))
                    .ok_or_else(wrong)?
                    .replace(' ', "T");
                format!("CAST('{moment}' AS datetime2)")
            }
            (Self::SqlServer, _) => text,
        })
    }

    fn always(self, value: bool) -> &'static str {
        match (self, value) {
            (Self::Postgres, true) => "TRUE",
            (Self::Postgres, false) => "FALSE",
            (Self::SqlServer, true) => "(1 = 1)",
            (Self::SqlServer, false) => "(1 = 0)",
        }
    }

    fn cast(self, sql: &str, cast: Cast) -> String {
        match self {
            Self::Postgres => {
                let name = match cast {
                    Cast::Text => "text",
                    Cast::Integer => "bigint",
                    Cast::Float => "float8",
                    Cast::Boolean => "boolean",
                    Cast::Date => "date",
                    Cast::Timestamp => "timestamp",
                };
                format!("{sql}::{name}")
            }
            Self::SqlServer => {
                let name = match cast {
                    Cast::Text => "nvarchar(max)",
                    Cast::Integer => "bigint",
                    Cast::Float => "float(53)",
                    Cast::Boolean => "bit",
                    Cast::Date => "date",
                    Cast::Timestamp => "datetime2(6)",
                };
                format!("CAST({sql} AS {name})")
            }
        }
    }

    fn in_utc(self, column: &str) -> String {
        match self {
            Self::Postgres => format!("({column} AT TIME ZONE 'UTC')"),
            Self::SqlServer => format!("SWITCHOFFSET({column}, 0)"),
        }
    }
}

fn literal(
    value: &SourceLiteral,
    text: impl Fn(&str) -> ServiceResult<String>,
) -> ServiceResult<String> {
    let wrong = || invalid("The data source filter has an invalid value.");
    Ok(match value {
        SourceLiteral::Null => return Err(wrong()),
        SourceLiteral::Text(value) => text(value)?,
        SourceLiteral::Boolean(value) => value.to_string().to_uppercase(),
        SourceLiteral::Number(value) => {
            let numeric = value
                .bytes()
                .all(|c| c.is_ascii_digit() || matches!(c, b'.' | b'-' | b'+' | b'e' | b'E'))
                && value.parse::<f64>().is_ok_and(f64::is_finite);
            if !numeric {
                return Err(wrong());
            }
            format!("({value})")
        }
        SourceLiteral::Date(value) => NaiveDate::parse_from_str(value, "%Y-%m-%d")
            .map(|date| format!("DATE '{date}'"))
            .map_err(|_| wrong())?,
        SourceLiteral::DateTime(value) => {
            NaiveDateTime::parse_from_str(&value.replace('T', " "), "%Y-%m-%d %H:%M:%S%.f")
                .map(|moment| format!("TIMESTAMP '{moment}'"))
                .map_err(|_| wrong())?
        }
    })
}

pub fn convert(
    dialect: Dialect,
    column: &str,
    native: NativeType,
    types: &[ColumnType],
) -> Result<(String, PhysicalType), String> {
    let mut last = None;
    let (mut sql, mut native) = match native {
        NativeType::Unsupported => return Err("its type is not supported".into()),
        NativeType::Named => {
            last = Some(Cast::Text);
            (dialect.cast(column, Cast::Text), NativeType::Text)
        }
        NativeType::ZonedTimestamp => (dialect.in_utc(column), NativeType::Timestamp),
        native => (column.to_owned(), native),
    };
    let mut apply = |sql: &mut String, cast: Cast| {
        if last != Some(cast) {
            *sql = dialect.cast(sql, cast);
            last = Some(cast);
        }
    };
    for wanted in types {
        native = match (native, wanted) {
            (NativeType::Text, ColumnType::Text)
            | (NativeType::Integer, ColumnType::Integer | ColumnType::Currency)
            | (NativeType::Numeric { scale: Some(0..=4) }, ColumnType::Currency)
            | (NativeType::Boolean, ColumnType::Boolean)
            | (NativeType::Date, ColumnType::Date)
            | (NativeType::Timestamp, ColumnType::DateTime) => native,
            (NativeType::Integer, ColumnType::Text) => {
                apply(&mut sql, Cast::Text);
                NativeType::Text
            }
            (NativeType::Numeric { scale: Some(0) }, ColumnType::Integer) => {
                apply(&mut sql, Cast::Integer);
                NativeType::Integer
            }
            (
                NativeType::Integer | NativeType::Numeric { .. } | NativeType::Float,
                ColumnType::Decimal,
            ) => {
                apply(&mut sql, Cast::Float);
                NativeType::Float
            }
            (NativeType::Timestamp, ColumnType::Date) => {
                apply(&mut sql, Cast::Date);
                NativeType::Date
            }
            (NativeType::Date, ColumnType::DateTime) => {
                apply(&mut sql, Cast::Timestamp);
                NativeType::Timestamp
            }
            (_, wanted) => {
                return Err(format!(
                    "the report expects {}, but the database stores something else",
                    match wanted {
                        ColumnType::Text => "text",
                        ColumnType::Integer => "whole numbers",
                        ColumnType::Decimal => "numbers",
                        ColumnType::Currency => "numbers with up to 4 decimals",
                        ColumnType::Boolean => "true or false",
                        ColumnType::Date => "dates",
                        ColumnType::DateTime => "dates with time",
                    }
                ));
            }
        };
    }
    let (cast, physical) = match native {
        NativeType::Text => (Cast::Text, PhysicalType::String),
        NativeType::Integer => (Cast::Integer, PhysicalType::Int64),
        NativeType::Numeric { .. } | NativeType::Float => (Cast::Float, PhysicalType::Float64),
        NativeType::Boolean => (Cast::Boolean, PhysicalType::Boolean),
        NativeType::Date => (Cast::Date, PhysicalType::Date),
        NativeType::Timestamp => (Cast::Timestamp, PhysicalType::Timestamp),
        NativeType::Named | NativeType::ZonedTimestamp | NativeType::Unsupported => {
            return Err("its type is not supported".into());
        }
    };
    apply(&mut sql, cast);
    Ok((sql, physical))
}

impl<'a> Statement<'a> {
    pub fn new(source: &'a ExternalSource) -> Self {
        let aliases = source
            .relation
            .aliases()
            .into_iter()
            .enumerate()
            .map(|(index, alias)| (alias, format!("t{index}")))
            .collect();
        Self {
            source,
            dialect: Dialect::of(source.server.connector),
            aliases,
        }
    }

    pub fn dialect(&self) -> Dialect {
        self.dialect
    }

    fn alias(&self, relation: &str) -> ServiceResult<&str> {
        self.aliases
            .get(relation)
            .map(String::as_str)
            .ok_or_else(|| invalid("The data source mentions a table that it does not use."))
    }

    pub fn column(&self, column: &ColumnRef) -> ServiceResult<String> {
        Ok(format!(
            "{}.{}",
            self.alias(&column.relation)?,
            self.dialect.identifier(&column.column)?
        ))
    }

    fn relation(&self, relation: &Relation) -> ServiceResult<String> {
        Ok(match relation {
            Relation::Table {
                schema,
                name,
                alias,
            } => {
                let name = self.dialect.identifier(name)?;
                let alias = self.alias(alias)?;
                if schema.is_empty() {
                    format!("{name} AS {alias}")
                } else {
                    format!("{}.{name} AS {alias}", self.dialect.identifier(schema)?)
                }
            }
            Relation::Query { sql, alias } => {
                if !closes_its_parentheses(sql, self.dialect) || sql.contains([';', '\0']) {
                    return Err(invalid("The custom SQL is not a single SELECT."));
                }
                format!("(\n{sql}\n) AS {}", self.alias(alias)?)
            }
            Relation::Join {
                join,
                left,
                right,
                on,
            } => {
                if on.is_empty() {
                    return Err(invalid("The data source has a join without a condition."));
                }
                let join = match join {
                    JoinKind::Inner => "INNER JOIN",
                    JoinKind::Left => "LEFT JOIN",
                    JoinKind::Right => "RIGHT JOIN",
                    JoinKind::Full => "FULL JOIN",
                };
                let on = on
                    .iter()
                    .map(|(left, right)| {
                        Ok(format!("{} = {}", self.column(left)?, self.column(right)?))
                    })
                    .collect::<ServiceResult<Vec<_>>>()?
                    .join(" AND ");
                format!(
                    "({} {join} {} ON {on})",
                    self.relation(left)?,
                    self.relation(right)?
                )
            }
        })
    }

    fn group(&self, items: &[RowFilter], operator: &str, empty: &str) -> ServiceResult<String> {
        if items.is_empty() {
            return Ok(empty.to_owned());
        }
        let items = items
            .iter()
            .map(|item| self.filter(item))
            .collect::<ServiceResult<Vec<_>>>()?;
        Ok(format!("({})", items.join(operator)))
    }

    fn filter(&self, filter: &RowFilter) -> ServiceResult<String> {
        let (column, comparison, value) = match filter {
            RowFilter::All { items } => {
                return self.group(items, " AND ", self.dialect.always(true));
            }
            RowFilter::Any { items } => {
                return self.group(items, " OR ", self.dialect.always(false));
            }
            RowFilter::Compare {
                column,
                comparison,
                literal,
            } => (self.column(column)?, comparison, literal),
        };
        Ok(match (comparison, value) {
            (Comparison::Eq, SourceLiteral::Null) => format!("{column} IS NULL"),
            (Comparison::Ne, SourceLiteral::Null) => format!("{column} IS NOT NULL"),
            (Comparison::Ne, value) => {
                format!(
                    "({column} <> {} OR {column} IS NULL)",
                    self.dialect.literal(value)?
                )
            }
            (Comparison::Eq, value) => format!("{column} = {}", self.dialect.literal(value)?),
            (Comparison::Lt, value) => format!("{column} < {}", self.dialect.literal(value)?),
            (Comparison::Le, value) => format!("{column} <= {}", self.dialect.literal(value)?),
            (Comparison::Gt, value) => format!("{column} > {}", self.dialect.literal(value)?),
            (Comparison::Ge, value) => format!("{column} >= {}", self.dialect.literal(value)?),
        })
    }

    fn body(&self) -> ServiceResult<String> {
        let mut sql = format!("FROM {}", self.relation(&self.source.relation)?);
        if !self.source.filters.is_empty() {
            let filters = self
                .source
                .filters
                .iter()
                .map(|filter| self.filter(filter))
                .collect::<ServiceResult<Vec<_>>>()?;
            sql.push_str(" WHERE ");
            sql.push_str(&filters.join(" AND "));
        }
        Ok(sql)
    }

    pub fn probe(&self) -> ServiceResult<String> {
        let columns = self
            .source
            .columns
            .iter()
            .map(|column| self.column(&column.from))
            .collect::<ServiceResult<Vec<_>>>()?;
        Ok(format!("SELECT {} {}", columns.join(", "), self.body()?))
    }

    pub fn select(&self, columns: &[Projection], limit: usize) -> ServiceResult<String> {
        let columns: Vec<_> = columns
            .iter()
            .enumerate()
            .map(|(index, column)| format!("{} AS c{index}", column.sql))
            .collect();
        let (columns, body) = (columns.join(", "), self.body()?);
        Ok(match self.dialect {
            Dialect::Postgres => format!("SELECT {columns} {body} LIMIT {limit}"),
            Dialect::SqlServer => format!("SELECT TOP ({limit}) {columns} {body}"),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dataviz_service_core::external_source::{SourceColumn, SourceServer};

    fn reference(relation: &str, column: &str) -> ColumnRef {
        ColumnRef {
            relation: relation.into(),
            column: column.into(),
        }
    }

    fn table(schema: &str, name: &str, alias: &str) -> Relation {
        Relation::Table {
            schema: schema.into(),
            name: name.into(),
            alias: alias.into(),
        }
    }

    fn source(relation: Relation, filters: Vec<RowFilter>) -> ExternalSource {
        ExternalSource {
            server: SourceServer {
                connector: SourceConnector::Postgres,
                host: "db.example.com".into(),
                port: 5432,
                database: "shop".into(),
                username: String::new(),
            },
            columns: vec![SourceColumn {
                name: "Id".into(),
                from: reference(relation.aliases()[0], "i\"d"),
                types: Vec::new(),
            }],
            relation,
            filters,
            missing: Vec::new(),
        }
    }

    #[test]
    fn names_and_values_cannot_leave_their_quotes() {
        let source = source(
            Relation::Join {
                join: JoinKind::Left,
                left: Box::new(table("sa\"les", "orders", "a b")),
                right: Box::new(Relation::Query {
                    sql: "SELECT 1 AS id -- note".into(),
                    alias: "c".into(),
                }),
                on: vec![(reference("a b", "customer"), reference("c", "id"))],
            },
            vec![
                RowFilter::Any {
                    items: vec![
                        RowFilter::Compare {
                            column: reference("a b", "name"),
                            comparison: Comparison::Ne,
                            literal: SourceLiteral::Text("O'Neil\\".into()),
                        },
                        RowFilter::Compare {
                            column: reference("c", "id"),
                            comparison: Comparison::Eq,
                            literal: SourceLiteral::Null,
                        },
                    ],
                },
                RowFilter::Any { items: Vec::new() },
            ],
        );
        assert_eq!(
            Statement::new(&source).probe().unwrap(),
            "SELECT t0.\"i\"\"d\" FROM (\"sa\"\"les\".\"orders\" AS t0 LEFT JOIN (\n\
             SELECT 1 AS id -- note\n) AS t1 ON t0.\"customer\" = t1.\"id\") \
             WHERE ((t0.\"name\" <> E'O''Neil\\\\' OR t0.\"name\" IS NULL) OR t1.\"id\" IS NULL) \
             AND FALSE"
        );
    }

    #[test]
    fn unsafe_statements_are_refused() {
        let compare = |relation, literal| {
            vec![RowFilter::Compare {
                column: reference(relation, "a"),
                comparison: Comparison::Eq,
                literal,
            }]
        };
        let query = Relation::Query {
            sql: "SELECT 1; SELECT 2".into(),
            alias: "t".into(),
        };
        let plain = || table("", "t", "t");
        for bad in [
            source(query, Vec::new()),
            source(
                plain(),
                compare("t", SourceLiteral::Number("1 OR 1=1".into())),
            ),
            source(
                plain(),
                compare("t", SourceLiteral::Date("2020-01-01' OR '1".into())),
            ),
            source(plain(), compare("other", SourceLiteral::Null)),
        ] {
            assert_eq!(
                Statement::new(&bad).probe().unwrap_err().code,
                "EXTERNAL_SOURCE_INVALID"
            );
        }
    }

    #[test]
    fn conversions_never_change_a_value_silently() {
        let accepted = [
            (
                NativeType::Integer,
                vec![],
                "x::bigint",
                PhysicalType::Int64,
            ),
            (
                NativeType::Numeric { scale: Some(2) },
                vec![ColumnType::Decimal],
                "x::float8",
                PhysicalType::Float64,
            ),
            (
                NativeType::Timestamp,
                vec![ColumnType::Date, ColumnType::DateTime],
                "x::date::timestamp",
                PhysicalType::Timestamp,
            ),
            (
                NativeType::ZonedTimestamp,
                vec![ColumnType::DateTime],
                "(x AT TIME ZONE 'UTC')::timestamp",
                PhysicalType::Timestamp,
            ),
            (
                NativeType::Named,
                vec![ColumnType::Text],
                "x::text",
                PhysicalType::String,
            ),
        ];
        for (native, types, sql, physical) in accepted {
            assert_eq!(
                convert(Dialect::Postgres, "x", native, &types).unwrap(),
                (sql.to_owned(), physical)
            );
        }
        for (native, wanted) in [
            (NativeType::Text, ColumnType::Integer),
            (NativeType::Text, ColumnType::Date),
            (NativeType::Numeric { scale: Some(2) }, ColumnType::Integer),
            (NativeType::Numeric { scale: None }, ColumnType::Integer),
            (NativeType::Float, ColumnType::Text),
            (NativeType::Unsupported, ColumnType::Text),
        ] {
            for dialect in [Dialect::Postgres, Dialect::SqlServer] {
                assert!(
                    convert(dialect, "x", native, &[wanted]).is_err(),
                    "{native:?}"
                );
            }
        }
    }

    #[test]
    fn sql_server_statements_use_its_own_syntax() {
        let compare = |column, literal| RowFilter::Compare {
            column: reference("o", column),
            comparison: Comparison::Ge,
            literal,
        };
        let mut source = source(
            table("db]o", "orders", "o"),
            vec![
                compare("name", SourceLiteral::Text("O'Neil\\".into())),
                compare("active", SourceLiteral::Boolean(true)),
                compare("day", SourceLiteral::Date("2026-01-31".into())),
                compare("at", SourceLiteral::DateTime("2026-01-31T10:20:30".into())),
                RowFilter::Any { items: Vec::new() },
            ],
        );
        source.server.connector = SourceConnector::SqlServer;
        let statement = Statement::new(&source);
        let (sql, physical) = convert(
            statement.dialect(),
            &statement.column(&source.columns[0].from).unwrap(),
            NativeType::ZonedTimestamp,
            &[ColumnType::DateTime],
        )
        .unwrap();
        let columns = [Projection {
            name: "Id".into(),
            sql,
            physical,
        }];
        assert_eq!(
            statement.select(&columns, 11).unwrap(),
            "SELECT TOP (11) CAST(SWITCHOFFSET(t0.[i\"d], 0) AS datetime2(6)) AS c0 \
             FROM [db]]o].[orders] AS t0 WHERE t0.[name] >= N'O''Neil\\' \
             AND t0.[active] >= CAST(1 AS bit) AND t0.[day] >= CAST('2026-01-31' AS date) \
             AND t0.[at] >= CAST('2026-01-31T10:20:30' AS datetime2) AND (1 = 0)"
        );
    }

    #[test]
    fn custom_sql_cannot_leave_its_parentheses() {
        for accepted in [
            "SELECT 1 AS a",
            "SELECT (1) AS [a)], ')' AS b, 'it''s (' AS c -- )\n FROM t",
            "SELECT \")\" FROM t WHERE x IN (SELECT ')')",
            "SELECT 1 /* a ) /* ' */ [ */ AS a",
        ] {
            assert!(
                closes_its_parentheses(accepted, Dialect::SqlServer),
                "{accepted}"
            );
        }
        for refused in [
            "SELECT 1 AS a) AS t DROP TABLE x SELECT * FROM (SELECT 1 AS a",
            "SELECT 1 -- \r) AS t DROP TABLE x --\n",
            "SELECT 1 /* ' */ ) AS t DROP TABLE x --'",
            "SELECT 1 /* a /* b */",
            "SELECT 'a",
            "SELECT [a",
            "SELECT (1",
        ] {
            assert!(
                !closes_its_parentheses(refused, Dialect::SqlServer),
                "{refused}"
            );
        }
        for accepted in [
            "SELECT a[1], ')' AS b FROM t",
            "SELECT regexp_replace(a, '\\d+', '') FROM t -- )\r\n WHERE (b = 1)",
            "SELECT $$ ) $$, $x$ $$ ) $x$, a$1 FROM t",
            "SELECT E'\\' )', \")\" /* ) /* ' */ */ FROM t",
        ] {
            assert!(
                closes_its_parentheses(accepted, Dialect::Postgres),
                "{accepted}"
            );
        }
        for refused in [
            "SELECT 1) AS t, (SELECT 2",
            "SELECT a[1 ) AS t, (SELECT 2]",
            "SELECT E'\\'' ) AS t, (SELECT '1'",
            "SELECT '\\' ) AS t, (SELECT '1'",
            "SELECT $a$ ' $a$ ) AS t, (SELECT $b$ ' $b$",
            "SELECT $a$ )",
            "SELECT 1 -- \r) AS t, (SELECT 2",
        ] {
            assert!(
                !closes_its_parentheses(refused, Dialect::Postgres),
                "{refused}"
            );
        }
    }
}
