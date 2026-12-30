use std::char::DecodeUtf16Error;

use crate::error::{DecodeBudget, PbixModelError, PbixResult, Reserved};

const ENCODE_ARRAY_BYTES: usize = 128;
const SYMBOL_COUNT: usize = 256;
const MAX_CODE_LEN: u8 = 15;

pub fn decompress_encode_array(encode_array: &[u8]) -> PbixResult<[u8; SYMBOL_COUNT]> {
    if encode_array.len() != ENCODE_ARRAY_BYTES {
        return Err(PbixModelError::invalid("huffman_encode_array_len"));
    }
    let mut lengths = [0u8; SYMBOL_COUNT];
    for (idx, &byte) in encode_array.iter().enumerate() {
        let low = byte & 0x0f;
        let high = byte >> 4;
        lengths[idx * 2] = low;
        lengths[idx * 2 + 1] = high;
    }
    Ok(lengths)
}

pub fn swap_bytes(input: &[u8]) -> Vec<u8> {
    let mut out = input.to_vec();
    let pairs = out.len() & !1;
    let mut i = 0usize;
    while i < pairs {
        out.swap(i, i + 1);
        i += 2;
    }
    out
}

pub struct HuffmanTable {
    entries: Vec<u16>,
    max_len: u8,
}

impl HuffmanTable {
    pub fn build(encode_array: &[u8]) -> PbixResult<Self> {
        let lengths = decompress_encode_array(encode_array)?;
        let max_len = lengths.iter().copied().max().unwrap_or(0);
        if max_len == 0 {
            return Ok(Self {
                entries: Vec::new(),
                max_len: 0,
            });
        }
        if max_len > MAX_CODE_LEN {
            return Err(PbixModelError::invalid("huffman_code_len"));
        }
        let table_size = 1usize << max_len;
        let mut symbols: Vec<(u8, u8)> = Vec::new();
        for (sym, &len) in lengths.iter().enumerate() {
            if len > 0 {
                symbols.push((len, sym as u8));
            }
        }
        symbols.sort_unstable();

        let mut entries = vec![0u16; table_size];
        let mut code = 0usize;
        let mut prev_len = 0u8;
        for (len, sym) in symbols {
            if len > prev_len {
                code <<= len - prev_len;
                prev_len = len;
            }
            let shift = max_len - len;
            let start = code
                .checked_shl(u32::from(shift))
                .ok_or_else(|| PbixModelError::invalid("huffman_overflow"))?;
            let span = 1usize << shift;
            let end = start
                .checked_add(span)
                .filter(|&e| e <= table_size)
                .ok_or_else(|| PbixModelError::invalid("huffman_oversubscribed"))?;
            let entry = (u16::from(sym) << 8) | u16::from(len);
            entries[start..end].fill(entry);
            code = code
                .checked_add(1)
                .ok_or_else(|| PbixModelError::invalid("huffman_overflow"))?;
        }
        Ok(Self { entries, max_len })
    }

    pub fn max_len(&self) -> u8 {
        self.max_len
    }

    pub fn entries(&self) -> &[u16] {
        &self.entries
    }
}

fn read_bits_msb(bytes: &[u8], bit_pos: u64, count: u8) -> u16 {
    let mut value = 0u16;
    for i in 0..count {
        let abs_bit = bit_pos + u64::from(i);
        let byte_idx = (abs_bit >> 3) as usize;
        let bit_idx = 7 - (abs_bit & 7);
        let bit = bytes
            .get(byte_idx)
            .map_or(0u16, |&b| u16::from((b >> bit_idx) & 1));
        value = (value << 1) | bit;
    }
    value
}

pub(crate) fn utf16_chars(
    pairs: &[[u8; 2]],
) -> impl Iterator<Item = Result<char, DecodeUtf16Error>> + Clone {
    char::decode_utf16(pairs.iter().map(|pair| u16::from_le_bytes(*pair)))
}

pub(crate) fn push_text(
    texts: &mut Reserved<Vec<String>>,
    chars: impl Iterator<Item = char> + Clone,
    budget: &DecodeBudget,
) -> PbixResult<()> {
    let len: usize = chars.clone().map(char::len_utf8).sum();
    texts.grow(len, budget)?;
    let mut text = String::with_capacity(len);
    text.extend(chars);
    texts.push(text);
    Ok(())
}

pub fn decode_page_raw(
    bitstream: &[u8],
    encode_array: &[u8],
    offsets: &[u32],
    store_total_bits: u32,
    swap: bool,
    single_charset: Option<u8>,
    budget: &DecodeBudget,
) -> PbixResult<Reserved<Vec<Vec<u8>>>> {
    budget.check_deadline()?;
    let mut memory = budget.reserve_memory(offsets.len().saturating_mul(size_of::<Vec<u8>>()))?;
    if offsets.is_empty() {
        return Ok(memory.hold(Vec::new()));
    }
    let total_bits = u64::from(store_total_bits);
    let max_stream_bits = (bitstream.len() as u64)
        .checked_mul(8)
        .ok_or_else(|| PbixModelError::invalid("huffman_bitstream_overflow"))?;
    if total_bits > max_stream_bits {
        return Err(PbixModelError::invalid("huffman_bitstream_truncated"));
    }
    let table = HuffmanTable::build(encode_array)?;
    let _stream_res = if swap {
        Some(budget.reserve_memory(bitstream.len())?)
    } else {
        None
    };
    let swapped;
    let data = if swap {
        swapped = swap_bytes(bitstream);
        swapped.as_slice()
    } else {
        bitstream
    };

    let max_len = table.max_len();
    let mut results = Vec::with_capacity(offsets.len());

    for (idx, &start_u32) in offsets.iter().enumerate() {
        if idx & 0x3ff == 0 {
            budget.check_deadline()?;
        }
        let start = u64::from(start_u32);
        let end = match offsets.get(idx + 1) {
            Some(&next) => u64::from(next),
            None => total_bits,
        };
        if start > end || end > total_bits {
            return Err(PbixModelError::invalid("huffman_offset_out_of_range"));
        }
        if start == end {
            results.push(Vec::new());
            continue;
        }
        if max_len == 0 {
            return Err(PbixModelError::invalid("huffman_empty_table"));
        }
        let bit_span = end - start;
        let max_syms =
            usize::try_from(bit_span).map_err(|_| PbixModelError::budget("MemoryError"))?;
        let first_step = max_syms.saturating_mul(2).min(64);
        let mut decoded: Vec<u8> = Vec::new();
        let mut pos = start;
        while pos < end {
            let idx_bits = read_bits_msb(data, pos, max_len) as usize;
            let entry = table
                .entries()
                .get(idx_bits)
                .copied()
                .ok_or_else(|| PbixModelError::invalid("huffman_bad_symbol"))?;
            let code_len = (entry & 0x00ff) as u8;
            let sym = (entry >> 8) as u8;
            if code_len == 0 {
                return Err(PbixModelError::invalid("huffman_invalid_code"));
            }
            let next_pos = pos
                .checked_add(u64::from(code_len))
                .filter(|&p| p <= end)
                .ok_or_else(|| PbixModelError::invalid("huffman_code_overrun"))?;
            pos = next_pos;
            if decoded.capacity() - decoded.len() < 2 {
                let step = decoded.capacity().max(first_step);
                memory.grow(step, budget)?;
                decoded.reserve_exact(step);
            }
            if let Some(charset_byte) = single_charset {
                decoded.push(sym);
                decoded.push(charset_byte);
            } else {
                decoded.push(sym);
            }
        }
        results.push(decoded);
    }
    Ok(memory.hold(results))
}

pub(crate) fn decode_page_strings(
    bitstream: &[u8],
    encode_array: &[u8],
    offsets: &[u32],
    store_total_bits: u32,
    charset: Option<u8>,
    texts: &mut Reserved<Vec<String>>,
    budget: &DecodeBudget,
) -> PbixResult<()> {
    let raw_items = decode_page_raw(
        bitstream,
        encode_array,
        offsets,
        store_total_bits,
        true,
        charset.filter(|&high| high != 0),
        budget,
    )?;
    for raw in raw_items.iter() {
        if charset == Some(0) {
            push_text(texts, raw.iter().copied().map(char::from), budget)?;
            continue;
        }
        let (pairs, rest) = raw.as_chunks::<2>();
        if !rest.is_empty() {
            return Err(PbixModelError::invalid("huffman_utf16_len"));
        }
        if utf16_chars(pairs).any(|unit| unit.is_err()) {
            return Err(PbixModelError::invalid("huffman_utf16_decode"));
        }
        push_text(texts, utf16_chars(pairs).filter_map(Result::ok), budget)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::HydrationLimits;

    #[test]
    fn a_general_page_with_broken_text_is_refused() {
        let budget = DecodeBudget::new(&HydrationLimits::default()).expect("budget");
        let mut lengths = [0_u8; ENCODE_ARRAY_BYTES];
        lengths[b'A' as usize / 2] = 0x10;
        lengths[0] = 0x02;
        lengths[0xd8 / 2] = 0x02;
        let decode = |bits: u8, count: u32| {
            let mut texts = budget.reserve_memory(0).expect("memory").hold(Vec::new());
            decode_page_strings(&[0, bits], &lengths, &[0], count, None, &mut texts, &budget)
                .map(|()| texts.to_vec())
                .map_err(|error| error.detail)
        };
        assert_eq!(decode(0b0100_0000, 3).expect("text"), ["A"]);
        assert_eq!(
            decode(0b0000_0000, 1).unwrap_err().as_deref(),
            Some("huffman_utf16_len")
        );
        assert_eq!(
            decode(0b1011_0000, 4).unwrap_err().as_deref(),
            Some("huffman_utf16_decode")
        );
    }
}
