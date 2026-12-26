use std::collections::{BTreeMap, HashSet};

use dataviz_pycompat::{casefold, is_alnum, is_space, strip};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use unicode_normalization::{UnicodeNormalization, char::canonical_combining_class};

pub const PROTOCOL: &str = "dataviz.knowledge_rag.v1";
pub const MAX_REQUEST_BYTES: usize = 16 * 1024 * 1024;
const MAX_CHUNKS: usize = 128;
const MAX_CANDIDATES: usize = 512;
type Outcome<T> = Result<T, &'static str>;

fn digest(text: &str) -> String {
    hex::encode(Sha256::digest(text.as_bytes()))
}

fn tokens(text: &str) -> Vec<(String, usize)> {
    let mut result = Vec::new();
    let mut word = String::new();
    let mut start = 0;
    for (pos, ch) in text.chars().chain([' ']).enumerate() {
        let mut consume = |c: char| {
            if is_alnum(c) {
                if word.is_empty() {
                    start = pos;
                }
                word.push(c);
            } else if canonical_combining_class(c) == 0 && !word.is_empty() {
                let mut term = std::mem::take(&mut word);
                if term.len() > 384 {
                    term = format!("x{}", digest(&term));
                }
                result.push((term, start));
            }
        };
        if ch.is_ascii() {
            consume(ch.to_ascii_lowercase());
        } else {
            let decomposed: String = std::iter::once(ch).nfkd().collect();
            casefold(&decomposed).chars().for_each(consume);
        }
    }
    result
}

fn words(text: &str) -> Vec<String> {
    tokens(text).into_iter().map(|(term, _)| term).collect()
}

#[derive(Serialize)]
struct Query {
    terms: Vec<String>,
    phrases: Vec<Vec<String>>,
    identifier: String,
}

fn prepare_query(query: &str) -> Outcome<Query> {
    if query.chars().count() > 500 {
        return Err("query_budget");
    }
    let ordered = words(query);
    let mut terms = Vec::new();
    for word in &ordered {
        if !terms.contains(word) {
            terms.push(word.clone());
            if terms.len() > 20 {
                return Err("term_budget");
            }
        }
    }
    if terms.is_empty() {
        return Err("empty_query");
    }
    let mut phrases = Vec::new();
    if ordered.len() > 1 {
        phrases.push(ordered);
    }
    for quoted in query.split('"').skip(1).step_by(2) {
        let phrase = words(quoted);
        if phrase.len() > 1 && !phrases.contains(&phrase) {
            phrases.push(phrase);
        }
    }
    let identifier = format!("@{}", digest(&casefold(strip(query).trim_matches('"'))));
    Ok(Query {
        terms,
        phrases,
        identifier,
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    source_id: String,
    document_id: String,
    title: String,
    text: String,
}

#[derive(Serialize)]
struct Chunk {
    ordinal: usize,
    chunk_id: String,
    start_char: usize,
    end_char: usize,
    heading: String,
    body: String,
    content_checksum: String,
    token_count: usize,
    lexemes: Vec<String>,
}

fn boundary(chars: &[char], start: usize) -> usize {
    if chars.len() - start <= 1600 {
        return chars.len();
    }
    (start + 800..=start + 1600)
        .min_by_key(|&i| {
            let priority = match chars[i - 1] {
                '\n' if chars[i] == '#'
                    || chars[i - 2] == '\n'
                    || (chars[i - 2] == '\r' && chars[i - 3] == '\n') =>
                {
                    0
                }
                '\n' => 1,
                c if is_space(c) && c != '\r' => 2,
                _ => 3,
            };
            (priority, i.abs_diff(start + 1200))
        })
        .unwrap_or(start + 1200)
}

fn chunk_document(doc: &Document) -> Outcome<Vec<Chunk>> {
    let chars: Vec<_> = doc.text.chars().collect();
    if chars.len() > 100_000
        || doc.title.chars().count() > 1000
        || doc.source_id.chars().count() > 200
        || doc.document_id.chars().count() > 512
        || doc.source_id.is_empty()
        || doc.document_id.is_empty()
        || doc.title.is_empty()
        || doc.source_id.contains('\0')
        || doc.document_id.contains('\0')
    {
        return Err("document_budget");
    }
    let mut chunks = Vec::new();
    let mut start = 0;
    let mut heading = String::new();
    let title = words(&doc.title);
    loop {
        let ordinal = chunks.len();
        if ordinal >= MAX_CHUNKS {
            return Err("chunk_budget");
        }
        let end = boundary(&chars, start);
        let body: String = chars[start..end].iter().collect();
        for line in body.split('\n') {
            let line = strip(line);
            if line.starts_with('#') && line.trim_start_matches('#').starts_with(' ') {
                heading = strip(line.trim_start_matches('#'))
                    .chars()
                    .take(200)
                    .collect();
            }
        }
        let mut lexemes = title.clone();
        lexemes.extend(words(&heading));
        lexemes.extend(words(&body));
        let token_count = lexemes.len();
        if ordinal == 0 {
            lexemes.push(format!("@{}", digest(&casefold(&doc.document_id))));
        }
        lexemes.sort_unstable();
        lexemes.dedup();
        let content_checksum = digest(&body);
        let chunk_id = digest(&format!(
            "rag-v1\0{}\0{}\0{ordinal}\0{start}\0{content_checksum}",
            doc.source_id, doc.document_id
        ));
        chunks.push(Chunk {
            ordinal,
            chunk_id,
            start_char: start,
            end_char: end,
            heading: heading.clone(),
            body,
            content_checksum,
            token_count,
            lexemes,
        });
        if end == chars.len() {
            return Ok(chunks);
        }
        start = end;
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Candidate {
    source_id: String,
    document_id: String,
    ordinal: usize,
    chunk_id: String,
    start_char: usize,
    title: String,
    heading: String,
    body: String,
}

struct Features {
    counts: Vec<usize>,
    length: usize,
    boost: f64,
    focus: usize,
}

fn features(row: &Candidate, query: &Query, identifier: &str) -> Outcome<Features> {
    if row.body.chars().count() > 1600
        || row.title.chars().count() > 1000
        || row.heading.chars().count() > 200
        || row.ordinal >= MAX_CHUNKS
        || row.start_char > 100_000
        || row.start_char + row.body.chars().count() > 100_000
        || row.document_id.chars().count() > 512
        || row.source_id.chars().count() > 200
        || row.chunk_id.len() > 128
    {
        return Err("candidate_budget");
    }
    let title = words(&row.title);
    let heading = words(&row.heading);
    let body = tokens(&row.body);
    let mut boost = if casefold(&row.document_id) == identifier {
        5.0
    } else {
        0.0
    };
    let mut counts = Vec::new();
    for term in &query.terms {
        if title.contains(term) {
            boost += 2.0;
        }
        if heading.contains(term) {
            boost += 1.0;
        }
        counts.push(
            title
                .iter()
                .chain(&heading)
                .chain(body.iter().map(|(t, _)| t))
                .filter(|t| *t == term)
                .count(),
        );
    }
    let mut focus = None;
    for phrase in &query.phrases {
        let hit = body
            .windows(phrase.len())
            .find(|window| window.iter().map(|(t, _)| t).eq(phrase));
        if let Some(window) = hit {
            focus.get_or_insert(window[0].1);
        }
        if hit.is_some()
            || title.windows(phrase.len()).any(|w| w == phrase)
            || heading.windows(phrase.len()).any(|w| w == phrase)
        {
            boost += 3.0;
        }
    }
    let focus = focus
        .or_else(|| {
            body.iter()
                .find(|(t, _)| query.terms.contains(t))
                .map(|(_, pos)| *pos)
        })
        .unwrap_or(0);
    Ok(Features {
        counts,
        length: title.len() + heading.len() + body.len(),
        boost,
        focus,
    })
}

#[derive(Serialize)]
struct Hit {
    index: usize,
    score: f64,
    snippet: String,
    char_start: usize,
    char_end: usize,
}

fn rank_and_snippet(query: &str, candidates: &[Candidate], max_chars: usize) -> Outcome<Vec<Hit>> {
    if candidates.len() > MAX_CANDIDATES || !(1..=800).contains(&max_chars) {
        return Err("ranking_budget");
    }
    let prepared = prepare_query(query)?;
    let identifier = casefold(strip(query).trim_matches('"'));
    let rows = candidates
        .iter()
        .map(|row| features(row, &prepared, &identifier))
        .collect::<Outcome<Vec<_>>>()?;
    let n = rows.len() as f64;
    let average =
        (rows.iter().map(|r| r.length).sum::<usize>() as f64 / n.max(1.0)).max(f64::EPSILON);
    let idf: Vec<_> = (0..prepared.terms.len())
        .map(|i| {
            let df = rows.iter().filter(|r| r.counts[i] > 0).count() as f64;
            (1.0 + (n - df + 0.5) / (df + 0.5)).ln()
        })
        .collect();
    let mut hits = Vec::new();
    for (index, row) in rows.iter().enumerate() {
        let candidate = &candidates[index];
        let mut score = row.boost;
        let normalizer = 1.2 * (0.25 + 0.75 * row.length as f64 / average);
        for (&tf, weight) in row.counts.iter().zip(&idf) {
            score += weight * (tf as f64 * 2.2) / (tf as f64 + normalizer);
        }
        let length = candidate.body.chars().count();
        let start = row
            .focus
            .saturating_sub(max_chars / 3)
            .min(length.saturating_sub(max_chars));
        let char_start = candidate.start_char + start;
        hits.push(Hit {
            index,
            score: (score * 1e9).round() / 1e9,
            snippet: candidate.body.chars().skip(start).take(max_chars).collect(),
            char_start,
            char_end: candidate.start_char + (start + max_chars).min(length),
        });
    }
    let key = |i: usize| {
        let c = &candidates[i];
        (&c.source_id, &c.document_id, c.ordinal, &c.chunk_id)
    };
    hits.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| key(a.index).cmp(&key(b.index)))
    });
    Ok(hits)
}

pub fn fuse_rrf(lists: &[Vec<String>]) -> Vec<(String, f64)> {
    let mut scores = BTreeMap::new();
    for list in lists {
        let mut seen = HashSet::new();
        for (i, id) in list.iter().enumerate() {
            if seen.insert(id) {
                *scores.entry(id.clone()).or_insert(0.0_f64) += 1.0 / (61 + i) as f64;
            }
        }
    }
    let mut result: Vec<_> = scores.into_iter().collect();
    result.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    result
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    ChunkDocument {
        document: Document,
    },
    PrepareQuery {
        query: String,
    },
    RankAndSnippet {
        query: String,
        candidates: Vec<Candidate>,
        #[serde(default = "default_size")]
        max_chars: usize,
    },
}

fn default_size() -> usize {
    480
}

fn execute(input: &[u8]) -> Outcome<Value> {
    if input.len() > MAX_REQUEST_BYTES {
        return Err("request_budget");
    }
    let mut value = dataviz_json::parse(
        input,
        &dataviz_json::Limits {
            max_depth: 8,
            max_nodes: 20_000,
            max_string: 600_000,
            max_number_len: 12,
        },
    )?;
    if value.as_object_mut().and_then(|map| map.remove("protocol")) != Some(json!(PROTOCOL)) {
        return Err("protocol_mismatch");
    }
    let request: Request = serde_json::from_value(value).map_err(|_| "invalid_request")?;
    match request {
        Request::ChunkDocument { document } => Ok(json!({"chunks":chunk_document(&document)?})),
        Request::PrepareQuery { query } => Ok(json!(prepare_query(&query)?)),
        Request::RankAndSnippet {
            query,
            candidates,
            max_chars,
        } => Ok(json!({"hits":rank_and_snippet(&query,&candidates,max_chars)?})),
    }
}

pub fn run(input: &[u8]) -> Vec<u8> {
    let response = match execute(input) {
        Ok(result) => json!({"protocol":PROTOCOL,"status":"ok","result":result}),
        Err(reason) => json!({"protocol":PROTOCOL,"status":"rejected","reason":reason}),
    };
    dataviz_response::finish_response(PROTOCOL, &response, MAX_REQUEST_BYTES)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn document(text: String) -> Document {
        Document {
            source_id: "jira".into(),
            document_id: "OPS-1".into(),
            title: "Résumé".into(),
            text,
        }
    }

    fn candidate(id: &str, body: &str) -> Candidate {
        Candidate {
            source_id: "a".into(),
            document_id: id.into(),
            ordinal: 0,
            chunk_id: "c".into(),
            start_char: 35,
            title: String::new(),
            heading: String::new(),
            body: body.into(),
        }
    }

    #[test]
    fn original_scalar_spans_partition_document() {
        for text in [
            "# Status\r\n🦉 Cafe\u{301}\r\n\r\n".repeat(3000),
            "🚀".repeat(100_000),
            String::new(),
        ] {
            let doc = document(text);
            let chars: Vec<_> = doc.text.chars().collect();
            let chunks = chunk_document(&doc).unwrap();
            assert!((1..=128).contains(&chunks.len()));
            let mut end = 0;
            for (i, c) in chunks.iter().enumerate() {
                assert_eq!((c.ordinal, c.start_char), (i, end));
                assert!(c.end_char - end <= 1600);
                assert_eq!(c.body, chars[end..c.end_char].iter().collect::<String>());
                assert!(c.lexemes.contains(&"resume".to_string()));
                end = c.end_char;
            }
            assert_eq!(end, chars.len());
        }
    }

    #[test]
    fn bm25_oracle_and_focused_phrase() {
        let hits = rank_and_snippet(
            "cpu",
            &[candidate("z", "cpu cpu"), candidate("a", "cpu disk")],
            480,
        )
        .unwrap();
        let idf = (1.0_f64 + 0.5 / 2.5).ln();
        assert!((hits[0].score - idf * 4.4 / 3.2).abs() < 1e-9);
        assert!((hits[1].score - idf).abs() < 1e-9);
        assert_eq!(hits[0].index, 0);
        let body = format!("{} Café CPU ending", "🦉".repeat(700));
        let rows = [candidate("a", "cpu café"), candidate("b", &body)];
        let hits = rank_and_snippet("\"cafe cpu\"", &rows, 30).unwrap();
        assert_eq!(hits[0].index, 1);
        assert!(hits[0].snippet.contains("Café CPU"));
        assert_eq!(hits[0].char_end, 35 + body.chars().count());
        assert_eq!(hits[0].char_end - hits[0].char_start, 30);
    }

    #[test]
    fn ties_identifiers_and_fusion() {
        let rows = [
            candidate("b", "ops-1"),
            candidate("a", "ops-1"),
            candidate("OPS-1", "ops-1"),
        ];
        let hits = rank_and_snippet("ops-1", &rows, 480).unwrap();
        assert_eq!(hits.iter().map(|h| h.index).collect::<Vec<_>>(), [2, 1, 0]);
        let fused = fuse_rrf(&[vec!["a".into(), "b".into()], vec!["b".into(), "c".into()]]);
        assert_eq!(fused[0].0, "b");
        assert_eq!(fused[0].1, 1.0 / 61.0 + 1.0 / 62.0);
    }

    #[test]
    fn budgets_and_protocol() {
        assert!(prepare_query(&"a".repeat(501)).is_err());
        assert!(
            prepare_query(&(0..21).map(|i| i.to_string()).collect::<Vec<_>>().join(" ")).is_err()
        );
        assert!(chunk_document(&document("a".repeat(100_001))).is_err());
        assert!(rank_and_snippet("a", &[], 801).is_err());
        assert!(
            rank_and_snippet(
                "a",
                &(0..513).map(|_| candidate("a", "a")).collect::<Vec<_>>(),
                480
            )
            .is_err()
        );
        let raw = run(br#"{"protocol":"dataviz.knowledge_rag.v1","op":"prepare_query","query":"Stra\u00dfe STRASSE"}"#);
        let value: Value = serde_json::from_slice(&raw).unwrap();
        assert_eq!(value["result"]["terms"], json!(["strasse"]));
        assert!(execute(br#"{"protocol":"bad","op":"prepare_query","query":"x"}"#).is_err());
    }
}
