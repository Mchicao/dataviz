use dataviz_pycompat::{
    casefold, is_digit, is_space, py_isalnum, py_isalpha, py_islower, py_isnumeric, py_isupper,
    py_lower, py_upper, split_whitespace, strip,
};

fn for_each_unicode_record(mut visit: impl FnMut(&[u8])) {
    let mut row = Vec::with_capacity(64);
    for c in (0..=0x10ffff).filter_map(char::from_u32) {
        let mut buffer = [0; 4];
        let text = c.encode_utf8(&mut buffer);
        row.clear();
        row.push(
            [
                py_islower(text),
                py_isupper(text),
                py_isalpha(c),
                py_isalnum(c),
                py_isnumeric(c),
                is_space(c),
                is_digit(c),
            ]
            .iter()
            .enumerate()
            .fold(0, |bits, (index, &flag)| bits | (u8::from(flag) << index)),
        );
        for item in [
            py_upper(text).as_str(),
            py_lower(text).as_str(),
            casefold(text).as_str(),
            strip(text),
            py_lower(&format!("{c}Σ")).as_str(),
            py_lower(&format!("A{c}Σ")).as_str(),
            py_lower(&format!("AΣ{c}")).as_str(),
            py_lower(&format!("AΣ{c}A")).as_str(),
        ] {
            row.push(u8::try_from(item.len()).unwrap());
            row.extend_from_slice(item.as_bytes());
        }
        visit(&row);
    }
}

#[test]
fn matches_cpython_unicode_16_for_every_scalar() {
    let mut digest = 0xcbf29ce484222325u64;
    let mut count = 0;
    for_each_unicode_record(|row| {
        for &byte in row {
            digest = (digest ^ u64::from(byte)).wrapping_mul(0x100000001b3);
        }
        count += 1;
    });
    assert_eq!(count, 1_112_064);
    assert_eq!(
        format!("{digest:016x}"),
        include_str!("unicode_expected.txt").trim_end()
    );
    assert!(py_islower("ʕ中2"));
    assert!(py_isupper("Σ中2"));
    assert!(!py_islower("aǅ"));
    assert!(!py_isupper("Aǅ"));
    assert!(!py_islower(""));
    assert!(!py_isupper("中2"));
    assert_eq!(
        split_whitespace("\x1ca\x1db\x1ec\x1f").collect::<Vec<_>>(),
        ["a", "b", "c"]
    );
}
