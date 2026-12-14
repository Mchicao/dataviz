use crate::args::{Failure, Outcome, exact_keys, field, list};
use crate::py;
use serde_json::{Map, Value, json};

struct Suggestion {
    calc_name: String,
    logic_type: &'static str,
    complexity: u64,
    description: String,
}

fn is_word(c: char) -> bool {
    c == '_' || py::is_alnum(c)
}

fn boundary(chars: &[char], index: usize) -> bool {
    let before = index > 0 && is_word(chars[index - 1]);
    let after = index < chars.len() && is_word(chars[index]);
    before != after
}

fn literal(chars: &[char], index: usize, word: &str) -> Option<usize> {
    let mut position = index;
    for expected in word.chars() {
        if chars.get(position) != Some(&expected) {
            return None;
        }
        position += 1;
    }
    Some(position)
}

fn branch_match(chars: &[char], index: usize, words: &[&str]) -> Option<usize> {
    if !boundary(chars, index) {
        return None;
    }
    for word in words {
        if let Some(end) = literal(chars, index, word)
            && boundary(chars, end)
        {
            return Some(end);
        }
    }
    let mut position = literal(chars, index, "IIF")?;
    while chars.get(position).is_some_and(|c| py::is_space(*c)) {
        position += 1;
    }
    (chars.get(position) == Some(&'(')).then_some(position + 1)
}

fn has_conditional(chars: &[char]) -> bool {
    (0..chars.len()).any(|index| branch_match(chars, index, &["IF"]).is_some())
}

fn count_branches(chars: &[char]) -> u64 {
    let mut count = 0u64;
    let mut index = 0usize;
    while index < chars.len() {
        match branch_match(chars, index, &["IF", "ELSEIF"]) {
            Some(end) => {
                count += 1;
                index = end;
            }
            None => index += 1,
        }
    }
    count
}

fn reaches(count: u64, threshold: &Value) -> Result<bool, Failure> {
    match threshold {
        Value::Bool(flag) => Ok(count >= u64::from(*flag)),
        Value::Number(number) => {
            if let Some(integer) = number.as_i64() {
                Ok(i128::from(count) >= i128::from(integer))
            } else if let Some(unsigned) = number.as_u64() {
                Ok(count >= unsigned)
            } else {
                Ok(count as f64 >= number.as_f64().unwrap_or(f64::NAN))
            }
        }
        _ => Err(Failure::Reject("bad_threshold")),
    }
}

pub fn analyze(args: &Map<String, Value>) -> Outcome {
    exact_keys(args, &["calculations", "threshold"])?;
    let threshold = field(args, "threshold")?;
    let mut suggestions = Vec::new();
    for calculation in list(args, "calculations")? {
        let caption = calculation
            .get("caption")
            .and_then(Value::as_str)
            .ok_or("bad_calculation")?;
        let formula = calculation
            .get("formula")
            .and_then(Value::as_str)
            .ok_or("bad_calculation")?;
        let formula = dataviz_pycompat::py_upper(formula);
        if formula.contains("CASE") {
            let when_count = formula.matches("WHEN").count() as u64;
            if reaches(when_count, threshold)? {
                suggestions.push(Suggestion {
                    calc_name: caption.to_owned(),
                    logic_type: "CASE",
                    complexity: when_count,
                    description: format!(
                        "El cálculo contiene {when_count} condiciones WHEN. Se recomienda crear una tabla de equivalencias en la BD."
                    ),
                });
                continue;
            }
        }
        let chars: Vec<char> = formula.chars().collect();
        if !has_conditional(&chars) {
            continue;
        }
        let branch_count = count_branches(&chars);
        if reaches(branch_count, threshold)? {
            suggestions.push(Suggestion {
                calc_name: caption.to_owned(),
                logic_type: "IF/ELSEIF",
                complexity: branch_count,
                description: format!(
                    "El cálculo contiene {branch_count} bloques lógicos. Considera mover esta lógica a una tabla dimensional."
                ),
            });
        }
    }
    suggestions.sort_by_key(|item| std::cmp::Reverse(item.complexity));
    Ok(Value::Array(
        suggestions
            .into_iter()
            .map(|item| {
                json!({
                    "calc_name": item.calc_name,
                    "logic_type": item.logic_type,
                    "complexity": item.complexity,
                    "description": item.description,
                })
            })
            .collect(),
    ))
}
