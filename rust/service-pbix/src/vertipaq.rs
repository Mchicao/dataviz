use std::collections::HashMap;

use crate::abf::AbfDataModel;
use crate::error::{
    DecodeBudget, MAX_DICTIONARY_STRINGS, MAX_IDF_SEGMENTS, PbixModelError, PbixResult,
};
use crate::schema::ScaledOffset;
use crate::xmhuffman;

pub const XM_DATA_ID_NULL: u64 = 2;
pub const XM_FIRST_DATA_ID: u64 = XM_DATA_ID_NULL + 1;

const HUFFMAN_GENERAL: u32 = 0x000a_ba92;
const HUFFMAN_SINGLE_CHARSET: u32 = 0x000a_ba91;
const DICT_BEGIN_MARK: [u8; 4] = [0xdd, 0xcc, 0xbb, 0xaa];
const DICT_END_MARK: [u8; 4] = [0xcd, 0xab, 0xcd, 0xab];
const HANDLE_ELEMENT_SIZE: [u8; 4] = [0x08, 0x00, 0x00, 0x00];

const CP_OPEN: &[u8; 6] = b"<1:CP\0";
const CP_CLOSE: &[u8; 6] = b"CP:1>\0";
const CS_OPEN: &[u8; 6] = b"<1:CS\0";
const CS_CLOSE: &[u8; 6] = b"CS:1>\0";
const SS_OPEN: &[u8; 6] = b"<1:SS\0";
const SS_CLOSE: &[u8; 6] = b"SS:1>\0";
const RLE_HYBRID_CLASS: u32 = 703_066;
const VALUE_DICTIONARY_TYPE: i64 = 2;

struct Cursor<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn is_eof(&self) -> bool {
        self.pos >= self.data.len()
    }

    fn read_bytes(&mut self, len: usize) -> PbixResult<&'a [u8]> {
        let end = self
            .pos
            .checked_add(len)
            .filter(|&e| e <= self.data.len())
            .ok_or_else(|| PbixModelError::invalid("vertipaq_truncated"))?;
        let slice = &self.data[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    fn read_u8(&mut self) -> PbixResult<u8> {
        Ok(self.read_bytes(1)?[0])
    }

    fn read_i8(&mut self) -> PbixResult<i8> {
        Ok(self.read_u8()? as i8)
    }

    fn read_u32_le(&mut self) -> PbixResult<u32> {
        let b = self.read_bytes(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn read_i32_le(&mut self) -> PbixResult<i32> {
        Ok(self.read_u32_le()? as i32)
    }

    fn read_u64_le(&mut self) -> PbixResult<u64> {
        let b = self.read_bytes(8)?;
        Ok(u64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    fn read_i64_le(&mut self) -> PbixResult<i64> {
        Ok(self.read_u64_le()? as i64)
    }

    fn expect_tag(&mut self, tag: &[u8]) -> PbixResult<()> {
        let actual = self.read_bytes(tag.len())?;
        if actual != tag {
            return Err(PbixModelError::invalid("vertipaq_bad_tag"));
        }
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub struct SegmentMeta {
    pub min_data_id: u64,
    pub has_nulls: bool,
    pub count_bit_packed: u64,
    pub bit_width: u32,
    pub records: u64,
}

fn bit_width_for_class(class_id: u32) -> u32 {
    if (703_031..=703_040).contains(&class_id) {
        class_id - 703_030
    } else if class_id == 703_042 {
        12
    } else if class_id == 703_046 {
        16
    } else if class_id == 703_051 {
        21
    } else if class_id == 703_062 {
        32
    } else {
        0
    }
}

fn read_cs_element(cursor: &mut Cursor<'_>, is_subsegment: bool) -> PbixResult<SegmentMeta> {
    cursor.expect_tag(CS_OPEN)?;
    let records = cursor.read_u64_le()?;
    let _base_id = cursor.read_u64_le()?;
    let (bit_width, min_data_id, has_nulls) = if !is_subsegment {
        let compression_class = cursor.read_u32_le()?;
        let sub_compression_class = cursor.read_u32_le()?;
        if compression_class == RLE_HYBRID_CLASS {
            let _ = cursor.read_bytes(25)?;
        }
        let _first_run_value = cursor.read_u32_le()?;
        cursor.expect_tag(SS_OPEN)?;
        let _distinct_states = cursor.read_u64_le()?;
        let min_id = cursor.read_u32_le()?;
        let _max_id = cursor.read_u32_le()?;
        let _orig_min = cursor.read_u32_le()?;
        let _rle_sort_order = cursor.read_i64_le()?;
        let _row_count = cursor.read_u64_le()?;
        let has_nulls = cursor.read_u8()? != 0;
        let _rle_runs = cursor.read_u64_le()?;
        let _others_rle_runs = cursor.read_u64_le()?;
        cursor.expect_tag(SS_CLOSE)?;
        let bw = if compression_class == RLE_HYBRID_CLASS {
            bit_width_for_class(sub_compression_class)
        } else {
            bit_width_for_class(compression_class)
        };
        (bw, u64::from(min_id), has_nulls)
    } else {
        (0, 0, false)
    };
    let has_subsegment = cursor.read_u8()? != 0;
    let count_bit_packed = if has_subsegment {
        if is_subsegment {
            return Err(PbixModelError::invalid("vertipaq_nested_subsegment"));
        }
        let sub = read_cs_element(cursor, true)?;
        sub.records
    } else {
        0
    };
    cursor.expect_tag(CS_CLOSE)?;
    Ok(SegmentMeta {
        min_data_id,
        has_nulls,
        count_bit_packed,
        bit_width,
        records,
    })
}

pub fn parse_idfmeta(data: &[u8]) -> PbixResult<Vec<SegmentMeta>> {
    let mut cursor = Cursor::new(data);
    cursor.expect_tag(CP_OPEN)?;
    let num_segments = usize::try_from(cursor.read_u64_le()?)
        .ok()
        .filter(|&n| n <= MAX_IDF_SEGMENTS)
        .ok_or_else(|| PbixModelError::budget("MemoryError"))?;
    let mut segments = Vec::with_capacity(num_segments.min(64));
    for _ in 0..num_segments {
        segments.push(read_cs_element(&mut cursor, false)?);
    }
    cursor.expect_tag(CP_CLOSE)?;
    Ok(segments)
}

#[derive(Debug, Clone, Copy)]
pub struct RleEntry {
    pub data_value: u32,
    pub repeat_value: u32,
}

#[derive(Debug, Clone)]
pub struct IdfSegment {
    pub primary: Vec<RleEntry>,
    pub sub_segment: Vec<u64>,
}

pub fn parse_idf(data: &[u8], budget: &DecodeBudget) -> PbixResult<Vec<IdfSegment>> {
    let mut cursor = Cursor::new(data);
    let mut segments = Vec::new();
    while !cursor.is_eof() {
        budget.check_deadline()?;
        if segments.len() >= MAX_IDF_SEGMENTS {
            return Err(PbixModelError::budget("MemoryError"));
        }
        let primary_count = usize::try_from(cursor.read_u64_le()?)
            .map_err(|_| PbixModelError::budget("MemoryError"))?;
        let primary_bytes = primary_count
            .checked_mul(8)
            .ok_or_else(|| PbixModelError::invalid("vertipaq_overflow"))?;
        let primary_raw = cursor.read_bytes(primary_bytes)?;
        let mut primary = Vec::with_capacity(primary_count);
        for chunk in primary_raw.as_chunks::<8>().0 {
            primary.push(RleEntry {
                data_value: u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]),
                repeat_value: u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]),
            });
        }
        let sub_count = usize::try_from(cursor.read_u64_le()?)
            .map_err(|_| PbixModelError::budget("MemoryError"))?;
        let sub_bytes = sub_count
            .checked_mul(8)
            .ok_or_else(|| PbixModelError::invalid("vertipaq_overflow"))?;
        let sub_raw = cursor.read_bytes(sub_bytes)?;
        let mut sub_segment = Vec::with_capacity(sub_count);
        for chunk in sub_raw.as_chunks::<8>().0 {
            sub_segment.push(u64::from_le_bytes([
                chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
            ]));
        }
        segments.push(IdfSegment {
            primary,
            sub_segment,
        });
    }
    Ok(segments)
}

#[derive(Debug, Clone)]
pub enum DictionaryValues {
    Strings(Vec<String>),
    Integers(Vec<i64>),
    Floats(Vec<f64>),
}

impl DictionaryValues {
    pub fn len(&self) -> usize {
        match self {
            Self::Strings(v) => v.len(),
            Self::Integers(v) => v.len(),
            Self::Floats(v) => v.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

fn decode_utf16le_strings(raw: &[u8]) -> PbixResult<Vec<String>> {
    if !raw.len().is_multiple_of(2) {
        return Err(PbixModelError::invalid("vertipaq_utf16_len"));
    }
    let units: Vec<u16> = raw
        .as_chunks::<2>()
        .0
        .iter()
        .map(|p| u16::from_le_bytes([p[0], p[1]]))
        .collect();
    let full =
        String::from_utf16(&units).map_err(|_| PbixModelError::invalid("vertipaq_utf16_decode"))?;
    let mut parts: Vec<String> = full.split('\0').map(str::to_owned).collect();
    let _ = parts.pop();
    Ok(parts)
}

pub fn parse_dictionary(data: &[u8], budget: &DecodeBudget) -> PbixResult<DictionaryValues> {
    budget.check_deadline()?;
    let mut cursor = Cursor::new(data);
    let dict_type = cursor.read_i32_le()?;
    let _hash_info = cursor.read_bytes(24)?;
    match dict_type {
        0 => {
            let count = usize::try_from(cursor.read_u64_le()?)
                .ok()
                .filter(|&n| n <= MAX_DICTIONARY_STRINGS)
                .ok_or_else(|| PbixModelError::budget("MemoryError"))?;
            let elem_size = cursor.read_u32_le()?;
            let bytes_needed = match elem_size {
                4 | 8 => count
                    .checked_mul(elem_size as usize)
                    .ok_or_else(|| PbixModelError::invalid("vertipaq_overflow"))?,
                _ => return Err(PbixModelError::invalid("vertipaq_dict_elem_size")),
            };
            let raw = cursor.read_bytes(bytes_needed)?;
            let _res = budget.reserve_memory(count.saturating_mul(8))?;
            let mut values = Vec::with_capacity(count);
            if elem_size == 4 {
                for c in raw.as_chunks::<4>().0 {
                    values.push(i64::from(i32::from_le_bytes([c[0], c[1], c[2], c[3]])));
                }
            } else {
                for c in raw.as_chunks::<8>().0 {
                    values.push(i64::from_le_bytes([
                        c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7],
                    ]));
                }
            }
            Ok(DictionaryValues::Integers(values))
        }
        1 => {
            let count = usize::try_from(cursor.read_u64_le()?)
                .ok()
                .filter(|&n| n <= MAX_DICTIONARY_STRINGS)
                .ok_or_else(|| PbixModelError::budget("MemoryError"))?;
            let elem_size = cursor.read_u32_le()?;
            if elem_size != 8 {
                return Err(PbixModelError::invalid("vertipaq_dict_elem_size"));
            }
            let bytes_needed = count
                .checked_mul(8)
                .ok_or_else(|| PbixModelError::invalid("vertipaq_overflow"))?;
            let raw = cursor.read_bytes(bytes_needed)?;
            let _res = budget.reserve_memory(bytes_needed)?;
            let mut values = Vec::with_capacity(count);
            for c in raw.as_chunks::<8>().0 {
                values.push(f64::from_bits(u64::from_le_bytes([
                    c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7],
                ])));
            }
            Ok(DictionaryValues::Floats(values))
        }
        2 => {
            let _store_string_count = cursor.read_i64_le()?;
            let _f_store_compressed = cursor.read_i8()?;
            let _store_longest_string = cursor.read_i64_le()?;
            let page_count_raw = cursor.read_i64_le()?;
            if page_count_raw < 0 {
                return Err(PbixModelError::invalid("vertipaq_page_count"));
            }
            let page_count = usize::try_from(page_count_raw)
                .ok()
                .filter(|&n| n <= MAX_IDF_SEGMENTS)
                .ok_or_else(|| PbixModelError::budget("MemoryError"))?;

            enum RawPage<'a> {
                Uncompressed(&'a [u8]),
                Compressed {
                    store_total_bits: u32,
                    is_general: bool,
                    charset_byte: u8,
                    encode_array: &'a [u8],
                    bitstream: &'a [u8],
                },
            }

            let mut pages = Vec::with_capacity(page_count.min(64));
            for _ in 0..page_count {
                budget.check_deadline()?;
                let _page_mask = cursor.read_u64_le()?;
                let _page_contains_nulls = cursor.read_u8()?;
                let _page_start_index = cursor.read_u64_le()?;
                let string_count = cursor.read_u64_le()?;
                let compressed_flag = cursor.read_u8()?;
                cursor.expect_tag(&DICT_BEGIN_MARK)?;
                match compressed_flag {
                    0 => {
                        let _remaining = cursor.read_u64_le()?;
                        let used_chars = cursor.read_u64_le()?;
                        let alloc_size = cursor.read_u64_le()?;
                        let used_bytes_u64 = used_chars
                            .checked_mul(2)
                            .filter(|&b| b <= alloc_size)
                            .ok_or_else(|| PbixModelError::invalid("vertipaq_page_size"))?;
                        let used_bytes = usize::try_from(used_bytes_u64)
                            .map_err(|_| PbixModelError::budget("MemoryError"))?;
                        let pad_bytes = usize::try_from(alloc_size - used_bytes_u64)
                            .map_err(|_| PbixModelError::budget("MemoryError"))?;
                        let slice = cursor.read_bytes(used_bytes)?;
                        let _ = cursor.read_bytes(pad_bytes)?;
                        pages.push((string_count, RawPage::Uncompressed(slice)));
                    }
                    1 => {
                        let store_total_bits = cursor.read_u32_le()?;
                        let charset_id = cursor.read_u32_le()?;
                        let comp_len_u64 = cursor.read_u64_le()?;
                        let is_general = charset_id == HUFFMAN_GENERAL;
                        let charset_byte = if charset_id == HUFFMAN_SINGLE_CHARSET {
                            cursor.read_u8()?
                        } else {
                            0
                        };
                        let _ui_decode_bits = cursor.read_u32_le()?;
                        let encode_array = cursor.read_bytes(128)?;
                        let _ui64_buffer_size = cursor.read_u64_le()?;
                        let comp_len = usize::try_from(comp_len_u64)
                            .map_err(|_| PbixModelError::budget("MemoryError"))?;
                        let bitstream = cursor.read_bytes(comp_len)?;
                        pages.push((
                            string_count,
                            RawPage::Compressed {
                                store_total_bits,
                                is_general,
                                charset_byte,
                                encode_array,
                                bitstream,
                            },
                        ));
                    }
                    _ => return Err(PbixModelError::invalid("vertipaq_page_flag")),
                }
                cursor.expect_tag(&DICT_END_MARK)?;
            }

            let num_handles = usize::try_from(cursor.read_u64_le()?)
                .ok()
                .filter(|&n| n <= MAX_DICTIONARY_STRINGS)
                .ok_or_else(|| PbixModelError::budget("MemoryError"))?;
            cursor.expect_tag(&HANDLE_ELEMENT_SIZE)?;
            let handle_bytes = num_handles
                .checked_mul(8)
                .ok_or_else(|| PbixModelError::invalid("vertipaq_overflow"))?;
            let raw_handles = cursor.read_bytes(handle_bytes)?;
            let mut offsets_by_page: HashMap<u32, Vec<u32>> = HashMap::new();
            for chunk in raw_handles.as_chunks::<8>().0 {
                let offset = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
                let page_id = u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]);
                offsets_by_page.entry(page_id).or_default().push(offset);
            }

            let mut values = Vec::new();
            let mut total_str_bytes = 0usize;
            for (page_id, (string_count, page)) in pages.into_iter().enumerate() {
                budget.check_deadline()?;
                let page_strings = match page {
                    RawPage::Uncompressed(raw) => decode_utf16le_strings(raw)?,
                    RawPage::Compressed {
                        store_total_bits,
                        is_general,
                        charset_byte,
                        encode_array,
                        bitstream,
                    } => {
                        let pid = u32::try_from(page_id)
                            .map_err(|_| PbixModelError::invalid("vertipaq_page_id"))?;
                        let offsets = offsets_by_page.get(&pid).map_or(&[][..], Vec::as_slice);
                        xmhuffman::decode_page_strings(
                            bitstream,
                            encode_array,
                            offsets,
                            store_total_bits,
                            is_general,
                            charset_byte,
                            budget,
                        )?
                    }
                };
                if page_strings.len() as u64 != string_count {
                    return Err(PbixModelError::invalid("vertipaq_page_strings"));
                }
                if values.len().saturating_add(page_strings.len()) > MAX_DICTIONARY_STRINGS {
                    return Err(PbixModelError::budget("MemoryError"));
                }
                for s in page_strings {
                    total_str_bytes = total_str_bytes
                        .checked_add(s.len())
                        .filter(|&b| b <= budget.memory_cap())
                        .ok_or_else(|| PbixModelError::budget("MemoryError"))?;
                    values.push(s);
                }
            }
            Ok(DictionaryValues::Strings(values))
        }
        _ => Err(PbixModelError::invalid("vertipaq_dict_type")),
    }
}

pub fn parse_hidx_table(data: &[u8], budget: &DecodeBudget) -> PbixResult<HashMap<u32, u32>> {
    budget.check_deadline()?;
    let mut cursor = Cursor::new(data);
    let _hash_algorithm = cursor.read_i32_le()?;
    let _hash_entry_size = cursor.read_u32_le()?;
    let hash_bin_size = cursor.read_u32_le()? as usize;
    let local_entry_count = cursor.read_u32_le()? as usize;
    let c_bins = usize::try_from(cursor.read_u64_le()?)
        .map_err(|_| PbixModelError::budget("MemoryError"))?;
    let _num_records = cursor.read_i64_le()?;
    let _current_mask = cursor.read_i64_le()?;
    let hash_stats = cursor.read_u8()?;
    if hash_stats != 0 {
        let _ = cursor.read_bytes(48)?;
        let elem_count = usize::try_from(cursor.read_u64_le()?)
            .map_err(|_| PbixModelError::budget("MemoryError"))?;
        let elem_size = cursor.read_u32_le()? as usize;
        if elem_size != 4 && elem_size != 8 {
            return Err(PbixModelError::invalid("vertipaq_hidx_elem_size"));
        }
        let hist_bytes = elem_count
            .checked_mul(elem_size)
            .ok_or_else(|| PbixModelError::invalid("vertipaq_overflow"))?;
        let _ = cursor.read_bytes(hist_bytes)?;
    }
    let min_bin_size = local_entry_count
        .checked_mul(8)
        .and_then(|v| v.checked_add(16))
        .ok_or_else(|| PbixModelError::invalid("vertipaq_overflow"))?;
    if hash_bin_size < min_bin_size {
        return Err(PbixModelError::invalid("vertipaq_hidx_bin_size"));
    }
    let mut table = HashMap::new();
    for _ in 0..c_bins {
        let bin = cursor.read_bytes(hash_bin_size)?;
        let mut bc = Cursor::new(bin);
        let _chain = bc.read_u64_le()?;
        let _count = bc.read_u32_le()?;
        for _ in 0..local_entry_count {
            let hash = bc.read_u32_le()?;
            let key = bc.read_u32_le()?;
            if hash != 0 {
                table.insert(hash, key);
            }
        }
    }
    let overflow_count = usize::try_from(cursor.read_u64_le()?)
        .map_err(|_| PbixModelError::budget("MemoryError"))?;
    let overflow_bytes = overflow_count
        .checked_mul(8)
        .ok_or_else(|| PbixModelError::invalid("vertipaq_overflow"))?;
    let overflow_raw = cursor.read_bytes(overflow_bytes)?;
    for chunk in overflow_raw.as_chunks::<8>().0 {
        let hash = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        let key = u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]);
        if hash != 0 {
            table.insert(hash, key);
        }
    }
    Ok(table)
}

fn read_bitpacked(
    sub_segment: &[u64],
    entries: usize,
    bit_width: u32,
    min_data_id: u64,
    budget: &DecodeBudget,
) -> PbixResult<Vec<u64>> {
    if entries == 0 || bit_width == 0 || bit_width > 64 {
        return Ok(Vec::new());
    }
    let _res = budget.reserve_memory(entries.saturating_mul(8))?;
    if sub_segment.is_empty() {
        return Err(PbixModelError::invalid("vertipaq_bitpack_empty"));
    }
    if sub_segment.len() == 1 && sub_segment[0] == 0 {
        return Ok(vec![min_data_id; entries]);
    }
    let values_per_word = (64 / bit_width) as usize;
    let mask = if bit_width == 64 {
        u64::MAX
    } else {
        (1u64 << bit_width) - 1
    };
    let mut out = Vec::with_capacity(entries);
    for &word in sub_segment {
        for slot in 0..values_per_word {
            if out.len() >= entries {
                return Ok(out);
            }
            let shift = (slot as u32) * bit_width;
            let raw = (word >> shift) & mask;
            let id = raw
                .checked_add(min_data_id)
                .ok_or_else(|| PbixModelError::invalid("vertipaq_id_overflow"))?;
            out.push(id);
        }
    }
    if out.len() < entries {
        return Err(PbixModelError::invalid("vertipaq_bitpack_truncated"));
    }
    Ok(out)
}

#[derive(Debug, Clone)]
pub enum ColumnDecodeMode {
    Dictionary(DictionaryValues),
    Hidx {
        base_id: f64,
        magnitude: f64,
        scaled: Option<ScaledOffset>,
    },
    None,
}

#[derive(Debug, Clone)]
pub struct DecodedSegmentPlan {
    pub segment: Option<IdfSegment>,
    pub meta: SegmentMeta,
    pub per_entry: Vec<usize>,
    pub real_len: usize,
    pub null_id: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct ColumnSchemaEntry {
    pub table_name: String,
    pub column_name: String,
    pub dictionary: Option<String>,
    pub dictionary_type: Option<i64>,
    pub hidx: Option<String>,
    pub idfs: Vec<String>,
    pub data_type: i64,
    pub base_id: Option<f64>,
    pub magnitude: Option<f64>,
}

impl ColumnSchemaEntry {
    pub fn is_value_encoded(&self) -> bool {
        self.dictionary.is_none()
            && (self.hidx.is_some() || self.dictionary_type == Some(VALUE_DICTIONARY_TYPE))
    }
}

pub struct ColumnDecoder {
    pub column_name: String,
    pub data_type: i64,
    pub mode: ColumnDecodeMode,
    pub segments: Vec<DecodedSegmentPlan>,
}

impl ColumnDecoder {
    pub fn build(
        data_model: &AbfDataModel,
        schema: &ColumnSchemaEntry,
        scaled: Option<ScaledOffset>,
        budget: &DecodeBudget,
    ) -> PbixResult<Self> {
        let mode = if let Some(dict_file) = schema.dictionary.as_deref() {
            let dict_bytes = data_model.get_slice(dict_file, budget)?;
            let values = parse_dictionary(&dict_bytes, budget)?;
            ColumnDecodeMode::Dictionary(values)
        } else if schema.is_value_encoded() {
            let base_id = if scaled.is_some() {
                0.0
            } else {
                schema.base_id.unwrap_or(0.0)
            };
            let magnitude = if scaled.is_some() {
                1.0
            } else {
                schema.magnitude.unwrap_or(1.0)
            };
            if magnitude == 0.0 || !magnitude.is_finite() || !base_id.is_finite() {
                return Err(PbixModelError::unsupported("value_encoded_magnitude"));
            }
            ColumnDecodeMode::Hidx {
                base_id,
                magnitude,
                scaled,
            }
        } else {
            ColumnDecodeMode::None
        };

        let mut segments = Vec::new();
        for idf_name in &schema.idfs {
            budget.check_deadline()?;
            let meta_name = format!("{idf_name}meta");
            let meta_bytes = data_model.get_slice(&meta_name, budget)?;
            let seg_metas = parse_idfmeta(&meta_bytes)?;
            if matches!(mode, ColumnDecodeMode::None) {
                for seg_meta in seg_metas {
                    let real_len = usize::try_from(seg_meta.records)
                        .map_err(|_| PbixModelError::budget("MemoryError"))?;
                    segments.push(DecodedSegmentPlan {
                        segment: None,
                        meta: seg_meta,
                        per_entry: Vec::new(),
                        real_len,
                        null_id: None,
                    });
                }
                continue;
            }
            let idf_bytes = data_model.get_slice(idf_name, budget)?;
            let parsed_idf = parse_idf(&idf_bytes, budget)?;
            if parsed_idf.len() < seg_metas.len() {
                return Err(PbixModelError::invalid("vertipaq_segment_mismatch"));
            }
            for (seg_meta, seg_data) in seg_metas.into_iter().zip(parsed_idf) {
                let (base, null_id) = if seg_meta.has_nulls {
                    let n = if matches!(mode, ColumnDecodeMode::Hidx { .. }) {
                        Some(XM_DATA_ID_NULL)
                    } else {
                        None
                    };
                    (XM_DATA_ID_NULL, n)
                } else {
                    (seg_meta.min_data_id, None)
                };
                let cap = seg_meta.records;
                let mut acc = 0u64;
                let mut per_entry = Vec::with_capacity(seg_data.primary.len());
                for entry in &seg_data.primary {
                    if cap > 0 && acc >= cap {
                        per_entry.push(0);
                        continue;
                    }
                    let mut rv = u64::from(entry.repeat_value);
                    if cap > 0 && acc.saturating_add(rv) > cap {
                        rv = cap - acc;
                    }
                    let rv_usize =
                        usize::try_from(rv).map_err(|_| PbixModelError::budget("MemoryError"))?;
                    per_entry.push(rv_usize);
                    acc = acc
                        .checked_add(rv)
                        .ok_or_else(|| PbixModelError::budget("MemoryError"))?;
                }
                let real_len =
                    usize::try_from(acc).map_err(|_| PbixModelError::budget("MemoryError"))?;
                let mut meta = seg_meta;
                meta.min_data_id = base;
                segments.push(DecodedSegmentPlan {
                    segment: Some(seg_data),
                    meta,
                    per_entry,
                    real_len,
                    null_id,
                });
            }
        }

        Ok(Self {
            column_name: schema.column_name.clone(),
            data_type: schema.data_type,
            mode,
            segments,
        })
    }

    pub fn segment_lengths(&self) -> Vec<usize> {
        self.segments.iter().map(|s| s.real_len).collect()
    }

    pub fn decode_segment_ids(
        &self,
        seg_idx: usize,
        budget: &DecodeBudget,
    ) -> PbixResult<Vec<Option<u64>>> {
        let plan = self
            .segments
            .get(seg_idx)
            .ok_or_else(|| PbixModelError::invalid("vertipaq_segment_index"))?;
        if matches!(self.mode, ColumnDecodeMode::None) {
            return Ok(vec![None; plan.real_len]);
        }
        let seg = plan
            .segment
            .as_ref()
            .ok_or_else(|| PbixModelError::invalid("vertipaq_segment_missing"))?;
        let entries = usize::try_from(plan.meta.count_bit_packed)
            .map_err(|_| PbixModelError::budget("MemoryError"))?;
        let bitpacked = if entries > 0 && plan.meta.bit_width > 0 {
            read_bitpacked(
                &seg.sub_segment,
                entries,
                plan.meta.bit_width,
                plan.meta.min_data_id,
                budget,
            )?
        } else {
            Vec::new()
        };
        let _res = budget.reserve_memory(plan.real_len.saturating_mul(16))?;
        let mut out = Vec::with_capacity(plan.real_len);
        let mut bp_offset = 0usize;
        for (entry, &count) in seg.primary.iter().zip(plan.per_entry.iter()) {
            if count == 0 {
                continue;
            }
            if u64::from(entry.data_value).saturating_add(bp_offset as u64) == 0xffff_ffff {
                let end = bp_offset
                    .checked_add(count)
                    .filter(|&e| e <= bitpacked.len())
                    .ok_or_else(|| PbixModelError::invalid("vertipaq_bitpack_overrun"))?;
                for &id in &bitpacked[bp_offset..end] {
                    if plan.null_id == Some(id) {
                        out.push(None);
                    } else {
                        out.push(Some(id));
                    }
                }
                bp_offset = end;
            } else {
                let val = u64::from(entry.data_value);
                let item = if plan.null_id == Some(val) {
                    None
                } else {
                    Some(val)
                };
                out.resize(out.len() + count, item);
            }
        }
        Ok(out)
    }
}
