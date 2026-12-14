fn literals(chars: &[char], mut index: usize) -> Option<(usize, usize)> {
    let mut percents = 0;
    while let Some(&symbol) = chars.get(index) {
        if symbol == '"' {
            let end = index + 1 + chars[index + 1..].iter().position(|item| *item == '"')?;
            if chars[index + 1..end]
                .iter()
                .any(|item| matches!(item, '#' | '0' | '?'))
            {
                return None;
            }
            index = end + 1;
        } else if " $%()+-".contains(symbol) || !symbol.is_ascii() {
            percents += usize::from(symbol == '%');
            index += 1;
        } else {
            break;
        }
    }
    Some((index, percents))
}

fn section(text: &str, percent: bool) -> bool {
    if ["e+", "e-", "E+", "E-"]
        .iter()
        .any(|token| text.contains(token))
    {
        return false;
    }
    let chars: Vec<char> = text.chars().collect();
    let Some((mut index, head)) = literals(&chars, 0) else {
        return false;
    };
    if !matches!(chars.get(index), Some('#' | '0')) {
        return false;
    }
    while matches!(chars.get(index), Some('#' | '0' | ',')) {
        index += 1;
    }
    if chars.get(index) == Some(&'.') {
        index += 1;
        let start = index;
        while matches!(chars.get(index), Some('#' | '0')) {
            index += 1;
        }
        if index == start {
            return false;
        }
        while chars.get(index) == Some(&',') {
            index += 1;
        }
    }
    literals(&chars, index)
        .is_some_and(|(end, tail)| end == chars.len() && (head + tail > 0) == percent)
}

pub fn tableau(raw: &str) -> Option<String> {
    let mut chars = raw.chars();
    let percent = match chars.next()? {
        'n' | 'c' => false,
        'p' => true,
        _ => return None,
    };
    let body = chars.as_str();
    let sections: Vec<&str> = body.split(';').collect();
    (sections.len() <= 3 && sections.iter().all(|text| section(text, percent)))
        .then(|| body.to_owned())
}

#[cfg(test)]
mod tests {
    use super::tableau;

    #[test]
    fn translates_standard_numeric_currency_and_percent_formats() {
        for (raw, expected) in [
            ("c\"$\"#,##0", "\"$\"#,##0"),
            ("c\"$\"#,##0;(\"$\"#,##0)", "\"$\"#,##0;(\"$\"#,##0)"),
            ("c$#,##0.00", "$#,##0.00"),
            (
                "c\"€\"#,##0.00;-\"€\"#,##0.00;\"€\"0",
                "\"€\"#,##0.00;-\"€\"#,##0.00;\"€\"0",
            ),
            ("c€ #,##0", "€ #,##0"),
            ("p0%", "0%"),
            ("p0.0%", "0.0%"),
            ("p0.00%;-0.00%", "0.00%;-0.00%"),
            ("n#,##0", "#,##0"),
            ("n#,##0.00;-#,##0.00", "#,##0.00;-#,##0.00"),
            ("n0", "0"),
            ("n0.###", "0.###"),
            ("n#,##0.0,,\"M\"", "#,##0.0,,\"M\""),
            ("n#,##0,\"K\"", "#,##0,\"K\""),
        ] {
            assert_eq!(tableau(raw).as_deref(), Some(expected), "{raw}");
        }
    }

    #[test]
    fn rejects_dates_customs_standard_and_ambiguous_formats() {
        for raw in [
            "",
            "n",
            "c",
            "p",
            "*00000",
            "C1033%",
            "N",
            "$#,##0.00",
            "#,##0",
            "*yyyy-mm-dd",
            "*mmmm d, yyyy",
            "Ddddd",
            "n0.00E+00",
            "n0.0e-0",
            "n# ?/?",
            "n#,##0.",
            "n#,##0;;",
            "n0;0;0;@",
            "n\"#\"0",
            "n\"0\"0",
            "n\"a\"0\"",
            "n[Red]0",
            "n0_)",
            "n\\$0",
            "n*0",
            "n0 kg",
            "n0%",
            "c0%",
            "p0",
            "p0.0\"%\"",
            "p0%;-0",
            "n,##0",
            "n0.0.0",
        ] {
            assert_eq!(tableau(raw), None, "{raw}");
        }
    }
}
