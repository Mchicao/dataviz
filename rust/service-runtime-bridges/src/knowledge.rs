use std::collections::HashSet;

pub(crate) type Document = (String, String, Vec<String>, String);

pub(crate) fn python_space(character: char) -> bool {
    character.is_whitespace() || matches!(character, '\u{1c}'..='\u{1f}')
}

pub(crate) fn terms(folded: &str, length: usize) -> Option<Vec<&str>> {
    if length > 500 {
        return None;
    }
    let mut seen = HashSet::new();
    let terms: Vec<_> = folded
        .split(python_space)
        .filter(|term| !term.is_empty() && seen.insert(*term))
        .collect();
    (!terms.is_empty()).then_some(terms)
}

pub(crate) fn page(principal: &str, terms: &[String], rows: &[Document]) -> Vec<usize> {
    let mut matching: Vec<_> = rows
        .iter()
        .enumerate()
        .filter(|(_, (_, _, readers, text))| {
            readers.iter().any(|reader| reader == principal)
                && terms.iter().all(|term| text.contains(term))
        })
        .map(|(index, _)| index)
        .collect();
    matching.sort_by_key(|&index| (&rows[index].0, &rows[index].1));
    matching
}
