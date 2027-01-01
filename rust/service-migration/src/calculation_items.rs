use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::Range;

use dataviz_pbip_dax::tokens::{self, Kind, Token};
use dataviz_pycompat::casefold;

const MAX_FORMULA_BYTES: usize = 16_384;
const SELECTED: &str = "selectedmeasure";

#[derive(Debug, Default)]
pub struct CalculationGroup {
    pub table: String,
    pub columns: Vec<(String, Option<String>)>,
    pub items: Vec<(String, String)>,
    pub selections: Vec<String>,
}

impl CalculationGroup {
    fn item_column(&self) -> Option<String> {
        let sourced = self.columns.iter().find(|(_, source)| {
            source
                .as_deref()
                .is_some_and(|source| casefold(source) == "name")
        });
        let only = match self.columns.as_slice() {
            [(name, None)] => Some(name),
            _ => None,
        };
        sourced.map(|(name, _)| name).or(only).map(|n| casefold(n))
    }
}

#[derive(Debug)]
struct Group {
    column: Option<String>,
    items: BTreeMap<String, (String, String)>,
}

#[derive(Debug)]
pub struct CalculationItems {
    groups: HashMap<String, Group>,
    measures: HashMap<String, Option<String>>,
}

fn tokenize(text: &str) -> Option<Vec<Token>> {
    (text.len() <= MAX_FORMULA_BYTES)
        .then(|| tokens::tokenize(text))
        .flatten()
}

fn arguments(tokens: &[Token], open: usize) -> Option<(Vec<Range<usize>>, usize)> {
    if !tokens.get(open)?.is(Kind::Symbol, "(") {
        return None;
    }
    let mut found = Vec::new();
    let mut depth = 0_usize;
    let mut start = open + 1;
    for (index, token) in tokens.iter().enumerate().skip(open) {
        if token.kind != Kind::Symbol {
            continue;
        }
        match token.name.as_str() {
            "(" | "{" => depth += 1,
            ")" | "}" => {
                depth -= 1;
                if depth == 0 {
                    found.push(start..index);
                    return Some((found, index));
                }
            }
            "," if depth == 1 => {
                found.push(start..index);
                start = index + 1;
            }
            _ => {}
        }
    }
    None
}

fn is_unchanged(selection: &str) -> bool {
    tokenize(selection).is_some_and(|tokens| match tokens.as_slice() {
        [name, open, close] => {
            name.is(Kind::Word, SELECTED)
                && open.is(Kind::Symbol, "(")
                && close.is(Kind::Symbol, ")")
        }
        _ => false,
    })
}

fn with_measure(
    item: &str,
    measure: &Token,
    shown: &str,
    canonical: &str,
    measures: &HashMap<String, Option<String>>,
    declared: &HashSet<&str>,
) -> Option<String> {
    let tokens = tokenize(item)?;
    let mut body = String::new();
    let mut copied = 0;
    for (index, token) in tokens.iter().enumerate() {
        if token.start < copied {
            continue;
        }
        let is_word = token.kind == Kind::Word;
        if token.is(Kind::Text, &measure.name) || is_word && declared.contains(token.name.as_str())
        {
            return None;
        }
        if !is_word || !token.name.trim_start_matches("is").starts_with(SELECTED) {
            continue;
        }
        let (args, end) = arguments(&tokens, index + 1)?;
        body.push_str(&item[copied..token.start]);
        match token.name.as_str() {
            SELECTED if end == index + 2 => body.push_str(shown),
            "selectedmeasurename" if end == index + 2 => {
                body.push('"');
                body.push_str(&canonical.replace('"', "\"\""));
                body.push('"');
            }
            "isselectedmeasure" => {
                let mut matched = false;
                for arg in args {
                    let [candidate] = &tokens[arg] else {
                        return None;
                    };
                    if candidate.kind != Kind::Bracket {
                        return None;
                    }
                    measures.get(&candidate.name)?.as_ref()?;
                    matched |= candidate.name == measure.name;
                }
                body.push_str(if matched { "TRUE()" } else { "FALSE()" });
            }
            _ => return None,
        }
        copied = tokens[end].end;
        if body.len() > MAX_FORMULA_BYTES {
            return None;
        }
    }
    body.push_str(&item[copied..]);
    Some(body)
}

impl CalculationItems {
    pub fn new(groups: Vec<CalculationGroup>, measures: &[String]) -> Self {
        let is_neutral = groups
            .iter()
            .flat_map(|group| &group.selections)
            .all(|selection| is_unchanged(selection));
        let groups = groups.into_iter().map(|group| {
            let column = group.item_column();
            let mut items = BTreeMap::new();
            if is_neutral {
                for (name, body) in group.items {
                    if items.insert(casefold(&name), (name, body)).is_some() {
                        items.clear();
                        break;
                    }
                }
            }
            (casefold(&group.table), Group { column, items })
        });
        let mut names = HashMap::new();
        for name in measures {
            names
                .entry(casefold(name))
                .and_modify(|value| *value = None)
                .or_insert_with(|| Some(name.clone()));
        }
        Self {
            groups: groups.collect(),
            measures: names,
        }
    }

    fn chosen(&self, filter: &[Token]) -> Option<&str> {
        let (table, column, item) = match filter {
            [table, column, equals, item] if equals.is(Kind::Symbol, "=") => (table, column, item),
            [table, column, op, left, item, right]
                if op.is(Kind::Word, "in")
                    && left.is(Kind::Symbol, "{")
                    && right.is(Kind::Symbol, "}") =>
            {
                (table, column, item)
            }
            [
                function,
                open,
                left,
                item,
                right,
                comma,
                table,
                column,
                close,
            ] if function.is(Kind::Word, "treatas")
                && open.is(Kind::Symbol, "(")
                && left.is(Kind::Symbol, "{")
                && right.is(Kind::Symbol, "}")
                && comma.is(Kind::Symbol, ",")
                && close.is(Kind::Symbol, ")") =>
            {
                (table, column, item)
            }
            _ => return None,
        };
        let group = matches!(table.kind, Kind::Table | Kind::Word)
            .then(|| self.groups.get(&table.name))
            .flatten()?;
        let is_item = column.kind == Kind::Bracket
            && group.column.as_ref() == Some(&column.name)
            && item.kind == Kind::Text;
        is_item
            .then(|| group.items.get(&item.name).map(|(_, body)| body.as_str()))
            .flatten()
    }

    fn names_group(&self, tokens: &[Token]) -> bool {
        tokens.iter().enumerate().any(|(index, token)| {
            let is_table = match token.kind {
                Kind::Table => true,
                Kind::Word => !tokens
                    .get(index + 1)
                    .is_some_and(|next| next.is(Kind::Symbol, "(")),
                _ => false,
            };
            is_table && self.groups.contains_key(&token.name)
        })
    }

    fn selected_by_column(&self, expression: &str, tokens: &[Token]) -> Option<String> {
        let [
            calc,
            open,
            measure,
            sep,
            treat,
            left,
            distinct,
            start,
            source,
            field,
            end,
            comma,
            table,
            column,
            right,
            close,
        ] = tokens
        else {
            return None;
        };
        if !calc.is(Kind::Word, "calculate")
            || !treat.is(Kind::Word, "treatas")
            || !distinct.is(Kind::Word, "distinct")
            || ![open, left, start].iter().all(|t| t.is(Kind::Symbol, "("))
            || ![end, right, close].iter().all(|t| t.is(Kind::Symbol, ")"))
            || ![sep, comma].iter().all(|t| t.is(Kind::Symbol, ","))
            || ![source, table]
                .iter()
                .all(|t| matches!(t.kind, Kind::Word | Kind::Table))
            || ![measure, field, column]
                .iter()
                .all(|t| t.kind == Kind::Bracket)
            || self.groups.contains_key(&source.name)
        {
            return None;
        }
        let group = self.groups.get(&table.name)?;
        if group.column.as_ref()? != &column.name || !(1..=12).contains(&group.items.len()) {
            return None;
        }
        let canonical = self.measures.get(&measure.name)?.as_ref()?;
        let shown = &expression[measure.start..measure.end];
        let key = &expression[source.start..field.end];
        let mut cases = Vec::new();
        let mut hits = Vec::new();
        let declared = HashSet::new();
        for (name, item) in group.items.values() {
            if name.trim().is_empty() || name.len() > MAX_FORMULA_BYTES {
                return None;
            }
            let body = with_measure(item, measure, shown, canonical, &self.measures, &declared)?;
            let label = name.replace('"', "\"\"");
            let test = format!("COUNTROWS(FILTER(DISTINCT({key}), {key} = \"{label}\")) > 0");
            hits.push(format!("IF({test}, 1, 0)"));
            cases.push(format!("{test}, (\n{body}\n)"));
        }
        let result = format!(
            "IF({} = 1, SWITCH(TRUE(), {}, {shown}), {shown})",
            hits.join(" + "),
            cases.join(", ")
        );
        (!self.names_group(&tokenize(&result)?)).then_some(result)
    }

    fn applied(
        &self,
        expression: &str,
        tokens: &[Token],
        arguments: &[Range<usize>],
        declared: &HashSet<&str>,
    ) -> Option<(String, Vec<String>)> {
        let (first, filters) = arguments.split_first()?;
        let [measure] = &tokens[first.clone()] else {
            return None;
        };
        if measure.kind != Kind::Bracket {
            return None;
        }
        let canonical = self.measures.get(&measure.name)?.as_ref()?;
        let (place, item) = filters
            .iter()
            .enumerate()
            .find_map(|(place, filter)| Some((place, self.chosen(&tokens[filter.clone()])?)))?;
        let shown = &expression[measure.start..measure.end];
        let body = with_measure(item, measure, shown, canonical, &self.measures, declared)?;
        let mut others = Vec::new();
        for (index, filter) in filters.iter().enumerate() {
            let filter = &tokens[filter.clone()];
            if index != place {
                others.push(expression[filter.first()?.start..filter.last()?.end].to_owned());
            }
        }
        Some((body, others))
    }

    pub fn inlined(&self, expression: &str) -> Option<String> {
        if self.groups.is_empty() {
            return None;
        }
        let tokens = tokenize(expression)?;
        if let Some(body) = self.selected_by_column(expression, &tokens) {
            return Some(body);
        }
        let declared: HashSet<&str> = tokens
            .windows(2)
            .filter(|pair| pair[0].is(Kind::Word, "var"))
            .map(|pair| pair[1].name.as_str())
            .collect();
        let mut result = String::new();
        let mut copied = 0;
        let mut index = 0;
        while let Some(token) = tokens.get(index) {
            index += 1;
            if !token.is(Kind::Word, "calculate") {
                continue;
            }
            let Some((given, close)) = arguments(&tokens, index) else {
                continue;
            };
            let Some((body, filters)) = self.applied(expression, &tokens, &given, &declared) else {
                continue;
            };
            result.push_str(&expression[copied..token.start]);
            if index == 1 && close + 1 == tokens.len() && filters.is_empty() {
                result.push_str(&body);
            } else {
                result.push_str("CALCULATE((\n");
                result.push_str(&body);
                result.push_str("\n)");
                for filter in filters {
                    result.push_str(", ");
                    result.push_str(&filter);
                }
                result.push(')');
            }
            if result.len() > MAX_FORMULA_BYTES {
                return None;
            }
            copied = tokens[close].end;
            index = close + 1;
        }
        if copied == 0 {
            return None;
        }
        result.push_str(&expression[copied..]);
        (!self.names_group(&tokenize(&result)?)).then_some(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn group(selections: &[&str]) -> CalculationGroup {
        let items = [
            (
                "PY",
                "CALCULATE(SELECTEDMEASURE(), Dates[Year] = 1) // last",
            ),
            (
                "Diff",
                "VAR x = selectedmeasure ( ) /* SELECTEDMEASURE() */ RETURN x - SELECTEDMEASURE()",
            ),
            ("Name", "SELECTEDMEASURENAME()"),
            ("Is", "IF(ISSELECTEDMEASURE([Sales]), 1)"),
            ("Either", "ISSELECTEDMEASURE([Sales],[A]]b])"),
            ("Unknown", "ISSELECTEDMEASURE([Missing])"),
            (
                "Again",
                "CALCULATE(SELECTEDMEASURE(), 'Shift'[Item] = \"PY\")",
            ),
            (
                "Alias",
                "SUMX(ADDCOLUMNS(T, \"Sales\", 1), SELECTEDMEASURE())",
            ),
        ];
        CalculationGroup {
            table: "Shift".into(),
            columns: vec![
                ("Item".into(), Some("Name".into())),
                ("Order".into(), Some("Ordinal".into())),
            ],
            items: items.map(|(name, text)| (name.into(), text.into())).into(),
            selections: selections.iter().map(|text| (*text).into()).collect(),
        }
    }

    fn inlined(expression: &str) -> Option<String> {
        let measures = ["Sales".to_owned(), "A]b".to_owned()];
        CalculationItems::new(vec![group(&["SELECTEDMEASURE( )"])], &measures).inlined(expression)
    }

    #[test]
    fn selected_measure_identity_uses_the_model_spelling_and_escapes_quotes() {
        assert_eq!(
            inlined(r#"CALCULATE([sales], Shift[Item] = "Name")"#).as_deref(),
            Some("\"Sales\"")
        );
        assert_eq!(
            inlined(r#"CALCULATE([Sales], Shift[Item] = "Is")"#).as_deref(),
            Some("IF(TRUE(), 1)")
        );
        assert_eq!(
            inlined(r#"CALCULATE([A]]b], Shift[Item] = "Is")"#).as_deref(),
            Some("IF(FALSE(), 1)")
        );
        assert_eq!(
            inlined(r#"CALCULATE([A]]b], Shift[Item] = "Either")"#).as_deref(),
            Some("TRUE()")
        );
        let expression = r#"CALCULATE([a"b], Shift[Item] = "Name")"#;
        let names = [String::from("A\"B"), String::from("a\"b")];
        assert_eq!(
            CalculationItems::new(vec![group(&[])], &names[..1])
                .inlined(expression)
                .as_deref(),
            Some("\"A\"\"B\"")
        );
        assert_eq!(
            CalculationItems::new(vec![group(&[])], &names).inlined(expression),
            None
        );
    }

    #[test]
    fn a_chosen_item_is_written_around_the_measure() {
        for (expression, expected) in [
            (
                "// note\ncalculate ( [Sales], 'shift'[ITEM] = \"py\" )",
                "// note\nCALCULATE([Sales], Dates[Year] = 1) // last",
            ),
            (
                "CALCULATE([A]]b], Shift[Item] = \"Diff\")",
                "VAR x = [A]]b] /* SELECTEDMEASURE() */ RETURN x - [A]]b]",
            ),
            (
                "1 + CALCULATE([Sales], T[a] = 1, Shift[Item] = \"PY\", ALL(T))",
                "1 + CALCULATE((\nCALCULATE([Sales], Dates[Year] = 1) // last\n), T[a] = 1, ALL(T))",
            ),
            (
                "VAR y = 1 RETURN CALCULATE([Sales], Shift[Item] = \"PY\") - y",
                "VAR y = 1 RETURN CALCULATE((\nCALCULATE([Sales], Dates[Year] = 1) // last\n)) - y",
            ),
        ] {
            assert_eq!(inlined(expression).as_deref(), Some(expected));
        }
    }

    #[test]
    fn singleton_item_filters_preserve_the_other_calculate_arguments() {
        for selector in [
            "'Shift'[Item] IN { \"PY\" }",
            "TreatAs({/* only */ \"py\"}, Shift[ITEM])",
        ] {
            let expression =
                format!("CALCULATE([Sales], T[a] IN {{1, 2}}, {selector}, KEEPFILTERS(T[b] = 3))");
            assert_eq!(
                inlined(&expression).as_deref(),
                Some(
                    "CALCULATE((\nCALCULATE([Sales], Dates[Year] = 1) // last\n), T[a] IN {1, 2}, KEEPFILTERS(T[b] = 3))"
                )
            );
        }
    }

    #[test]
    fn column_selection_requires_unique_items_and_a_neutral_fallback() {
        let expression = "CALCULATE([Sales], TREATAS(DISTINCT('Choices'[Key]), Shift[Item]))";
        let expand =
            |group| CalculationItems::new(vec![group], &["Sales".into()]).inlined(expression);
        let mut shift = group(&[]);
        shift.items = vec![("A\"B".into(), "SELECTEDMEASURE() + 1".into())];
        assert!(expand(shift).unwrap().contains("\"A\"\"B\""));
        let mut shift = group(&[]);
        shift.items = vec![("Now".into(), "1".into()), ("NOW".into(), "2".into())];
        assert_eq!(expand(shift), None);
        let mut shift = group(&["BLANK()"]);
        shift.items.truncate(1);
        assert_eq!(expand(shift), None);
    }

    #[test]
    fn ambiguous_or_dynamic_item_filters_are_left_alone() {
        for selector in [
            "Shift[Item] IN {\"PY\", \"Diff\"}",
            "Shift[Item] IN { [Sales] }",
            "Shift[Item] IN {\"Missing\"}",
            "KEEPFILTERS(Shift[Item] IN {\"PY\"})",
            "TREATAS({\"PY\", \"Diff\"}, Shift[Item])",
            "TREATAS(VALUES(T[a]), Shift[Item])",
            "TREATAS({\"PY\"}, Shift[Order])",
            "TREATAS({\"PY\"}, Shift[Item], T[a])",
            "TREATAS({\"PY\"}, Shift[Item]), Shift[Item] IN {\"Diff\"}",
        ] {
            let expression = format!("CALCULATE([Sales], {selector})");
            assert_eq!(inlined(&expression), None, "{expression}");
        }
    }

    #[test]
    fn uses_without_an_exact_meaning_are_left_alone() {
        for expression in [
            "[Sales]",
            "SELECTEDVALUE(Shift[Item])",
            "CALCULATE([Sales], Shift[Item] = \"Other\")",
            "CALCULATE([Sales], Shift[Order] = \"PY\")",
            "CALCULATE([Sales], Shift[Item] = T[a])",
            "CALCULATE([Unknown], Shift[Item] = \"PY\")",
            "CALCULATE(T[Sales], Shift[Item] = \"PY\")",
            "CALCULATE([Sales] + 1, Shift[Item] = \"PY\")",
            "CALCULATE([Sales], Shift[Item] = \"Unknown\")",
            "CALCULATE([Sales], Shift[Item] = \"Again\")",
            "CALCULATE([Sales], Shift[Item] = \"Alias\")",
            "VAR x = 1 RETURN CALCULATE([Sales], Shift[Item] = \"Diff\") - x",
            "CALCULATE([Sales], Shift[Item] = \"PY\", ALL(Shift))",
            "CALCULATE([Sales], Shift[Item] = \"PY\") + COUNTROWS(Shift)",
            "CALCULATE([Sales], Shift[Item] = \"PY\"",
        ] {
            assert_eq!(inlined(expression), None, "{expression}");
        }
        let measures = ["Sales".to_owned()];
        let chosen = "CALCULATE([Sales], Shift[Item] = \"PY\")";
        let changed = CalculationItems::new(vec![group(&["SELECTEDMEASURE() * 2"])], &measures);
        assert_eq!(changed.inlined(chosen), None);
        let long = format!("{chosen}{}", " ".repeat(MAX_FORMULA_BYTES));
        assert_eq!(inlined(&long), None);
    }
}
