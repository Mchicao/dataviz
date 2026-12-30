use crate::error::{DecodeBudget, PbixModelError, PbixResult, Reserved};

const MAX_LENGTH_EXTENSION_16: usize = 277;

pub fn decompress(
    input: &[u8],
    expected_len: usize,
    budget: &DecodeBudget,
) -> PbixResult<Reserved<Vec<u8>>> {
    budget.check_deadline()?;
    let memory = budget.reserve_memory(expected_len)?;
    let mut out = Vec::with_capacity(expected_len);
    let mut in_pos = 0usize;
    let mut flags = 0u32;
    let mut flag_bits = 0u32;
    let mut shared_nibble: Option<u8> = None;

    while out.len() < expected_len {
        if out.len() & 0xffff == 0 {
            budget.check_deadline()?;
        }
        if flag_bits == 0 {
            let end = in_pos
                .checked_add(4)
                .filter(|&e| e <= input.len())
                .ok_or_else(|| PbixModelError::invalid("xpress8_truncated"))?;
            flags = u32::from_le_bytes([
                input[in_pos],
                input[in_pos + 1],
                input[in_pos + 2],
                input[in_pos + 3],
            ]);
            in_pos = end;
            flag_bits = 32;
        }
        let is_match = (flags & 0x8000_0000) != 0;
        flags <<= 1;
        flag_bits -= 1;

        if !is_match {
            let byte = *input
                .get(in_pos)
                .ok_or_else(|| PbixModelError::invalid("xpress8_truncated"))?;
            in_pos += 1;
            out.push(byte);
            continue;
        }

        let token_end = in_pos
            .checked_add(2)
            .filter(|&e| e <= input.len())
            .ok_or_else(|| PbixModelError::invalid("xpress8_truncated"))?;
        let token = u16::from_le_bytes([input[in_pos], input[in_pos + 1]]);
        in_pos = token_end;

        let offset = ((token >> 3) as usize) + 1;
        let mut length = (token & 0x07) as usize;
        if length == 7 {
            let nibble = match shared_nibble.take() {
                Some(n) => n,
                None => {
                    let b = *input
                        .get(in_pos)
                        .ok_or_else(|| PbixModelError::invalid("xpress8_truncated"))?;
                    in_pos += 1;
                    shared_nibble = Some(b >> 4);
                    b & 0x0f
                }
            };
            length = length
                .checked_add(nibble as usize)
                .ok_or_else(|| PbixModelError::invalid("xpress8_overflow"))?;
            if nibble == 15 {
                let extra = *input
                    .get(in_pos)
                    .ok_or_else(|| PbixModelError::invalid("xpress8_truncated"))?;
                in_pos += 1;
                if extra == 255 {
                    let ext_end = in_pos
                        .checked_add(2)
                        .filter(|&e| e <= input.len())
                        .ok_or_else(|| PbixModelError::invalid("xpress8_truncated"))?;
                    let ext16 = u16::from_le_bytes([input[in_pos], input[in_pos + 1]]) as usize;
                    in_pos = ext_end;
                    if ext16 < MAX_LENGTH_EXTENSION_16 {
                        return Err(PbixModelError::invalid("xpress8_invalid_length"));
                    }
                    length = ext16;
                } else {
                    length = length
                        .checked_add(extra as usize)
                        .ok_or_else(|| PbixModelError::invalid("xpress8_overflow"))?;
                }
            }
        }
        let match_len = length
            .checked_add(3)
            .ok_or_else(|| PbixModelError::invalid("xpress8_overflow"))?;
        if offset > out.len() {
            return Err(PbixModelError::invalid("xpress8_invalid_offset"));
        }
        let new_len = out
            .len()
            .checked_add(match_len)
            .filter(|&l| l <= expected_len)
            .ok_or_else(|| PbixModelError::invalid("xpress8_output_overflow"))?;
        let copy_start = out.len() - offset;
        out.reserve(match_len);
        for i in 0..match_len {
            let b = out[copy_start + i];
            out.push(b);
        }
        debug_assert_eq!(out.len(), new_len);
    }

    Ok(memory.hold(out))
}

pub fn decompress_chunked(
    input: &[u8],
    expected_len: usize,
    budget: &DecodeBudget,
) -> PbixResult<Reserved<Vec<u8>>> {
    budget.check_deadline()?;
    let memory = budget.reserve_memory(expected_len)?;
    let mut out = Vec::with_capacity(expected_len);
    let mut pos = 0usize;

    while pos.checked_add(4).is_some_and(|e| e <= input.len()) {
        budget.check_deadline()?;
        let uncomp_len = u16::from_le_bytes([input[pos], input[pos + 1]]) as usize;
        let comp_len = u16::from_le_bytes([input[pos + 2], input[pos + 3]]) as usize;
        pos += 4;
        if uncomp_len == 0 {
            if comp_len == 0 {
                break;
            }
            return Err(PbixModelError::invalid("xpress8_invalid_chunk"));
        }
        let chunk_end = pos
            .checked_add(comp_len)
            .filter(|&e| e <= input.len())
            .ok_or_else(|| PbixModelError::invalid("xpress8_truncated"))?;
        let new_len = out
            .len()
            .checked_add(uncomp_len)
            .filter(|&l| l <= expected_len)
            .ok_or_else(|| PbixModelError::invalid("xpress8_size_mismatch"))?;
        let chunk = &input[pos..chunk_end];
        pos = chunk_end;

        if uncomp_len == comp_len {
            out.extend_from_slice(chunk);
        } else {
            let decoded = decompress(chunk, uncomp_len, budget)?;
            out.extend_from_slice(&decoded);
        }
        debug_assert_eq!(out.len(), new_len);
    }

    if out.len() != expected_len {
        return Err(PbixModelError::invalid("xpress8_size_mismatch"));
    }
    Ok(memory.hold(out))
}
