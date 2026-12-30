use crate::abf::AbfDataModel;
use crate::error::{
    DecodeBudget, MAX_DICTIONARY_STRINGS, MAX_IDF_SEGMENTS, MemoryReservation, PbixModelError,
    PbixResult, Reserved,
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

pub fn parse_idf(data: &[u8], budget: &DecodeBudget) -> PbixResult<Reserved<Vec<IdfSegment>>> {
    let mut memory = budget.reserve_memory(0)?;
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
        memory.grow(primary_bytes + size_of::<IdfSegment>(), budget)?;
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
        memory.grow(sub_bytes, budget)?;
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
    Ok(memory.hold(segments))
}

#[derive(Debug, Clone)]
pub enum DictionaryValues {
    Strings(Vec<String>),
    Integers(Vec<i64>),
    Floats(Vec<f64>),
}

enum RawPage<'a> {
    Uncompressed(&'a [u8]),
    Compressed {
        store_total_bits: u32,
        charset: Option<u8>,
        encode_array: &'a [u8],
        bitstream: &'a [u8],
    },
}

fn decode_utf16le_strings(
    raw: &[u8],
    texts: &mut Reserved<Vec<String>>,
    budget: &DecodeBudget,
) -> PbixResult<()> {
    let (pairs, rest) = raw.as_chunks::<2>();
    if !rest.is_empty() {
        return Err(PbixModelError::invalid("vertipaq_utf16_len"));
    }
    if xmhuffman::utf16_chars(pairs).any(|unit| unit.is_err()) {
        return Err(PbixModelError::invalid("vertipaq_utf16_decode"));
    }
    for text in pairs
        .split_inclusive(|pair| *pair == [0u8, 0])
        .filter_map(|text| text.strip_suffix(&[[0u8, 0]]))
    {
        let chars = xmhuffman::utf16_chars(text).filter_map(Result::ok);
        xmhuffman::push_text(texts, chars, budget)?;
    }
    Ok(())
}

pub fn parse_dictionary(
    data: &[u8],
    budget: &DecodeBudget,
) -> PbixResult<Reserved<DictionaryValues>> {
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
            let memory = budget.reserve_memory(count.saturating_mul(8))?;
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
            Ok(memory.hold(DictionaryValues::Integers(values)))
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
            let memory = budget.reserve_memory(bytes_needed)?;
            let mut values = Vec::with_capacity(count);
            for c in raw.as_chunks::<8>().0 {
                values.push(f64::from_bits(u64::from_le_bytes([
                    c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7],
                ])));
            }
            Ok(memory.hold(DictionaryValues::Floats(values)))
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
                                charset: (!is_general).then_some(charset_byte),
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
            let _handles = budget.reserve_memory(
                handle_bytes.saturating_add(pages.len().saturating_mul(size_of::<Vec<u32>>())),
            )?;
            let mut offsets_by_page: Vec<Vec<u32>> = vec![Vec::new(); pages.len()];
            for chunk in raw_handles.as_chunks::<8>().0 {
                let offset = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
                let page_id = u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]);
                offsets_by_page
                    .get_mut(page_id as usize)
                    .ok_or_else(|| PbixModelError::invalid("vertipaq_page_strings"))?
                    .push(offset);
            }

            let mut total = 0usize;
            for ((string_count, page), offsets) in pages.iter().zip(&offsets_by_page) {
                let held = match page {
                    RawPage::Uncompressed(raw) => raw
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .filter(|pair| **pair == [0u8, 0])
                        .count(),
                    RawPage::Compressed { .. } => offsets.len(),
                };
                if held as u64 != *string_count {
                    return Err(PbixModelError::invalid("vertipaq_page_strings"));
                }
                total = total.saturating_add(held);
            }
            if total > MAX_DICTIONARY_STRINGS {
                return Err(PbixModelError::budget("MemoryError"));
            }
            let mut values = budget
                .reserve_memory(total.saturating_mul(size_of::<String>()))?
                .hold(Vec::with_capacity(total));
            for ((_, page), offsets) in pages.into_iter().zip(&offsets_by_page) {
                budget.check_deadline()?;
                match page {
                    RawPage::Uncompressed(raw) => decode_utf16le_strings(raw, &mut values, budget)?,
                    RawPage::Compressed {
                        store_total_bits,
                        charset,
                        encode_array,
                        bitstream,
                    } => xmhuffman::decode_page_strings(
                        bitstream,
                        encode_array,
                        offsets,
                        store_total_bits,
                        charset,
                        &mut values,
                        budget,
                    )?,
                }
            }
            let (values, memory) = values.into_parts();
            Ok(memory.hold(DictionaryValues::Strings(values)))
        }
        _ => Err(PbixModelError::invalid("vertipaq_dict_type")),
    }
}

fn bitpack_params(bit_width: u32) -> (usize, u64) {
    let mask = if bit_width == 64 {
        u64::MAX
    } else {
        (1u64 << bit_width) - 1
    };
    ((64 / bit_width) as usize, mask)
}

fn validate_bitpacked(
    sub_segment: &[u64],
    entries: usize,
    bit_width: u32,
    min_data_id: u64,
) -> PbixResult<usize> {
    if entries == 0 || bit_width == 0 || bit_width > 64 {
        return Ok(0);
    }
    if sub_segment.is_empty() {
        return Err(PbixModelError::invalid("vertipaq_bitpack_empty"));
    }
    if sub_segment.len() == 1 && sub_segment[0] == 0 {
        return Ok(entries);
    }
    let (values_per_word, mask) = bitpack_params(bit_width);
    if (entries - 1) / values_per_word >= sub_segment.len() {
        return Err(PbixModelError::invalid("vertipaq_bitpack_truncated"));
    }
    if mask.checked_add(min_data_id).is_none() {
        for index in 0..entries {
            let word = sub_segment[index / values_per_word];
            let raw = (word >> ((index % values_per_word) as u32 * bit_width)) & mask;
            raw.checked_add(min_data_id)
                .ok_or_else(|| PbixModelError::invalid("vertipaq_id_overflow"))?;
        }
    }
    Ok(entries)
}

fn push_bitpacked(
    sub_segment: &[u64],
    start: usize,
    count: usize,
    bit_width: u32,
    min_data_id: u64,
    null_id: Option<u64>,
    out: &mut Vec<Option<u64>>,
) -> PbixResult<()> {
    if sub_segment.len() == 1 && sub_segment[0] == 0 {
        out.resize(
            out.len() + count,
            (null_id != Some(min_data_id)).then_some(min_data_id),
        );
        return Ok(());
    }
    let (values_per_word, mask) = bitpack_params(bit_width);
    let mut word_idx = start / values_per_word;
    let mut slot = start % values_per_word;
    for _ in 0..count {
        let raw = (sub_segment[word_idx] >> ((slot as u32) * bit_width)) & mask;
        let id = raw
            .checked_add(min_data_id)
            .ok_or_else(|| PbixModelError::invalid("vertipaq_id_overflow"))?;
        out.push((null_id != Some(id)).then_some(id));
        slot += 1;
        if slot == values_per_word {
            slot = 0;
            word_idx += 1;
        }
    }
    Ok(())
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
    pub(crate) _memory: MemoryReservation,
}

fn blank_plan(meta: SegmentMeta) -> PbixResult<DecodedSegmentPlan> {
    if meta.records > 0 && meta.min_data_id != XM_DATA_ID_NULL {
        return Err(PbixModelError::unsupported(
            "column_values_without_encoding",
        ));
    }
    let real_len =
        usize::try_from(meta.records).map_err(|_| PbixModelError::budget("MemoryError"))?;
    Ok(DecodedSegmentPlan {
        segment: None,
        meta,
        per_entry: Vec::new(),
        real_len,
        null_id: None,
    })
}

impl ColumnDecoder {
    pub fn build(
        data_model: &AbfDataModel,
        schema: &ColumnSchemaEntry,
        scaled: Option<ScaledOffset>,
        budget: &DecodeBudget,
    ) -> PbixResult<Self> {
        let mut memory = budget.reserve_memory(0)?;
        let mode = if let Some(dict_file) = schema.dictionary.as_deref() {
            let dict_bytes = data_model.get_slice(dict_file, budget)?;
            let (values, held) = parse_dictionary(&dict_bytes, budget)?.into_parts();
            memory.merge(held);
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
            memory.grow(
                seg_metas.len() * (size_of::<SegmentMeta>() + size_of::<DecodedSegmentPlan>()),
                budget,
            )?;
            if matches!(mode, ColumnDecodeMode::None) {
                for seg_meta in seg_metas {
                    segments.push(blank_plan(seg_meta)?);
                }
                continue;
            }
            let idf_bytes = data_model.get_slice(idf_name, budget)?;
            let (parsed_idf, held) = parse_idf(&idf_bytes, budget)?.into_parts();
            memory.merge(held);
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
                memory.grow(seg_data.primary.len() * size_of::<usize>(), budget)?;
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
            _memory: memory,
        })
    }

    pub fn segment_lengths(&self) -> Vec<usize> {
        self.segments.iter().map(|s| s.real_len).collect()
    }

    pub fn open_segment_ids(&self, seg_idx: usize) -> PbixResult<SegmentIdCursor<'_>> {
        let plan = self
            .segments
            .get(seg_idx)
            .ok_or_else(|| PbixModelError::invalid("vertipaq_segment_index"))?;
        if matches!(self.mode, ColumnDecodeMode::None) {
            return Ok(SegmentIdCursor {
                plan,
                segment: None,
                run_index: 0,
                run_used: 0,
                packed_offset: 0,
                in_packed: false,
                remaining: plan.real_len,
            });
        }
        let seg = plan
            .segment
            .as_ref()
            .ok_or_else(|| PbixModelError::invalid("vertipaq_segment_missing"))?;
        let entries = usize::try_from(plan.meta.count_bit_packed)
            .map_err(|_| PbixModelError::budget("MemoryError"))?;
        let packed_len = validate_bitpacked(
            &seg.sub_segment,
            entries,
            plan.meta.bit_width,
            plan.meta.min_data_id,
        )?;
        let mut bp_offset = 0usize;
        let mut total_rows = 0usize;
        for (entry, &count) in seg.primary.iter().zip(plan.per_entry.iter()) {
            if count == 0 {
                continue;
            }
            total_rows = total_rows
                .checked_add(count)
                .ok_or_else(|| PbixModelError::invalid("row_count_mismatch"))?;
            if u64::from(entry.data_value).saturating_add(bp_offset as u64) == 0xffff_ffff {
                bp_offset = bp_offset
                    .checked_add(count)
                    .filter(|&e| e <= packed_len)
                    .ok_or_else(|| PbixModelError::invalid("vertipaq_bitpack_overrun"))?;
            }
        }
        if total_rows != plan.real_len {
            return Err(PbixModelError::invalid("row_count_mismatch"));
        }
        Ok(SegmentIdCursor {
            plan,
            segment: Some(seg),
            run_index: 0,
            run_used: 0,
            packed_offset: 0,
            in_packed: false,
            remaining: plan.real_len,
        })
    }
}

#[derive(Clone, Copy)]
pub struct SegmentIdCursor<'a> {
    plan: &'a DecodedSegmentPlan,
    segment: Option<&'a IdfSegment>,
    run_index: usize,
    run_used: usize,
    packed_offset: usize,
    in_packed: bool,
    remaining: usize,
}

impl SegmentIdCursor<'_> {
    pub fn next_window(
        &mut self,
        limit: usize,
        budget: &DecodeBudget,
    ) -> PbixResult<Reserved<Vec<Option<u64>>>> {
        let take = limit.min(self.remaining);
        let memory = budget.reserve_memory(take.saturating_mul(size_of::<Option<u64>>()))?;
        let Some(seg) = self.segment else {
            self.remaining -= take;
            return Ok(memory.hold(vec![None; take]));
        };
        let mut out = Vec::with_capacity(take);
        while out.len() < take {
            let count = self.plan.per_entry[self.run_index];
            if self.run_used >= count {
                self.run_index += 1;
                self.run_used = 0;
                continue;
            }
            let entry = seg.primary[self.run_index];
            if self.run_used == 0 {
                self.in_packed = u64::from(entry.data_value)
                    .saturating_add(self.packed_offset as u64)
                    == 0xffff_ffff;
            }
            let step = (count - self.run_used).min(take - out.len());
            if self.in_packed {
                push_bitpacked(
                    &seg.sub_segment,
                    self.packed_offset,
                    step,
                    self.plan.meta.bit_width,
                    self.plan.meta.min_data_id,
                    self.plan.null_id,
                    &mut out,
                )?;
                self.packed_offset += step;
            } else {
                let val = u64::from(entry.data_value);
                let item = (self.plan.null_id != Some(val)).then_some(val);
                out.resize(out.len() + step, item);
            }
            self.run_used += step;
            if self.run_used == count {
                self.run_index += 1;
                self.run_used = 0;
            }
        }
        self.remaining -= take;
        Ok(memory.hold(out))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::{HydrationLimits, PbixRejectionCode};

    #[test]
    fn open_segment_ids_validates_bitpack_and_runs_up_front() {
        let budget = DecodeBudget::new(&HydrationLimits::default()).expect("budget");
        let check = |plan: DecodedSegmentPlan, expected: &str| {
            let decoder = ColumnDecoder {
                column_name: "A".to_owned(),
                data_type: 6,
                mode: ColumnDecodeMode::Hidx {
                    base_id: 0.0,
                    magnitude: 1.0,
                    scaled: None,
                },
                segments: vec![plan],
                _memory: budget.reserve_memory(0).expect("mem"),
            };
            let err = decoder.open_segment_ids(0).err().expect("must fail");
            assert_eq!(err.code, PbixRejectionCode::Invalid);
            assert_eq!(err.detail.as_deref(), Some(expected));
        };
        let make_plan = |primary: Vec<RleEntry>,
                         sub_segment: Vec<u64>,
                         per_entry: Vec<usize>,
                         real_len: usize,
                         count_bit_packed: u64,
                         bit_width: u32,
                         min_data_id: u64| DecodedSegmentPlan {
            segment: Some(IdfSegment {
                primary,
                sub_segment,
            }),
            meta: SegmentMeta {
                min_data_id,
                has_nulls: false,
                count_bit_packed,
                bit_width,
                records: real_len as u64,
            },
            per_entry,
            real_len,
            null_id: None,
        };
        check(
            make_plan(
                vec![RleEntry {
                    data_value: u32::MAX,
                    repeat_value: 2,
                }],
                vec![],
                vec![2],
                2,
                2,
                4,
                3,
            ),
            "vertipaq_bitpack_empty",
        );
        check(
            make_plan(
                vec![RleEntry {
                    data_value: u32::MAX,
                    repeat_value: 17,
                }],
                vec![1],
                vec![17],
                17,
                17,
                4,
                3,
            ),
            "vertipaq_bitpack_truncated",
        );
        check(
            make_plan(
                vec![RleEntry {
                    data_value: u32::MAX,
                    repeat_value: 5,
                }],
                vec![1],
                vec![5],
                5,
                4,
                4,
                3,
            ),
            "vertipaq_bitpack_overrun",
        );
        check(
            make_plan(
                vec![RleEntry {
                    data_value: u32::MAX,
                    repeat_value: 1,
                }],
                vec![1],
                vec![1],
                1,
                1,
                4,
                u64::MAX,
            ),
            "vertipaq_id_overflow",
        );
        check(
            make_plan(
                vec![RleEntry {
                    data_value: 3,
                    repeat_value: 2,
                }],
                vec![],
                vec![2],
                3,
                0,
                0,
                3,
            ),
            "row_count_mismatch",
        );
    }
}
