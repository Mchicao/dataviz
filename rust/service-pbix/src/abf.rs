use std::borrow::Cow;
use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};

use ripbi_xpress9::Decoder as Xpress9Decoder;

use crate::error::{DecodeBudget, MEMORY_CAP_BYTES, PbixModelError, PbixResult};
use crate::xpress8;

const SINGLE_THREAD_SIG: &str = "This backup was created using XPress9 compression.";
const MULTI_THREAD_SIG: &str = "This backup was created using multithreaded XPrs9.";
const STREAM_STORAGE_SIG: &str = "STREAM_STORAGE_SIGNATURE_)!@#$%^&*(";
const HEADER_OFFSET: usize = 72;
const HEADER_PAGE_END: usize = 0x1000;
const COMPRESSED_SIG_LEN: usize = 102;
const MAX_XML_NODES: usize = 200_000;
const MAX_CHUNK_GROUPS: u64 = 1_000_000;
const READ_BUF_LEN: usize = 64 * 1024;

#[derive(Debug, Clone)]
pub struct FileLogEntry {
    pub path: String,
    pub file_name: String,
    pub storage_path: String,
    pub size: u64,
    pub size_from_log: u64,
    pub offset_header: u64,
}

#[derive(Debug)]
pub struct AbfDataModel {
    pub buffer: Vec<u8>,
    pub file_log: Vec<FileLogEntry>,
    file_index: HashMap<String, usize>,
    pub error_code: bool,
    pub apply_compression: bool,
}

impl AbfDataModel {
    pub fn from_reader<R: Read + Seek>(mut reader: R, budget: &DecodeBudget) -> PbixResult<Self> {
        budget.check_deadline()?;
        let total_size = reader
            .seek(SeekFrom::End(0))
            .map_err(|_| PbixModelError::invalid("data_model_read"))?;
        let buffer = decompress_stream(&mut reader, total_size, budget)?;
        let (file_log, error_code, apply_compression) = parse_abf_container(&buffer, budget)?;
        let mut file_index = HashMap::with_capacity(file_log.len());
        for (idx, entry) in file_log.iter().enumerate() {
            file_index.entry(entry.file_name.clone()).or_insert(idx);
        }
        Ok(Self {
            buffer,
            file_log,
            file_index,
            error_code,
            apply_compression,
        })
    }

    pub fn has_file(&self, file_name: &str) -> bool {
        self.file_index.contains_key(file_name)
    }

    pub fn get_slice<'a>(
        &'a self,
        file_name: &str,
        budget: &DecodeBudget,
    ) -> PbixResult<Cow<'a, [u8]>> {
        budget.check_deadline()?;
        let idx = *self
            .file_index
            .get(file_name)
            .ok_or_else(|| PbixModelError::invalid("missing_abf_member"))?;
        let entry = &self.file_log[idx];
        let start = usize::try_from(entry.offset_header)
            .map_err(|_| PbixModelError::invalid("abf_offset_overflow"))?;
        let raw_len = if self.error_code {
            entry
                .size
                .checked_sub(4)
                .ok_or_else(|| PbixModelError::invalid("abf_member_truncated"))?
        } else {
            entry.size
        };
        let len =
            usize::try_from(raw_len).map_err(|_| PbixModelError::invalid("abf_size_overflow"))?;
        let end = start
            .checked_add(len)
            .filter(|&e| e <= self.buffer.len())
            .ok_or_else(|| PbixModelError::invalid("abf_member_out_of_bounds"))?;
        let raw_slice = &self.buffer[start..end];
        if self.apply_compression {
            let expected = usize::try_from(entry.size_from_log)
                .map_err(|_| PbixModelError::budget("MemoryError"))?;
            let decoded = xpress8::decompress_chunked(raw_slice, expected, budget)?;
            Ok(Cow::Owned(decoded))
        } else {
            Ok(Cow::Borrowed(raw_slice))
        }
    }
}

enum CompressionKind {
    Uncompressed,
    SingleThreaded,
    MultiThreaded,
}

fn stream_storage_signature_bytes() -> Vec<u8> {
    let mut sig = Vec::with_capacity(2 + STREAM_STORAGE_SIG.len() * 2);
    sig.push(0xff);
    sig.push(0xfe);
    for unit in STREAM_STORAGE_SIG.encode_utf16() {
        sig.extend_from_slice(&unit.to_le_bytes());
    }
    sig
}

fn decode_utf16le_lossy(bytes: &[u8]) -> String {
    let even = bytes.len() & !1;
    let units = bytes[..even]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|p| u16::from_le_bytes([p[0], p[1]]));
    char::decode_utf16(units).filter_map(Result::ok).collect()
}

fn detect_compression<R: Read + Seek>(
    reader: &mut R,
    total_size: u64,
) -> PbixResult<CompressionKind> {
    reader
        .seek(SeekFrom::Start(0))
        .map_err(|_| PbixModelError::invalid("data_model_read"))?;
    let probe_len = usize::try_from(total_size.min(72)).unwrap_or(72);
    let mut probe = vec![0u8; probe_len];
    reader
        .read_exact(&mut probe)
        .map_err(|_| PbixModelError::invalid("data_model_read"))?;
    let sig_bytes = stream_storage_signature_bytes();
    if probe
        .windows(sig_bytes.len())
        .any(|window| window == sig_bytes.as_slice())
    {
        return Ok(CompressionKind::Uncompressed);
    }
    if total_size < COMPRESSED_SIG_LEN as u64 {
        return Err(PbixModelError::invalid("RuntimeError"));
    }
    reader
        .seek(SeekFrom::Start(0))
        .map_err(|_| PbixModelError::invalid("data_model_read"))?;
    let mut sig_buf = [0u8; COMPRESSED_SIG_LEN];
    reader
        .read_exact(&mut sig_buf)
        .map_err(|_| PbixModelError::invalid("data_model_read"))?;
    let decoded = decode_utf16le_lossy(&sig_buf);
    if decoded.contains(SINGLE_THREAD_SIG) {
        Ok(CompressionKind::SingleThreaded)
    } else if decoded.contains(MULTI_THREAD_SIG) {
        Ok(CompressionKind::MultiThreaded)
    } else {
        Err(PbixModelError::invalid("RuntimeError"))
    }
}

fn read_u32_le<R: Read>(reader: &mut R) -> PbixResult<u32> {
    let mut buf = [0u8; 4];
    reader
        .read_exact(&mut buf)
        .map_err(|_| PbixModelError::invalid("data_model_truncated"))?;
    Ok(u32::from_le_bytes(buf))
}

fn read_u64_le<R: Read>(reader: &mut R) -> PbixResult<u64> {
    let mut buf = [0u8; 8];
    reader
        .read_exact(&mut buf)
        .map_err(|_| PbixModelError::invalid("data_model_truncated"))?;
    Ok(u64::from_le_bytes(buf))
}

fn read_exact_bounded<R: Read>(
    reader: &mut R,
    len: usize,
    budget: &DecodeBudget,
) -> PbixResult<Vec<u8>> {
    let _res = budget.reserve_memory(len)?;
    let mut out = vec![0u8; len];
    let mut filled = 0usize;
    while filled < len {
        budget.check_deadline()?;
        let end = filled.saturating_add(READ_BUF_LEN).min(len);
        let n = reader
            .read(&mut out[filled..end])
            .map_err(|_| PbixModelError::invalid("data_model_read"))?;
        if n == 0 {
            return Err(PbixModelError::invalid("data_model_truncated"));
        }
        filled += n;
    }
    Ok(out)
}

fn decompress_stream<R: Read + Seek>(
    reader: &mut R,
    total_size: u64,
    budget: &DecodeBudget,
) -> PbixResult<Vec<u8>> {
    let cap = budget.memory_cap().min(MEMORY_CAP_BYTES);
    match detect_compression(reader, total_size)? {
        CompressionKind::Uncompressed => {
            let size = usize::try_from(total_size)
                .ok()
                .filter(|&s| s <= cap)
                .ok_or_else(|| PbixModelError::budget("MemoryError"))?;
            reader
                .seek(SeekFrom::Start(0))
                .map_err(|_| PbixModelError::invalid("data_model_read"))?;
            read_exact_bounded(reader, size, budget)
        }
        CompressionKind::SingleThreaded => {
            reader
                .seek(SeekFrom::Start(COMPRESSED_SIG_LEN as u64))
                .map_err(|_| PbixModelError::invalid("data_model_read"))?;
            let mut pos = COMPRESSED_SIG_LEN as u64;
            let mut out = Vec::new();
            let mut decoder =
                Xpress9Decoder::new().map_err(|_| PbixModelError::budget("MemoryError"))?;
            while pos < total_size {
                budget.check_deadline()?;
                let uncomp_u32 = read_u32_le(reader)?;
                let comp_u32 = read_u32_le(reader)?;
                pos = pos
                    .checked_add(8)
                    .ok_or_else(|| PbixModelError::invalid("data_model_truncated"))?;
                let comp_len =
                    usize::try_from(comp_u32).map_err(|_| PbixModelError::budget("MemoryError"))?;
                let uncomp_len = usize::try_from(uncomp_u32)
                    .map_err(|_| PbixModelError::budget("MemoryError"))?;
                if pos
                    .checked_add(comp_u32 as u64)
                    .is_none_or(|e| e > total_size)
                {
                    return Err(PbixModelError::invalid("data_model_truncated"));
                }
                let next_total = out
                    .len()
                    .checked_add(uncomp_len)
                    .filter(|&t| t <= cap)
                    .ok_or_else(|| PbixModelError::budget("MemoryError"))?;
                let compressed = read_exact_bounded(reader, comp_len, budget)?;
                pos += comp_u32 as u64;
                let start = out.len();
                out.try_reserve(uncomp_len)
                    .map_err(|_| PbixModelError::budget("MemoryError"))?;
                out.resize(next_total, 0);
                decoder
                    .decode_chunk(&compressed, &mut out[start..next_total])
                    .map_err(|_| PbixModelError::invalid("RuntimeError"))?;
            }
            Ok(out)
        }
        CompressionKind::MultiThreaded => {
            reader
                .seek(SeekFrom::Start(COMPRESSED_SIG_LEN as u64))
                .map_err(|_| PbixModelError::invalid("data_model_read"))?;
            let main_chunks = read_u64_le(reader)?;
            let prefix_chunks = read_u64_le(reader)?;
            let prefix_threads = read_u64_le(reader)?;
            let main_threads = read_u64_le(reader)?;
            let _chunk_uncomp = read_u64_le(reader)?;
            let mut pos = (COMPRESSED_SIG_LEN + 40) as u64;
            if prefix_threads > MAX_CHUNK_GROUPS
                || main_threads > MAX_CHUNK_GROUPS
                || prefix_chunks > MAX_CHUNK_GROUPS
                || main_chunks > MAX_CHUNK_GROUPS
            {
                return Err(PbixModelError::budget("MemoryError"));
            }
            let mut out = Vec::new();
            for (threads, chunks) in [(prefix_threads, prefix_chunks), (main_threads, main_chunks)]
            {
                if chunks == 0 {
                    continue;
                }
                for _ in 0..threads {
                    let mut decoder =
                        Xpress9Decoder::new().map_err(|_| PbixModelError::budget("MemoryError"))?;
                    for _ in 0..chunks {
                        budget.check_deadline()?;
                        let uncomp_u32 = read_u32_le(reader)?;
                        let comp_u32 = read_u32_le(reader)?;
                        pos = pos
                            .checked_add(8)
                            .ok_or_else(|| PbixModelError::invalid("data_model_truncated"))?;
                        if pos
                            .checked_add(comp_u32 as u64)
                            .is_none_or(|e| e > total_size)
                        {
                            return Err(PbixModelError::invalid("data_model_truncated"));
                        }
                        let comp_len = usize::try_from(comp_u32)
                            .map_err(|_| PbixModelError::budget("MemoryError"))?;
                        let uncomp_len = usize::try_from(uncomp_u32)
                            .map_err(|_| PbixModelError::budget("MemoryError"))?;
                        let next_total = out
                            .len()
                            .checked_add(uncomp_len)
                            .filter(|&t| t <= cap)
                            .ok_or_else(|| PbixModelError::budget("MemoryError"))?;
                        let compressed = read_exact_bounded(reader, comp_len, budget)?;
                        pos += comp_u32 as u64;
                        let start = out.len();
                        out.try_reserve(uncomp_len)
                            .map_err(|_| PbixModelError::budget("MemoryError"))?;
                        out.resize(next_total, 0);
                        decoder
                            .decode_chunk(&compressed, &mut out[start..next_total])
                            .map_err(|_| PbixModelError::invalid("RuntimeError"))?;
                    }
                }
            }
            Ok(out)
        }
    }
}

struct XmlElement {
    tag: String,
    text: String,
    children: Vec<XmlElement>,
}

impl XmlElement {
    fn child_text(&self, name: &str) -> Option<&str> {
        self.children
            .iter()
            .find(|c| c.tag == name)
            .map(|c| c.text.as_str())
    }

    fn children_named<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a XmlElement> {
        self.children.iter().filter(move |c| c.tag == name)
    }
}

fn unescape_xml(raw: &str) -> PbixResult<String> {
    if !raw.contains('&') {
        return Ok(raw.to_owned());
    }
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        let semi = after
            .find(';')
            .ok_or_else(|| PbixModelError::invalid("abf_xml_entity"))?;
        let entity = &after[..semi];
        match entity {
            "lt" => out.push('<'),
            "gt" => out.push('>'),
            "amp" => out.push('&'),
            "apos" => out.push('\''),
            "quot" => out.push('"'),
            _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                let code = u32::from_str_radix(&entity[2..], 16)
                    .map_err(|_| PbixModelError::invalid("abf_xml_entity"))?;
                let ch = char::from_u32(code)
                    .ok_or_else(|| PbixModelError::invalid("abf_xml_entity"))?;
                out.push(ch);
            }
            _ if entity.starts_with('#') => {
                let code = entity[1..]
                    .parse::<u32>()
                    .map_err(|_| PbixModelError::invalid("abf_xml_entity"))?;
                let ch = char::from_u32(code)
                    .ok_or_else(|| PbixModelError::invalid("abf_xml_entity"))?;
                out.push(ch);
            }
            _ => return Err(PbixModelError::invalid("abf_xml_entity")),
        }
        rest = &after[semi + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

fn parse_xml(input: &str) -> PbixResult<XmlElement> {
    let mut pos = 0usize;
    let mut stack: Vec<XmlElement> = Vec::new();
    let mut root: Option<XmlElement> = None;
    let mut node_count = 0usize;

    while let Some(lt_rel) = input[pos..].find('<') {
        let lt = pos + lt_rel;
        if lt > pos
            && let Some(top) = stack.last_mut()
        {
            let text = unescape_xml(&input[pos..lt])?;
            top.text.push_str(&text);
        }
        let rest = &input[lt..];
        if rest.starts_with("<?") {
            let end = rest
                .find("?>")
                .ok_or_else(|| PbixModelError::invalid("abf_xml_malformed"))?;
            pos = lt + end + 2;
            continue;
        }
        if rest.starts_with("<!--") {
            let end = rest
                .find("-->")
                .ok_or_else(|| PbixModelError::invalid("abf_xml_malformed"))?;
            pos = lt + end + 3;
            continue;
        }
        if rest.starts_with("<!") {
            return Err(PbixModelError::invalid("abf_xml_doctype"));
        }
        if rest.starts_with("</") {
            let gt = rest
                .find('>')
                .ok_or_else(|| PbixModelError::invalid("abf_xml_malformed"))?;
            let close_name = rest[2..gt].trim();
            let elem = stack
                .pop()
                .ok_or_else(|| PbixModelError::invalid("abf_xml_malformed"))?;
            if elem.tag != close_name {
                return Err(PbixModelError::invalid("abf_xml_mismatch"));
            }
            if let Some(parent) = stack.last_mut() {
                parent.children.push(elem);
            } else {
                root = Some(elem);
            }
            pos = lt + gt + 1;
            continue;
        }
        let gt = rest
            .find('>')
            .ok_or_else(|| PbixModelError::invalid("abf_xml_malformed"))?;
        let inner = rest[1..gt].trim();
        let (self_closing, header) = match inner.strip_suffix('/') {
            Some(trimmed) => (true, trimmed.trim()),
            None => (false, inner),
        };
        let tag = header
            .split(|c: char| c.is_ascii_whitespace())
            .next()
            .filter(|t| !t.is_empty())
            .ok_or_else(|| PbixModelError::invalid("abf_xml_malformed"))?
            .to_owned();
        node_count += 1;
        if node_count > MAX_XML_NODES || stack.len() >= 64 {
            return Err(PbixModelError::budget("output_limit"));
        }
        let elem = XmlElement {
            tag,
            text: String::new(),
            children: Vec::new(),
        };
        if self_closing {
            if let Some(parent) = stack.last_mut() {
                parent.children.push(elem);
            } else {
                root = Some(elem);
            }
        } else {
            stack.push(elem);
        }
        pos = lt + gt + 1;
    }

    if !stack.is_empty() {
        return Err(PbixModelError::invalid("abf_xml_malformed"));
    }
    root.ok_or_else(|| PbixModelError::invalid("abf_xml_empty"))
}

fn decode_utf16_bom(bytes: &[u8]) -> PbixResult<String> {
    if bytes.len() < 2 {
        return Err(PbixModelError::invalid("abf_xml_encoding"));
    }
    let (body, big_endian) = if bytes.starts_with(&[0xff, 0xfe]) {
        (&bytes[2..], false)
    } else if bytes.starts_with(&[0xfe, 0xff]) {
        (&bytes[2..], true)
    } else {
        (bytes, false)
    };
    if !body.len().is_multiple_of(2) {
        return Err(PbixModelError::invalid("abf_xml_encoding"));
    }
    let units: Vec<u16> = body
        .as_chunks::<2>()
        .0
        .iter()
        .map(|p| {
            if big_endian {
                u16::from_be_bytes([p[0], p[1]])
            } else {
                u16::from_le_bytes([p[0], p[1]])
            }
        })
        .collect();
    let decoded =
        String::from_utf16(&units).map_err(|_| PbixModelError::invalid("abf_xml_encoding"))?;
    Ok(decoded.trim_end_matches('\0').to_owned())
}

fn is_utf16(bytes: &[u8]) -> bool {
    bytes.starts_with(&[0xff, 0xfe])
        || bytes.starts_with(&[0xfe, 0xff])
        || (bytes.len() >= 2 && bytes[0] != 0 && bytes[1] == 0)
}

fn decode_virtual_directory(bytes: &[u8]) -> PbixResult<Cow<'_, str>> {
    if is_utf16(bytes) {
        return decode_utf16_bom(bytes).map(Cow::Owned);
    }
    std::str::from_utf8(bytes)
        .map(Cow::Borrowed)
        .map_err(|_| PbixModelError::invalid("abf_vd_encoding"))
}

fn parse_u64_field(elem: &XmlElement, name: &str) -> PbixResult<u64> {
    elem.child_text(name)
        .ok_or_else(|| PbixModelError::invalid("abf_xml_field"))?
        .trim()
        .parse::<u64>()
        .map_err(|_| PbixModelError::invalid("abf_xml_field"))
}

fn parse_abf_container(
    buffer: &[u8],
    budget: &DecodeBudget,
) -> PbixResult<(Vec<FileLogEntry>, bool, bool)> {
    budget.check_deadline()?;
    if buffer.len() < HEADER_PAGE_END {
        return Err(PbixModelError::invalid("abf_header_truncated"));
    }
    let header_xml = decode_utf16_bom(&buffer[HEADER_OFFSET..HEADER_PAGE_END])?;
    let header = parse_xml(&header_xml)?;
    let error_code = header.child_text("ErrorCode") == Some("true");
    let apply_compression = header.child_text("ApplyCompression") == Some("true");
    let vd_offset = usize::try_from(parse_u64_field(&header, "m_cbOffsetHeader")?)
        .map_err(|_| PbixModelError::invalid("abf_offset_overflow"))?;
    let vd_size = usize::try_from(parse_u64_field(&header, "DataSize")?)
        .map_err(|_| PbixModelError::invalid("abf_size_overflow"))?;
    let vd_end = vd_offset
        .checked_add(vd_size)
        .filter(|&e| e <= buffer.len())
        .ok_or_else(|| PbixModelError::invalid("abf_vd_out_of_bounds"))?;
    let vd = parse_xml(&decode_virtual_directory(&buffer[vd_offset..vd_end])?)?;

    struct VdFile {
        path: String,
        size: u64,
        offset_header: u64,
    }
    let mut vd_files = Vec::new();
    for entry in vd.children_named("BackupFile") {
        let path = entry
            .child_text("Path")
            .ok_or_else(|| PbixModelError::invalid("abf_vd_field"))?
            .to_owned();
        let size = parse_u64_field(entry, "Size")?;
        let offset_header = parse_u64_field(entry, "m_cbOffsetHeader")?;
        vd_files.push(VdFile {
            path,
            size,
            offset_header,
        });
    }
    let last_log = vd_files
        .last()
        .ok_or_else(|| PbixModelError::invalid("abf_log_missing"))?;
    let log_offset = usize::try_from(last_log.offset_header)
        .map_err(|_| PbixModelError::invalid("abf_offset_overflow"))?;
    let log_raw_size = if error_code {
        last_log
            .size
            .checked_sub(4)
            .ok_or_else(|| PbixModelError::invalid("abf_log_truncated"))?
    } else {
        last_log.size
    };
    let log_size =
        usize::try_from(log_raw_size).map_err(|_| PbixModelError::invalid("abf_size_overflow"))?;
    let log_end = log_offset
        .checked_add(log_size)
        .filter(|&e| e <= buffer.len())
        .ok_or_else(|| PbixModelError::invalid("abf_log_out_of_bounds"))?;
    let log_xml = decode_utf16_bom(&buffer[log_offset..log_end])?;
    let backup_log = parse_xml(&log_xml)?;

    let file_groups: Vec<&XmlElement> = backup_log
        .children_named("FileGroups")
        .flat_map(|g| g.children_named("FileGroup"))
        .collect();
    let persist_root = file_groups
        .get(1)
        .and_then(|fg| fg.child_text("PersistLocationPath"))
        .map(|s| format!("{s}\\"))
        .unwrap_or_default();

    let vd_by_path: HashMap<&str, &VdFile> =
        vd_files.iter().map(|f| (f.path.as_str(), f)).collect();
    let mut matched = Vec::new();
    for fg in file_groups {
        for fl in fg.children_named("FileList") {
            for bf in fl.children_named("BackupFile") {
                let Some(storage_path) = bf.child_text("StoragePath") else {
                    continue;
                };
                let Some(vd_file) = vd_by_path.get(storage_path) else {
                    continue;
                };
                let full_path = bf.child_text("Path").unwrap_or_default();
                let size_from_log = parse_u64_field(bf, "Size")?;
                let rel_path = if !persist_root.is_empty() {
                    full_path
                        .strip_prefix(&persist_root)
                        .unwrap_or(full_path)
                        .to_owned()
                } else {
                    full_path.to_owned()
                };
                let file_name = rel_path.rsplit('\\').next().unwrap_or(&rel_path).to_owned();
                matched.push(FileLogEntry {
                    path: rel_path,
                    file_name,
                    storage_path: storage_path.to_owned(),
                    size: vd_file.size,
                    size_from_log,
                    offset_header: vd_file.offset_header,
                });
            }
        }
    }

    Ok((matched, error_code, apply_compression))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::HydrationLimits;

    fn utf16(text: &str) -> Vec<u8> {
        text.encode_utf16().flat_map(u16::to_le_bytes).collect()
    }

    fn container(directory: impl Fn(&str) -> Vec<u8>) -> Vec<u8> {
        let log = utf16(
            "<BackupLog><FileGroups><FileGroup><FileList><BackupFile><Path>C:\\a\\model.bin</Path>\
             <StoragePath>1.bin</StoragePath><Size>5</Size></BackupFile></FileList></FileGroup>\
             </FileGroups></BackupLog>",
        );
        let entries: String = (0..80)
            .map(|i| {
                format!(
                    "<BackupFile><Path>extra{i}</Path><Size>0</Size>\
                     <m_cbOffsetHeader>0</m_cbOffsetHeader></BackupFile>"
                )
            })
            .collect();
        let directory = directory(&format!(
            "<VirtualDirectory>{entries}<BackupFile><Path>1.bin</Path><Size>5</Size>\
             <m_cbOffsetHeader>4096</m_cbOffsetHeader></BackupFile><BackupFile><Path>log</Path>\
             <Size>{}</Size><m_cbOffsetHeader>4101</m_cbOffsetHeader></BackupFile>\
             </VirtualDirectory>",
            log.len()
        ));
        let mut buffer = vec![0u8; HEADER_PAGE_END];
        let header = utf16(&format!(
            "<BackupLogHeader><m_cbOffsetHeader>{}</m_cbOffsetHeader><DataSize>{}</DataSize>\
             <ErrorCode>false</ErrorCode><ApplyCompression>false</ApplyCompression>\
             </BackupLogHeader>",
            HEADER_PAGE_END + 5 + log.len(),
            directory.len()
        ));
        buffer[HEADER_OFFSET..HEADER_OFFSET + header.len()].copy_from_slice(&header);
        buffer.extend_from_slice(b"model");
        buffer.extend_from_slice(&log);
        buffer.extend_from_slice(&directory);
        buffer
    }

    #[test]
    fn thread_groups_without_chunks_create_no_decoders() {
        let budget = DecodeBudget::new(&HydrationLimits {
            max_seconds: 0.5,
            ..HydrationLimits::default()
        })
        .unwrap();
        let mut stream = utf16(MULTI_THREAD_SIG);
        stream.resize(COMPRESSED_SIG_LEN, 0);
        for field in [0, 0, MAX_CHUNK_GROUPS, MAX_CHUNK_GROUPS, 0] {
            stream.extend(field.to_le_bytes());
        }
        let error = AbfDataModel::from_reader(std::io::Cursor::new(stream), &budget).unwrap_err();
        assert_eq!(error.detail.as_deref(), Some("abf_header_truncated"));
    }

    #[test]
    fn the_virtual_directory_is_read_in_every_encoding() {
        let budget = DecodeBudget::new(&HydrationLimits::default()).unwrap();
        let marked = |text: &str| [vec![0xff, 0xfe], utf16(text)].concat();
        for buffer in [
            container(utf16),
            container(marked),
            container(|text| text.as_bytes().to_vec()),
        ] {
            let (files, _, _) = parse_abf_container(&buffer, &budget).unwrap();
            assert_eq!(files.len(), 1);
            assert_eq!(files[0].file_name, "model.bin");
            assert_eq!((files[0].offset_header, files[0].size), (4096, 5));
        }
        let mut odd = utf16("<A/>");
        odd.push(0);
        assert!(parse_abf_container(&container(|_| odd.clone()), &budget).is_err());
    }
}
