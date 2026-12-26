use std::collections::{BTreeMap, HashSet};
use std::io::{Cursor, Read};
use std::time::Instant;

use calamine::{Data, Range, Reader, Xlsx, open_workbook_from_rs};
use quick_xml::Reader as XmlReader;
use quick_xml::events::Event;
use zip::ZipArchive;

use crate::model::PowerQueryError;
use crate::scalar::{Scalar, invalid, parse_iso_timestamp, unsupported, validate_number};

pub const MAX_FILE_BYTES: usize = 32 * 1024 * 1024;
pub const MAX_INFLATED_BYTES: u64 = 96 * 1024 * 1024;
pub const MAX_ZIP_MEMBERS: usize = 2_000;

#[derive(Debug, Clone)]
pub struct TableMeta {
    pub name: String,
    pub sheet_name: String,
    pub reference: String,
    pub header_row_count: u64,
    pub totals_row_count: u64,
    pub columns: Vec<String>,
}

pub struct LoadedWorkbook {
    workbook: Xlsx<Cursor<Vec<u8>>>,
    sheet_names: HashSet<String>,
    tables: BTreeMap<String, TableMeta>,
}

impl LoadedWorkbook {
    pub fn load(
        raw: &[u8],
        deadline: Instant,
        source_bytes: &mut usize,
        max_source_bytes: usize,
        inflated_bytes: &mut u64,
    ) -> Result<Self, PowerQueryError> {
        *source_bytes = source_bytes
            .checked_add(raw.len())
            .ok_or_else(|| PowerQueryError::new("hydration_budget"))?;
        if raw.len() > MAX_FILE_BYTES || *source_bytes > max_source_bytes {
            return Err(PowerQueryError::new("hydration_budget"));
        }
        check_deadline(deadline)?;
        let tables = inspect_archive_and_tables(raw, deadline, inflated_bytes)?;
        check_deadline(deadline)?;
        let workbook: Xlsx<Cursor<Vec<u8>>> = open_workbook_from_rs(Cursor::new(raw.to_vec()))
            .map_err(|_| PowerQueryError::new("excel_input_invalid"))?;
        check_deadline(deadline)?;
        let sheet_names: HashSet<String> = workbook.sheet_names().into_iter().collect();
        Ok(Self {
            workbook,
            sheet_names,
            tables,
        })
    }

    pub fn has_sheet(&self, name: &str) -> bool {
        self.sheet_names.contains(name)
    }

    pub fn sheet_range_and_formulas(
        &mut self,
        name: &str,
    ) -> Result<(Range<Data>, Range<String>), PowerQueryError> {
        let values = self
            .workbook
            .worksheet_range(name)
            .map_err(|_| PowerQueryError::new("excel_input_invalid"))?;
        let formulas = self
            .workbook
            .worksheet_formula(name)
            .map_err(|_| PowerQueryError::new("excel_input_invalid"))?;
        Ok((values, formulas))
    }

    pub fn table_meta(&self, name: &str) -> Option<&TableMeta> {
        self.tables.get(name)
    }
}

fn check_deadline(deadline: Instant) -> Result<(), PowerQueryError> {
    if Instant::now() >= deadline {
        Err(PowerQueryError::new("hydration_deadline"))
    } else {
        Ok(())
    }
}

fn validate_xml_bytes(reader: &mut impl Read, deadline: Instant) -> Result<(), PowerQueryError> {
    let mut buf = [0_u8; 64 * 1024];
    let mut tail: Vec<u8> = Vec::new();
    loop {
        check_deadline(deadline)?;
        let count = reader
            .read(&mut buf)
            .map_err(|_| PowerQueryError::new("excel_input_invalid"))?;
        if count == 0 {
            break;
        }
        let mut content = Vec::with_capacity(tail.len() + count);
        content.extend_from_slice(&tail);
        for &byte in &buf[..count] {
            if byte != 0 {
                content.push(byte);
            }
        }
        if contains_subslice(&content, b"<!DOCTYPE") || contains_subslice(&content, b"<!ENTITY") {
            return Err(PowerQueryError::new("excel_input_invalid"));
        }
        let keep = content.len().min(8);
        tail.clear();
        tail.extend_from_slice(&content[content.len() - keep..]);
    }
    Ok(())
}

fn contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

fn inspect_archive_and_tables(
    raw: &[u8],
    deadline: Instant,
    inflated_bytes: &mut u64,
) -> Result<BTreeMap<String, TableMeta>, PowerQueryError> {
    let mut archive = ZipArchive::new(Cursor::new(raw))
        .map_err(|_| PowerQueryError::new("excel_input_invalid"))?;
    let member_count = archive.len();
    if member_count > MAX_ZIP_MEMBERS {
        return Err(PowerQueryError::new("excel_input_invalid"));
    }
    let mut seen_names = HashSet::with_capacity(member_count);
    let mut total_inflated = *inflated_bytes;
    let mut xml_entries: BTreeMap<String, Vec<u8>> = BTreeMap::new();

    for index in 0..member_count {
        check_deadline(deadline)?;
        let mut entry = archive
            .by_index(index)
            .map_err(|_| PowerQueryError::new("excel_input_invalid"))?;
        let name = entry
            .name()
            .map_err(|_| PowerQueryError::new("excel_input_invalid"))?
            .into_owned();
        if !seen_names.insert(name.clone()) {
            return Err(PowerQueryError::new("excel_input_invalid"));
        }
        total_inflated = total_inflated
            .checked_add(entry.size())
            .ok_or_else(|| PowerQueryError::new("hydration_budget"))?;
        if total_inflated > MAX_INFLATED_BYTES {
            return Err(PowerQueryError::new("hydration_budget"));
        }
        let capture = name == "xl/workbook.xml"
            || name == "xl/_rels/workbook.xml.rels"
            || (name.starts_with("xl/worksheets/_rels/") && name.ends_with(".rels"))
            || (name.starts_with("xl/tables/") && name.ends_with(".xml"));
        if capture {
            let mut bytes = Vec::new();
            entry
                .read_to_end(&mut bytes)
                .map_err(|_| PowerQueryError::new("excel_input_invalid"))?;
            validate_xml_bytes(&mut Cursor::new(&bytes), deadline)?;
            xml_entries.insert(name, bytes);
        } else {
            validate_xml_bytes(&mut entry, deadline)?;
        }
    }
    *inflated_bytes = total_inflated;
    parse_tables_metadata(&xml_entries)
}

fn parse_tables_metadata(
    entries: &BTreeMap<String, Vec<u8>>,
) -> Result<BTreeMap<String, TableMeta>, PowerQueryError> {
    let mut tables = BTreeMap::new();
    let Some(workbook_xml) = entries.get("xl/workbook.xml") else {
        return Ok(tables);
    };
    let wb_rels = entries
        .get("xl/_rels/workbook.xml.rels")
        .map(|bytes| parse_rels(bytes))
        .transpose()?
        .unwrap_or_default();
    let sheets = parse_workbook_sheets(workbook_xml)?;
    for (sheet_name, rel_id) in sheets {
        let Some(target) = wb_rels.get(&rel_id) else {
            continue;
        };
        let sheet_path = resolve_ooxml_path("xl/workbook.xml", target);
        let rels_path = sheet_rels_path(&sheet_path);
        let Some(sheet_rels_xml) = entries.get(&rels_path) else {
            continue;
        };
        let sheet_rels = parse_rels(sheet_rels_xml)?;
        for target_path in sheet_rels.values() {
            let resolved = resolve_ooxml_path(&sheet_path, target_path);
            if !resolved.starts_with("xl/tables/") || !resolved.ends_with(".xml") {
                continue;
            }
            if let Some(table_xml) = entries.get(&resolved) {
                let meta = parse_table_xml(table_xml, &sheet_name)?;
                tables.insert(meta.name.clone(), meta);
            }
        }
    }
    Ok(tables)
}

fn sheet_rels_path(sheet_path: &str) -> String {
    match sheet_path.rsplit_once('/') {
        Some((dir, file)) => format!("{dir}/_rels/{file}.rels"),
        None => format!("_rels/{sheet_path}.rels"),
    }
}

fn resolve_ooxml_path(base_file: &str, target: &str) -> String {
    let cleaned = target.replace('\\', "/");
    let raw = if let Some(stripped) = cleaned.strip_prefix('/') {
        stripped.to_owned()
    } else {
        let base_dir = base_file.rsplit_once('/').map(|(dir, _)| dir).unwrap_or("");
        if base_dir.is_empty() {
            cleaned
        } else {
            format!("{base_dir}/{cleaned}")
        }
    };
    let mut parts = Vec::new();
    for segment in raw.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    parts.join("/")
}

fn attr_value(
    element: &quick_xml::events::BytesStart<'_>,
    name: &[u8],
) -> Result<Option<String>, PowerQueryError> {
    let attr = element
        .try_get_attribute(name)
        .map_err(|_| PowerQueryError::new("excel_input_invalid"))?;
    match attr {
        Some(found) => Ok(Some(
            found
                .unescape_value()
                .map_err(|_| PowerQueryError::new("excel_input_invalid"))?
                .into_owned(),
        )),
        None => Ok(None),
    }
}

fn parse_rels(bytes: &[u8]) -> Result<BTreeMap<String, String>, PowerQueryError> {
    let mut reader = XmlReader::from_reader(Cursor::new(bytes));
    let mut buf = Vec::new();
    let mut rels = BTreeMap::new();
    loop {
        match reader
            .read_event_into(&mut buf)
            .map_err(|_| PowerQueryError::new("excel_input_invalid"))?
        {
            Event::DocType(_) => return Err(PowerQueryError::new("excel_input_invalid")),
            Event::Start(e) | Event::Empty(e) if e.local_name().as_ref() == b"Relationship" => {
                if let (Some(id), Some(target)) =
                    (attr_value(&e, b"Id")?, attr_value(&e, b"Target")?)
                {
                    rels.insert(id, target);
                }
            }
            Event::Eof => break,
            _ => {}
        }
        buf.clear();
    }
    Ok(rels)
}

fn parse_workbook_sheets(bytes: &[u8]) -> Result<Vec<(String, String)>, PowerQueryError> {
    let mut reader = XmlReader::from_reader(Cursor::new(bytes));
    let mut buf = Vec::new();
    let mut sheets = Vec::new();
    loop {
        match reader
            .read_event_into(&mut buf)
            .map_err(|_| PowerQueryError::new("excel_input_invalid"))?
        {
            Event::DocType(_) => return Err(PowerQueryError::new("excel_input_invalid")),
            Event::Start(e) | Event::Empty(e) if e.local_name().as_ref() == b"sheet" => {
                let name = attr_value(&e, b"name")?;
                let mut rel = None;
                for attr in e.attributes() {
                    let attr = attr.map_err(|_| PowerQueryError::new("excel_input_invalid"))?;
                    if attr.key.local_name().as_ref() == b"id" {
                        rel = Some(
                            attr.unescape_value()
                                .map_err(|_| PowerQueryError::new("excel_input_invalid"))?
                                .into_owned(),
                        );
                        break;
                    }
                }
                if let (Some(sheet_name), Some(rel_id)) = (name, rel) {
                    sheets.push((sheet_name, rel_id));
                }
            }
            Event::Eof => break,
            _ => {}
        }
        buf.clear();
    }
    Ok(sheets)
}

fn parse_table_xml(bytes: &[u8], sheet_name: &str) -> Result<TableMeta, PowerQueryError> {
    let mut reader = XmlReader::from_reader(Cursor::new(bytes));
    let mut buf = Vec::new();
    let mut name = String::new();
    let mut reference = String::new();
    let mut header_row_count = 1_u64;
    let mut totals_row_count = 0_u64;
    let mut columns = Vec::new();
    loop {
        match reader
            .read_event_into(&mut buf)
            .map_err(|_| PowerQueryError::new("excel_input_invalid"))?
        {
            Event::DocType(_) => return Err(PowerQueryError::new("excel_input_invalid")),
            Event::Start(e) | Event::Empty(e) => match e.local_name().as_ref() {
                b"table" => {
                    let primary = attr_value(&e, b"name")?;
                    let display = attr_value(&e, b"displayName")?;
                    name = primary.or(display).unwrap_or_default();
                    reference = attr_value(&e, b"ref")?.unwrap_or_default();
                    if let Some(raw_header) = attr_value(&e, b"headerRowCount")? {
                        header_row_count = raw_header
                            .parse::<u64>()
                            .map_err(|_| PowerQueryError::new("excel_input_invalid"))?;
                    }
                    if let Some(raw_totals) = attr_value(&e, b"totalsRowCount")? {
                        totals_row_count = raw_totals
                            .parse::<u64>()
                            .map_err(|_| PowerQueryError::new("excel_input_invalid"))?;
                    }
                }
                b"tableColumn" => {
                    let col_name = attr_value(&e, b"name")?.unwrap_or_default();
                    columns.push(col_name);
                }
                _ => {}
            },
            Event::Eof => break,
            _ => {}
        }
        buf.clear();
    }
    Ok(TableMeta {
        name,
        sheet_name: sheet_name.to_owned(),
        reference,
        header_row_count,
        totals_row_count,
        columns,
    })
}

pub fn parse_range_boundaries(reference: &str) -> Result<(u32, u32, u32, u32), PowerQueryError> {
    let (start_ref, end_ref) = reference.split_once(':').unwrap_or((reference, reference));
    let (c0, r0) = parse_cell_ref(start_ref)?;
    let (c1, r1) = parse_cell_ref(end_ref)?;
    if c1 < c0 || r1 < r0 {
        return Err(invalid());
    }
    Ok((c0, r0, c1, r1))
}

fn parse_cell_ref(cell: &str) -> Result<(u32, u32), PowerQueryError> {
    let cleaned = cell.replace('$', "");
    let split = cleaned
        .bytes()
        .position(|b| b.is_ascii_digit())
        .ok_or_else(invalid)?;
    let col_part = &cleaned[..split];
    let row_part = &cleaned[split..];
    if col_part.is_empty() || row_part.is_empty() {
        return Err(invalid());
    }
    let mut col: u32 = 0;
    for byte in col_part.bytes() {
        if !byte.is_ascii_alphabetic() {
            return Err(invalid());
        }
        let digit = u32::from(byte.to_ascii_uppercase() - b'A' + 1);
        col = col
            .checked_mul(26)
            .and_then(|v| v.checked_add(digit))
            .ok_or_else(invalid)?;
    }
    let row = row_part.parse::<u32>().map_err(|_| invalid())?;
    if col == 0 || row == 0 {
        return Err(invalid());
    }
    Ok((col, row))
}

pub fn cell_to_scalar(cell: &Data) -> Result<Scalar, PowerQueryError> {
    match cell {
        Data::Empty => Ok(Scalar::Null),
        Data::Bool(b) => Ok(Scalar::Bool(*b)),
        Data::Int(i) => Ok(Scalar::Int(*i)),
        Data::Float(f) => Ok(Scalar::Float(validate_number(*f)?)),
        Data::String(s) => Ok(Scalar::Text(s.clone())),
        Data::DateTime(dt) => {
            if dt.is_duration() {
                return Err(PowerQueryError::new("excel_cell_unsupported"));
            }
            let naive = dt
                .as_datetime()
                .ok_or_else(|| PowerQueryError::new("excel_cell_unsupported"))?;
            Ok(Scalar::DateTime(naive))
        }
        Data::DateTimeIso(s) => parse_iso_timestamp(s),
        Data::DurationIso(_) | Data::Error(_) => {
            Err(PowerQueryError::new("excel_cell_unsupported"))
        }
    }
}

pub fn validate_table_meta(meta: &TableMeta) -> Result<(u32, u32, u32, u32), PowerQueryError> {
    if meta.header_row_count != 1 || meta.totals_row_count > 1 {
        return Err(unsupported());
    }
    let (c0, r0, c1, r1) = parse_range_boundaries(&meta.reference)?;
    let totals = u32::try_from(meta.totals_row_count).map_err(|_| invalid())?;
    Ok((c0, r0 + 1, c1, r1.saturating_sub(totals)))
}
