use super::accumulated::running;
use super::shares::{View, aggregate, parts};
use regex::Regex;
use std::collections::{BTreeMap, BTreeSet};

type Refused<T> = Result<T, &'static str>;

const MAX_FORMULA: usize = 16 * 1024;
const MAX_NESTED: usize = 8;
const DIRECTION: &str = "direction";
const FUNCTION: &str = "function";
const NESTED: &str = "nested";
const SUPPORTED: [&str; 17] = [
    "FIRST",
    "INDEX",
    "LAST",
    "LOOKUP",
    "RANK",
    "RANK_DENSE",
    "RANK_MODIFIED",
    "RANK_PERCENTILE",
    "RANK_UNIQUE",
    "SIZE",
    "TOTAL",
    "WINDOW_AVG",
    "WINDOW_COUNT",
    "WINDOW_MAX",
    "WINDOW_MEDIAN",
    "WINDOW_MIN",
    "WINDOW_SUM",
];
const RUNNING: [&str; 6] = [
    "RUNNING_AVG",
    "RUNNING_COUNT",
    "RUNNING_MAX",
    "RUNNING_MIN",
    "RUNNING_PRODUCT",
    "RUNNING_SUM",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Along {
    pub base: String,
    pub operation: String,
    pub label: String,
    pub formula: String,
    pub fields: Vec<String>,
    pub kind: Kind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Value,
    Percent,
    Place,
    Calculation,
}

#[derive(Default)]
pub struct Spec {
    pub attributes: BTreeMap<String, String>,
    pub order: Vec<String>,
    pub offset: Option<String>,
    pub is_plain: bool,
}

pub struct Calculations<'a> {
    pub formulas: BTreeMap<String, String>,
    pub functions: &'a Regex,
    pub attributes: &'a Regex,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Shelf {
    Rows,
    Columns,
    Marks,
}

#[derive(Clone, PartialEq, Eq)]
struct Dimension {
    continuous: bool,
    key: String,
    field: String,
    label: String,
    base: String,
    shelf: Shelf,
}

#[derive(PartialEq, Eq)]
struct Address {
    along: Vec<Dimension>,
    every: Vec<Dimension>,
    is_whole: bool,
}

struct Placed {
    dimensions: Vec<Dimension>,
    names: Option<Shelf>,
    filled: BTreeSet<String>,
}

fn base_of(name: &str) -> &str {
    name.rsplit_once(" (")
        .filter(|(_, part)| {
            super::DATE_PARTS
                .iter()
                .any(|known| part.strip_suffix(')') == Some(known.1))
        })
        .map_or(name, |(base, _)| base)
}

fn key_of(prefix: &str, name: &str) -> Option<String> {
    match prefix {
        "none" => Some(format!("[{name}]")),
        "yr" => Some(format!("YEAR([{name}])")),
        _ => None,
    }
}

impl Placed {
    fn read(view: &View, filled: &BTreeSet<String>) -> Refused<Self> {
        let mut placed = Self {
            dimensions: Vec::new(),
            names: None,
            filled: filled.clone(),
        };
        for (shelf, pills) in [
            (Shelf::Rows, &view.rows),
            (Shelf::Columns, &view.columns),
            (Shelf::Marks, &view.marks),
        ] {
            for pill in pills {
                if [":Measure Names", "Measure Names"].contains(&pill.as_str()) {
                    placed.names.get_or_insert(shelf);
                    continue;
                }
                if super::is_virtual_pill(pill) {
                    continue;
                }
                let (prefix, name) = parts(pill).ok_or(DIRECTION)?;
                if super::AGGREGATES.contains(&prefix) || super::shares::is_running(prefix) {
                    continue;
                }
                let key = key_of(prefix, name)
                    .filter(|_| !name.contains(['[', ']']))
                    .ok_or(DIRECTION)?;
                if placed.dimensions.iter().any(|known| known.key == key) {
                    continue;
                }
                placed.dimensions.push(Dimension {
                    continuous: pill.ends_with(":qk") || pill.contains(":qk:"),
                    key,
                    field: name.to_owned(),
                    label: if prefix == "yr" {
                        format!("{name} (year)")
                    } else {
                        name.to_owned()
                    },
                    base: base_of(name).to_owned(),
                    shelf,
                });
            }
        }
        Ok(placed)
    }

    fn on(&self, shelf: Shelf) -> Vec<Dimension> {
        self.dimensions
            .iter()
            .filter(|dimension| dimension.shelf == shelf)
            .cloned()
            .collect()
    }

    fn named(&self, field: &str) -> Refused<Vec<Dimension>> {
        if [":Measure Names", "Measure Names"].contains(&field) {
            return Err("names");
        }
        let key = parts(field).map(|(prefix, name)| key_of(prefix, name));
        Ok(self
            .dimensions
            .iter()
            .filter(|dimension| match &key {
                Some(key) => key.as_ref() == Some(&dimension.key),
                None => dimension.base == field,
            })
            .cloned()
            .collect())
    }

    fn address(&self, spec: &Spec) -> Refused<Address> {
        if !spec.is_plain {
            return Err("sorted");
        }
        let given = |key: &str| spec.attributes.get(key).map(String::as_str);
        let near = |shelf: Shelf| {
            if self.names == Some(shelf) {
                return Err("names");
            }
            Ok(self.on(shelf))
        };
        let or_marks = |found: Vec<Dimension>| {
            if found.is_empty() {
                self.on(Shelf::Marks)
            } else {
                found
            }
        };
        let last = |found: Vec<Dimension>| -> Vec<Dimension> {
            found.last().cloned().into_iter().collect()
        };
        let mut along: Vec<Dimension> = match given("ordering-type").unwrap_or("") {
            "Rows" => or_marks(near(Shelf::Columns)?),
            "Columns" => or_marks(near(Shelf::Rows)?),
            "RowInPane" => last(near(Shelf::Columns)?),
            "ColumnInPane" => last(near(Shelf::Rows)?),
            "CellInPane" => self.on(Shelf::Marks),
            "Field" => {
                let field = given("ordering-field").map(str::to_owned);
                let mut found: Vec<Dimension> = Vec::new();
                for field in spec.order.iter().chain(&field) {
                    for dimension in self.named(field)? {
                        if !found.contains(&dimension) {
                            found.push(dimension);
                        }
                    }
                }
                found
            }
            _ => return Err(DIRECTION),
        };
        let position = |along: &[Dimension], field: &str| {
            let found = self.named(field)?;
            along
                .iter()
                .position(|dimension| found.contains(dimension))
                .ok_or(DIRECTION)
        };
        if let Some(field) = given("level-break") {
            let index = position(&along, field)?;
            along.drain(..=index);
        }
        let mut finer = Vec::new();
        if let Some(field) = given("level-address") {
            let index = position(&along, field)?;
            finer = along.split_off(index + 1);
        }
        if along.is_empty() {
            return Err(DIRECTION);
        }
        if along
            .iter()
            .any(|dimension| self.filled.contains(&dimension.base))
        {
            return Err("dates");
        }
        let check_grid = along.iter().any(|item| item.shelf != Shelf::Marks)
            && !matches!(along.as_slice(), [item] if item.continuous);
        let every = self
            .dimensions
            .iter()
            .filter(|dimension| {
                !along.contains(dimension)
                    && (finer.contains(dimension)
                        || (check_grid && along.iter().all(|item| item.shelf != dimension.shelf)))
            })
            .cloned()
            .collect();
        Ok(Address {
            is_whole: self.dimensions.len() == along.len(),
            along,
            every,
        })
    }
}

fn argument_count(text: &str) -> usize {
    let mut depth = 0;
    let mut count = 1;
    let mut quote = None;
    for letter in text.chars() {
        match (quote, letter) {
            (Some(open), _) => {
                if letter == open {
                    quote = None;
                }
            }
            (None, '\'' | '"') => quote = Some(letter),
            (None, '[') => quote = Some(']'),
            (None, '(' | '{') => depth += 1,
            (None, ')' | '}') if depth == 0 => return count,
            (None, ')' | '}') => depth -= 1,
            (None, ',') if depth == 0 => count += 1,
            _ => {}
        }
    }
    count
}

impl Calculations<'_> {
    fn reads_table(&self, name: &str) -> bool {
        self.formulas
            .get(name)
            .is_some_and(|formula| self.functions.is_match(formula))
    }

    fn inlined(&self, name: &str, depth: usize) -> Refused<String> {
        let formula = self.formulas.get(name).ok_or(FUNCTION)?;
        if depth > MAX_NESTED {
            return Err(NESTED);
        }
        let mut text = running(formula).unwrap_or_else(|| formula.clone());
        for nested in self.formulas.keys() {
            let reference = format!("[{nested}]");
            if nested != name && self.reaches_table(nested, 0) && text.contains(&reference) {
                let inner = self.inlined(nested, depth + 1)?;
                text = text.replace(&reference, &format!("(\n{inner}\n)"));
            }
            if text.len() > MAX_FORMULA {
                return Err(FUNCTION);
            }
        }
        Ok(text)
    }

    fn reaches_table(&self, name: &str, depth: usize) -> bool {
        self.reads_table(name)
            || (depth < MAX_NESTED
                && self.formulas.get(name).is_some_and(|formula| {
                    self.formulas.keys().any(|nested| {
                        nested != name
                            && formula.contains(&format!("[{nested}]"))
                            && self.reaches_table(nested, depth + 1)
                    })
                }))
    }

    fn is_computed_whole(&self, formula: &str) -> bool {
        self.functions.captures_iter(formula).all(|found| {
            let rest = &formula[found.get(0).map_or(0, |call| call.end())..];
            match found[1].to_ascii_uppercase().as_str() {
                "SIZE" => true,
                "WINDOW_MAX" | "WINDOW_MIN" | "WINDOW_SUM" => argument_count(rest) == 1,
                _ => false,
            }
        })
    }

    fn check(&self, formula: &str) -> Refused<()> {
        for found in self.functions.captures_iter(formula) {
            let function = found[1].to_ascii_uppercase();
            if function == "PREVIOUS_VALUE" {
                return Err("recursive");
            }
            if !SUPPORTED.contains(&function.as_str()) && !RUNNING.contains(&function.as_str()) {
                return Err(FUNCTION);
            }
        }
        Ok(())
    }
}

fn quick(spec: &Spec, value: &str) -> Refused<(String, String, Kind)> {
    let given = |key: &str| spec.attributes.get(key).map_or("", String::as_str);
    let aggregation = given("aggregation").to_ascii_uppercase();
    let name = aggregation.to_ascii_lowercase();
    Ok(match given("type") {
        "CumTotal" if ["SUM", "AVG", "MIN", "MAX"].contains(&aggregation.as_str()) => (
            format!("running {name}"),
            format!("RUNNING_{aggregation}({value})"),
            Kind::Value,
        ),
        kind @ ("Difference" | "PctDiff") => {
            let offset = spec
                .offset
                .as_deref()
                .and_then(|offset| offset.trim().parse::<i32>().ok())
                .filter(|_| given("diff-options") == "Relative")
                .ok_or(FUNCTION)?;
            let other = format!("LOOKUP(ZN({value}), {offset})");
            let difference = format!("ZN({value}) - {other}");
            if kind == "Difference" {
                (format!("difference {offset}"), difference, Kind::Value)
            } else {
                (
                    format!("% difference {offset}"),
                    format!("({difference}) / ABS({other})"),
                    Kind::Percent,
                )
            }
        }
        "PctTotal" => (
            "% of total".to_owned(),
            format!("{value} / TOTAL({value})"),
            Kind::Percent,
        ),
        "Rank" => {
            let options = given("rank-options").to_ascii_lowercase();
            let (method, direction) = options.split_once(',').ok_or(FUNCTION)?;
            let function = match method {
                "competition" => "RANK",
                "dense" => "RANK_DENSE",
                "modified" => "RANK_MODIFIED",
                "unique" => "RANK_UNIQUE",
                _ => return Err(FUNCTION),
            };
            let order = match direction {
                "ascending" => "asc",
                "descending" => "desc",
                _ => return Err(FUNCTION),
            };
            (
                format!("{method} rank {order}"),
                format!("{function}({value}, '{order}')"),
                Kind::Place,
            )
        }
        "WindowTotal"
            if ["SUM", "AVG", "MIN", "MAX"].contains(&aggregation.as_str())
                && given("window-options") == "IncludeCurrent" =>
        {
            let place = |key: &str| given(key).trim().parse::<i32>().map_err(|_| FUNCTION);
            let (from, to) = (place("from")?, place("to")?);
            (
                format!("window {name} {from} to {to}"),
                format!("WINDOW_{aggregation}({value}, {from}, {to})"),
                Kind::Value,
            )
        }
        _ => return Err(FUNCTION),
    })
}

fn operation(prefix: &str) -> &'static str {
    match prefix {
        "cum" => "Running total of ",
        "diff" => "Difference in ",
        "pcdf" => "% Difference in ",
        "pcto" => "% of Total ",
        "rank" => "Rank of ",
        _ => "Moving calculation of ",
    }
}

fn listed(dimensions: &[Dimension], text: impl Fn(&Dimension) -> &str) -> String {
    dimensions.iter().map(text).collect::<Vec<_>>().join(", ")
}

impl Along {
    pub fn read(
        pill: &str,
        specs: &[Spec],
        view: &View,
        filled: &BTreeSet<String>,
        calculations: &Calculations<'_>,
        is_filter: bool,
    ) -> Refused<Option<Along>> {
        let Some((prefix, base)) = parts(pill) else {
            return Ok(None);
        };
        let calculation = if prefix == "usr" {
            if !calculations.reaches_table(base, 0) {
                return Ok(None);
            }
            Some(calculations.inlined(base, 0)?)
        } else {
            None
        };
        let placed = Placed::read(view, filled)?;
        if placed.dimensions.is_empty() && calculation.is_some() {
            return Ok(None);
        }
        let mut addresses = specs.iter().map(|spec| placed.address(spec));
        let address = addresses.next().ok_or(DIRECTION)??;
        for other in addresses {
            if other? != address {
                return Err(NESTED);
            }
        }
        let (base, operation, label, formula, kind) = if let Some(formula) = calculation {
            calculations.check(&formula)?;
            if !is_filter && address.is_whole && calculations.is_computed_whole(&formula) {
                return Ok(None);
            }
            let formula = calculations
                .attributes
                .replace_all(&formula, |found: &regex::Captures<'_>| {
                    let key = format!("[{}]", &found[1]);
                    if placed.dimensions.iter().any(|known| known.key == key) {
                        format!("MIN({key})")
                    } else {
                        found[0].to_owned()
                    }
                })
                .into_owned();
            (
                base,
                String::new(),
                "table".to_owned(),
                formula,
                Kind::Calculation,
            )
        } else {
            let (shown, inner) = pill.split_once(':').ok_or(FUNCTION)?;
            let (prefix, base) = parts(inner).ok_or(FUNCTION)?;
            let (function, name) = aggregate(prefix).ok_or(FUNCTION)?;
            let [spec] = specs else {
                return Err(NESTED);
            };
            if base.contains(['[', ']']) {
                return Err(FUNCTION);
            }
            if calculations.reaches_table(base, 0) {
                return Err(NESTED);
            }
            let value = if function.is_empty() {
                format!("[{base}]")
            } else {
                format!("{function}([{base}])")
            };
            let (label, formula, kind) = quick(spec, &value)?;
            let operation = format!("{}{name}", operation(shown));
            (base, operation, format!("{prefix} {label}"), formula, kind)
        };
        let mut scope = format!("ALONG {}", listed(&address.along, |item| &item.key));
        let mut label = format!(
            "{label} along {}",
            listed(&address.along, |item| &item.label)
        );
        if !address.every.is_empty() {
            scope += &format!(" EVERY {}", listed(&address.every, |item| &item.key));
            label += &format!(" every {}", listed(&address.every, |item| &item.label));
        }
        Ok(Some(Along {
            base: base.to_owned(),
            operation,
            label,
            formula: format!("{{{scope} : {formula}\n}}"),
            fields: address
                .along
                .iter()
                .chain(&address.every)
                .map(|item| item.field.clone())
                .collect(),
            kind,
        }))
    }
}
