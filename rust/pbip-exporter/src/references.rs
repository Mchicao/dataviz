use crate::model::{SemanticModel, casefold_str};
use dataviz_pbip_dax::tokens::{Kind, Token, tokenize};
use std::collections::{HashMap, HashSet};

const WORDS: [&str; 50] = [
    "and",
    "asc",
    "binary",
    "blanks",
    "boolean",
    "both",
    "by",
    "currency",
    "datetime",
    "day",
    "decimal",
    "default",
    "dense",
    "desc",
    "double",
    "false",
    "first",
    "hour",
    "in",
    "integer",
    "keep",
    "last",
    "minute",
    "month",
    "monday",
    "none",
    "not",
    "oneway",
    "oneway_leftfiltersright",
    "oneway_rightfiltersleft",
    "or",
    "order",
    "quarter",
    "reset",
    "return",
    "second",
    "skip",
    "start",
    "at",
    "string",
    "text",
    "true",
    "var",
    "variant",
    "week",
    "year",
    "alphabetical",
    "abs",
    "rel",
    "int64",
];

pub(crate) struct KnownNames {
    tables: HashMap<String, HashSet<String>>,
    measures: HashSet<String>,
}

fn is_made_by_a_function(name: &str) -> bool {
    let digits = name.strip_prefix("value");
    name == "date" || digits.is_some_and(|rest| rest.chars().all(|c| c.is_ascii_digit()))
}

impl KnownNames {
    pub(crate) fn of(model: &SemanticModel) -> Self {
        let mut tables: HashMap<String, HashSet<String>> = HashMap::new();
        for entity in &model.entities {
            let columns = entity.fields.iter().map(|field| casefold_str(&field.name));
            tables
                .entry(casefold_str(&entity.name))
                .or_default()
                .extend(columns);
        }
        let metrics = model.metrics.iter().map(|metric| &metric.name);
        let parameters = model.parameters.iter().map(|parameter| &parameter.name);
        Self {
            tables,
            measures: metrics
                .chain(parameters)
                .map(|name| casefold_str(name))
                .collect(),
        }
    }

    pub(crate) fn resolve(&self, dax: &str, own_table: &str) -> bool {
        let Some(tokens) = tokenize(dax) else {
            return false;
        };
        let after_var = tokens
            .windows(2)
            .filter(|pair| pair[0].is(Kind::Word, "var"));
        let declared: HashSet<&str> = after_var.map(|pair| pair[1].name.as_str()).collect();
        let mut local: HashSet<&str> = tokens
            .iter()
            .filter(|token| token.kind == Kind::Text)
            .map(|token| token.name.as_str())
            .collect();
        let own_table = casefold_str(own_table);
        let named = tokens
            .iter()
            .filter(|token| matches!(token.kind, Kind::Table | Kind::Word))
            .map(|token| token.name.as_str());
        for table in named.chain([own_table.as_str()]) {
            local.extend(
                self.tables
                    .get(table)
                    .into_iter()
                    .flatten()
                    .map(String::as_str),
            );
        }
        let mut before: Option<&Token> = None;
        for (index, token) in tokens.iter().enumerate() {
            let next = tokens.get(index + 1);
            let is_known = match token.kind {
                Kind::Table => self.holds(token, next),
                Kind::Word => {
                    next.is_some_and(|next| next.is(Kind::Symbol, "("))
                        || declared.contains(token.name.as_str())
                        || before.is_some_and(|before| {
                            before.end == token.start && before.name.chars().all(char::is_numeric)
                        })
                        || self.holds(token, next)
                        || WORDS.contains(&token.name.as_str())
                }
                Kind::Bracket => {
                    let is_part = before.is_some_and(|before| before.is(Kind::Symbol, "."));
                    let is_qualified = before.is_some_and(|before| {
                        before.kind == Kind::Table
                            || before.kind == Kind::Word
                                && (declared.contains(before.name.as_str())
                                    || self.tables.contains_key(&before.name))
                    });
                    !is_part
                        && (is_qualified
                            || self.measures.contains(&token.name)
                            || local.contains(token.name.as_str())
                            || is_made_by_a_function(&token.name))
                }
                Kind::Text | Kind::Symbol => true,
            };
            if !is_known {
                return false;
            }
            before = Some(token);
        }
        true
    }

    fn holds(&self, table: &Token, next: Option<&Token>) -> bool {
        let Some(columns) = self.tables.get(&table.name) else {
            return false;
        };
        next.filter(|next| next.kind == Kind::Bracket)
            .is_none_or(|next| columns.contains(&next.name) || self.measures.contains(&next.name))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_formula_is_kept_only_when_every_name_exists() {
        let names = |items: &[&str]| items.iter().map(|item| (*item).to_owned()).collect();
        let known = KnownNames {
            tables: HashMap::from([
                ("sales".to_owned(), names(&["amount", "a]b"])),
                ("date".to_owned(), names(&["day"])),
            ]),
            measures: names(&["total"]),
        };
        for dax in [
            "SUM(Sales[Amount]) + 'sales'[A]]b] * 1e5 // Gone[x]",
            "VAR t = ADDCOLUMNS(VALUES('Date'[Day]), \"x\", [Total]) RETURN MAXX(t, [x]) + COUNTROWS(t)",
            "CALCULATE([Total], DATEADD('Date'[Day], -1, MONTH), Sales)",
            "SUMX({1, 2}, [Value]) + SUMX(CALENDAR(1, 2), [Date]) + Sales[Total]",
            "IF([Total] > 0, \"Gone\", BLANK()) && TRUE",
        ] {
            assert!(known.resolve(dax, ""), "{dax}");
        }
        for dax in [
            "SUM(Gone[Amount])",
            "SUM(Sales[Gone])",
            "COUNTROWS('Gone')",
            "COUNTROWS(Gone)",
            "[Gone]",
            "[Day]",
            "SUM('Date'[Day].[Month])",
            "VAR x = 1 RETURN [Gone] + x",
            "\"open",
        ] {
            assert!(!known.resolve(dax, ""), "{dax}");
        }
        assert!(known.resolve("[Amount] * 2", "Sales"));
    }
}
