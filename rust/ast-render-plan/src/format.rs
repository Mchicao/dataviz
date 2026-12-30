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

fn section(text: &str, percent: bool) -> Option<String> {
    if ["e+", "e-", "E+", "E-"]
        .iter()
        .any(|token| text.contains(token))
    {
        return None;
    }
    let chars: Vec<char> = text.chars().collect();
    let run = |start: usize, known: &[char]| {
        let digits = chars[start..]
            .iter()
            .take_while(|item| known.contains(item));
        digits.collect::<String>()
    };
    let (start, head) = literals(&chars, 0)?;
    if !matches!(chars.get(start), Some('#' | '0')) {
        return None;
    }
    let mut number = run(start, &['#', '0', ',']);
    let mut index = start + number.len();
    if chars.get(index) == Some(&'.') {
        let fraction = run(index + 1, &['#', '0']);
        if fraction.is_empty() {
            return None;
        }
        index += 1 + fraction.len();
        let commas = run(index, &[',']);
        index += commas.len();
        let scale = number.split_off(number.trim_end_matches(',').len());
        number.extend([".", &fraction, &scale, &commas]);
    }
    if let Some(unit) = chars.get(index).filter(|item| "KMB".contains(**item)) {
        number.extend(['"', *unit, '"']);
        index += 1;
    }
    let (end, tail) = literals(&chars, index)?;
    let is_valid = end == chars.len() && (head + tail > 0) == percent;
    is_valid.then(|| {
        let before: String = chars[..start].iter().collect();
        let after: String = chars[index..].iter().collect();
        format!("{before}{number}{after}")
    })
}

pub fn tableau(raw: &str) -> Option<String> {
    let mut chars = raw.chars();
    let percent = match chars.next()? {
        'n' | 'c' => false,
        'p' => true,
        _ => return None,
    };
    let sections: Vec<String> = chars
        .as_str()
        .split(';')
        .map(|text| section(text, percent))
        .collect::<Option<_>>()?;
    (sections.len() <= 3).then(|| sections.join(";"))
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
            (
                "c\"$\"#,##0,K;(\"$\"#,##0,K)",
                "\"$\"#,##0,\"K\";(\"$\"#,##0,\"K\")",
            ),
            ("c\"$\"#,##0,,.00M", "\"$\"#,##0.00,,\"M\""),
            ("n#,##0,,,B", "#,##0,,,\"B\""),
            ("n#,##0,.0", "#,##0.0,"),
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
            "n0KM",
            "nK0",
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
