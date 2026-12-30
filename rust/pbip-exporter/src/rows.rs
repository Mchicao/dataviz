use crate::model::{Dataset, ErrorCode, ExportError, casefold_str};
use serde::{Deserialize, Deserializer};
use serde_json::Value;
use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::hash::{Hash, Hasher};
use std::io;
use std::sync::Arc;

const CASE_SURROGATE_MARKER: &str = "\u{200b}";

pub trait TableFiles {
    fn create(&mut self, path: &str) -> io::Result<&mut dyn io::Write>;
}

pub trait RowSource: Send + Sync {
    fn row_count(&self) -> usize;

    fn read(
        &self,
        wanted: Option<&[usize]>,
        each: &mut dyn FnMut(&[Value]) -> bool,
    ) -> io::Result<()>;
}

#[derive(Clone)]
pub enum Rows {
    Held(Vec<Vec<Value>>),
    Read(Arc<dyn RowSource>),
}

impl fmt::Debug for Rows {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{} rows", self.len())
    }
}

impl<'de> Deserialize<'de> for Rows {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Vec::deserialize(deserializer).map(Self::Held)
    }
}

impl Rows {
    pub fn len(&self) -> usize {
        match self {
            Self::Held(rows) => rows.len(),
            Self::Read(source) => source.row_count(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[derive(Debug, Clone)]
pub struct Derived {
    values: Vec<Value>,
    places: Vec<u32>,
}

#[derive(Clone, Copy)]
pub(crate) struct Row<'a> {
    cells: &'a [Value],
    derived: &'a [Derived],
    at: usize,
}

impl<'a> Row<'a> {
    pub(crate) fn get(&self, index: usize) -> Option<&'a Value> {
        if let Some(value) = self.cells.get(index) {
            return Some(value);
        }
        let derived = self.derived.get(index - self.cells.len())?;
        derived.values.get(*derived.places.get(self.at)? as usize)
    }

    pub(crate) fn values(self) -> impl Iterator<Item = &'a Value> {
        (0..self.cells.len() + self.derived.len()).filter_map(move |index| self.get(index))
    }
}

pub(crate) fn write_error(error: &io::Error) -> ExportError {
    if error.kind() == io::ErrorKind::FileTooLarge {
        ExportError {
            code: ErrorCode::OutputLimit,
            message: "output byte budget exceeded".to_string(),
            is_value_error: false,
        }
    } else {
        ExportError::invalid(format!("table rows failed: {error}"))
    }
}

impl Dataset {
    pub fn new(name: impl Into<String>, columns: Vec<String>, rows: Rows) -> Self {
        Self {
            name: name.into(),
            columns,
            rows,
            derived: Vec::new(),
        }
    }

    pub(crate) fn each_row(
        &self,
        wanted: Option<&[usize]>,
        mut each: impl FnMut(Row<'_>) -> bool,
    ) -> Result<(), ExportError> {
        let mut at = 0;
        let mut visit = |cells: &[Value]| {
            let row = Row {
                cells,
                derived: &self.derived,
                at,
            };
            at += 1;
            each(row)
        };
        match &self.rows {
            Rows::Held(rows) => {
                rows.iter().all(|row| visit(row));
                Ok(())
            }
            Rows::Read(source) => source
                .read(wanted, &mut visit)
                .map_err(|error| write_error(&error)),
        }
    }

    pub(crate) fn add_derived(&mut self, column: String, derived: Derived) {
        self.columns.push(column);
        self.derived.push(derived);
    }
}

type Scan<'a> = dyn Fn(&mut dyn FnMut(&Value)) -> Option<()> + 'a;

fn hashed(text: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    text.hash(&mut hasher);
    hasher.finish()
}

fn has_case_variants(scan: &Scan<'_>) -> Option<bool> {
    let mut seen: HashSet<u64> = HashSet::new();
    let mut folds: HashSet<u64> = HashSet::new();
    let mut found = false;
    scan(&mut |value| {
        if let Value::String(text) = value
            && !found
            && seen.insert(hashed(text))
        {
            found = !folds.insert(hashed(&casefold_str(text)));
        }
    })?;
    Some(found)
}

pub(crate) fn case_surrogates(scan: &Scan<'_>) -> Option<Derived> {
    if !has_case_variants(scan)? {
        return None;
    }
    let mut known: HashMap<Value, u32> = HashMap::new();
    let mut places = Vec::new();
    let mut is_full = false;
    scan(&mut |value| {
        let next = u32::try_from(known.len());
        let place = match (known.get(value), next) {
            (Some(place), _) => *place,
            (None, Ok(next)) => *known.entry(value.clone()).or_insert(next),
            (None, Err(_)) => {
                is_full = true;
                0
            }
        };
        places.push(place);
    })?;
    if is_full {
        return None;
    }
    let mut values = vec![Value::Null; known.len()];
    for (value, place) in known {
        values[place as usize] = value;
    }
    let mut variants: HashMap<String, Vec<usize>> = HashMap::new();
    for (place, value) in values.iter().enumerate() {
        if let Value::String(text) = value {
            variants.entry(casefold_str(text)).or_default().push(place);
        }
    }
    let mut replaced = Vec::new();
    for bucket in variants.values().filter(|bucket| bucket.len() > 1) {
        let mut reserved: HashSet<String> = HashSet::new();
        for &place in &bucket[1..] {
            let Value::String(text) = &values[place] else {
                continue;
            };
            let mut candidate = text.clone();
            loop {
                candidate.push_str(CASE_SURROGATE_MARKER);
                let folded = casefold_str(&candidate);
                if !variants.contains_key(&folded) && reserved.insert(folded) {
                    break;
                }
            }
            replaced.push((place, candidate));
        }
    }
    if replaced.is_empty() {
        return None;
    }
    for (place, text) in replaced {
        values[place] = Value::String(text);
    }
    Some(Derived { values, places })
}
