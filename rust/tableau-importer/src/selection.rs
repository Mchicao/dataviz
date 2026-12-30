use std::collections::HashSet;

use roxmltree::Node;
use serde_json::{Value, json};

use super::{
    DATE_PARTS, JOINED_FILTER, Parser, Result, attr, attribute, dated_member, elements,
    filter_literal, tag,
};

pub const CONDITION_FILTER: &str =
    "filters that keep the members that meet a condition are not applied";
pub const MIXED_FILTER: &str =
    "filters that combine lists, ranges and conditions in this way are not applied";
const RANGE_FILTER: &str = "filters on a range of text values are not applied";
const EMPTY_FILTER: &str = "filters that keep no member are not applied";
const MAX_LISTS: usize = 16;
const MAX_RANGE: u64 = 1_000;

pub enum Selection<'a, 'i> {
    All,
    Members(Members),
    Range(Value, Value),
    Condition(&'a str),
    Top(Node<'a, 'i>),
    Unread(&'static str),
}

pub struct Members {
    pub values: Vec<Value>,
    pub is_excluded: bool,
}

impl Members {
    fn listed(values: Vec<Value>) -> Self {
        Self {
            values,
            is_excluded: false,
        }
    }

    fn all() -> Self {
        Self::listed(Vec::new()).flipped()
    }

    fn is_all(&self) -> bool {
        self.is_excluded && self.values.is_empty()
    }

    fn flipped(self) -> Self {
        Self {
            values: self.values,
            is_excluded: !self.is_excluded,
        }
    }

    fn shared(parts: Vec<Self>) -> Option<Self> {
        let mut dropped = Vec::new();
        let mut lists = Vec::new();
        for part in parts {
            if part.is_excluded {
                dropped.extend(part.values);
            } else {
                lists.push(part.values);
            }
        }
        if lists.len() > MAX_LISTS {
            return None;
        }
        let keys = |values: &[Value]| values.iter().map(Value::to_string).collect::<HashSet<_>>();
        let mut lists = lists.into_iter();
        let Some(mut kept) = lists.next() else {
            return Some(Self::listed(dropped).flipped());
        };
        for other in lists {
            let other = keys(&other);
            kept.retain(|value| other.contains(&value.to_string()));
        }
        if !dropped.is_empty() {
            let dropped = keys(&dropped);
            kept.retain(|value| !dropped.contains(&value.to_string()));
        }
        Some(Self::listed(kept))
    }

    fn joined(parts: Vec<Self>) -> Option<Self> {
        Self::shared(parts.into_iter().map(Self::flipped).collect()).map(Self::flipped)
    }
}

fn groups<'a, 'i>(n: Node<'a, 'i>) -> Vec<Node<'a, 'i>> {
    elements(n).filter(|n| tag(*n) == "groupfilter").collect()
}

fn has_function(root: Node<'_, '_>, name: &str) -> bool {
    root.descendants()
        .any(|n| tag(n) == "groupfilter" && attr(n, "function") == name)
}

fn is_exclusive(root: Node<'_, '_>) -> bool {
    root.descendants().any(|n| {
        n.attributes()
            .find(|a| a.name() == "ui-enumeration")
            .is_some_and(|a| a.value().eq_ignore_ascii_case("exclusive"))
    })
}

fn unread(root: Node<'_, '_>) -> &'static str {
    if has_function(root, "crossjoin") {
        JOINED_FILTER
    } else if has_function(root, "filter") {
        CONDITION_FILTER
    } else if has_function(root, "range") {
        RANGE_FILTER
    } else {
        MIXED_FILTER
    }
}

impl Parser {
    pub fn selection<'a, 'i>(
        &self,
        n: Node<'a, 'i>,
        part: Option<Node<'a, 'i>>,
        prefix: &str,
    ) -> Result<Selection<'a, 'i>> {
        let root = part.unwrap_or(n);
        let mut found = part.map_or_else(|| groups(n), |part| vec![part]);
        while let [only] = found[..]
            && attr(only, "function") == "reorder-dimensionality"
        {
            found = groups(only);
        }
        if let [only] = found[..] {
            let expression = attr(only, "expression");
            let function = attr(only, "function");
            if function == "filter" && !expression.is_empty() {
                return Ok(if self.keeps_all(groups(only), prefix)? {
                    Selection::Condition(expression)
                } else {
                    Selection::Unread(MIXED_FILTER)
                });
            }
            if function == "end" {
                let mut inner = groups(only);
                if let [order] = inner[..]
                    && attr(order, "function") == "order"
                {
                    inner = groups(order);
                }
                return Ok(if self.keeps_all(inner, prefix)? {
                    Selection::Top(only)
                } else {
                    Selection::Unread(MIXED_FILTER)
                });
            }
        }
        if is_exclusive(root) && !has_function(root, "except") {
            return Ok(Selection::Unread(unread(root)));
        }
        if found.is_empty() {
            return Ok(Selection::All);
        }
        let mut levels = HashSet::new();
        let read = self
            .each(&found, prefix, &mut levels)?
            .and_then(Members::joined);
        if levels.len() > 1 {
            return Ok(Selection::Unread(unread(root)));
        }
        if let Some(members) = read {
            return Ok(if members.is_all() {
                Selection::All
            } else if members.values.is_empty() {
                Selection::Unread(EMPTY_FILTER)
            } else {
                Selection::Members(members)
            });
        }
        if let [only] = found[..]
            && attr(only, "function") == "range"
            && let Some((low, high)) = self.bounds(only, prefix)?
        {
            return Ok(Selection::Range(low, high));
        }
        Ok(Selection::Unread(unread(root)))
    }

    fn keeps_all(&self, parts: Vec<Node<'_, '_>>, prefix: &str) -> Result<bool> {
        for part in parts {
            let read = self.members(part, prefix, &mut HashSet::new())?;
            if read.is_none_or(|members| !members.is_all()) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn each<'a>(
        &self,
        parts: &[Node<'a, '_>],
        prefix: &str,
        levels: &mut HashSet<&'a str>,
    ) -> Result<Option<Vec<Members>>> {
        let mut read = Vec::with_capacity(parts.len());
        for part in parts {
            let Some(members) = self.members(*part, prefix, levels)? else {
                return Ok(None);
            };
            read.push(members);
        }
        Ok(Some(read))
    }

    fn members<'a>(
        &self,
        n: Node<'a, '_>,
        prefix: &str,
        levels: &mut HashSet<&'a str>,
    ) -> Result<Option<Members>> {
        let parts = groups(n);
        let function = attr(n, "function");
        if parts.is_empty() {
            let level = attr(n, "level");
            if function != "empty-level" && !level.is_empty() {
                levels.insert(level);
            }
            return match (function, attribute(n, "member")) {
                ("level-members", _) => Ok(Some(Members::all())),
                ("empty-level", _) => Ok(Some(Members::listed(Vec::new()))),
                ("member", Some(member)) => {
                    let value = dated_member(prefix, filter_literal(self.literal(member)?));
                    Ok(Some(Members::listed(vec![value])))
                }
                ("range", _) => self.listed_range(n, prefix),
                _ => Ok(None),
            };
        }
        if function == "crossjoin" {
            return Ok(self.keeps_all(parts, prefix)?.then(Members::all));
        }
        let is_shared = ["intersect", "intersection", "except"].contains(&function);
        if (!is_shared && !["reorder-dimensionality", "union"].contains(&function))
            || (function == "reorder-dimensionality" && parts.len() != 1)
            || (function == "except" && parts.len() < 2)
        {
            return Ok(None);
        }
        let Some(read) = self.each(&parts, prefix, levels)? else {
            return Ok(None);
        };
        Ok(match function {
            "intersect" | "intersection" => Members::shared(read),
            "except" => Members::shared(
                read.into_iter()
                    .enumerate()
                    .map(|(index, part)| if index == 0 { part } else { part.flipped() })
                    .collect(),
            ),
            _ => Members::joined(read),
        })
    }

    fn listed_range(&self, n: Node<'_, '_>, prefix: &str) -> Result<Option<Members>> {
        let (from, to) = (attr(n, "from").trim(), attr(n, "to").trim());
        if from.is_empty() || to.is_empty() {
            return Ok(None);
        }
        let low = dated_member(prefix, filter_literal(self.literal(from)?));
        if from == to {
            return Ok(Some(Members::listed(vec![low])));
        }
        let high = filter_literal(self.literal(to)?);
        let (Some(low), Some(high)) = (low.as_u64(), high.as_u64()) else {
            return Ok(None);
        };
        if !["yr", "qr", "mn", "dy"].contains(&prefix) || low > high || high - low >= MAX_RANGE {
            return Ok(None);
        }
        self.charge(64 * (high - low + 1) as usize)?;
        Ok(Some(Members::listed(
            (low..=high).map(|value| json!(value)).collect(),
        )))
    }

    fn bounds(&self, n: Node<'_, '_>, prefix: &str) -> Result<Option<(Value, Value)>> {
        let is_truncated = DATE_PARTS
            .iter()
            .any(|part| part.0 == prefix && part.3.starts_with("DATETRUNC"));
        let mut read = Vec::with_capacity(2);
        for key in ["from", "to"] {
            let raw = attr(n, key).trim();
            let value = dated_member(prefix, filter_literal(self.literal(raw)?));
            let is_date =
                value.is_string() && (raw.starts_with('#') || ["my", "mdy"].contains(&prefix));
            if !is_date && (is_truncated || !value.is_number()) {
                return Ok(None);
            }
            read.push(value);
        }
        let [low, high] = <[Value; 2]>::try_from(read).map_err(|_| "internal")?;
        Ok((low.is_number() == high.is_number()).then_some((low, high)))
    }
}
