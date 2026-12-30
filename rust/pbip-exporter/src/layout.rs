use dataviz_pbip_dax::tokens::{Kind, Token, tokenize};
use std::ops::Range;

const LONG_FORMULA: usize = 120;
const LINE: usize = 100;
const NARROW_LINE: usize = 40;
const SHORT_ARGUMENTS: usize = 40;
const INDENT: &str = "    ";

struct Layout<'a> {
    text: &'a str,
    tokens: &'a [Token],
    out: String,
}

fn step(token: &Token) -> isize {
    match token.name.as_str() {
        "(" | "{" if token.kind == Kind::Symbol => 1,
        ")" | "}" if token.kind == Kind::Symbol => -1,
        _ => 0,
    }
}

impl Layout<'_> {
    fn source(&self, range: &Range<usize>) -> &str {
        if range.is_empty() {
            return "";
        }
        &self.text[self.tokens[range.start].start..self.tokens[range.end - 1].end]
    }

    fn is_line(&self, range: &Range<usize>, indent: usize) -> bool {
        let width = LINE.saturating_sub(indent * INDENT.len()).max(NARROW_LINE);
        self.fits(range, width)
    }

    fn fits(&self, range: &Range<usize>, limit: usize) -> bool {
        self.source(range).chars().count() <= limit
    }

    fn line(&mut self, indent: usize) {
        self.out.push('\n');
        self.out.push_str(&INDENT.repeat(indent));
    }

    fn copy(&mut self, range: &Range<usize>) {
        let text = self.source(range).to_owned();
        self.out.push_str(&text);
    }

    fn outer(&self, range: &Range<usize>, is_wanted: impl Fn(usize, &Token) -> bool) -> Vec<usize> {
        let mut depth = 0;
        let mut found = Vec::new();
        for place in range.clone() {
            let token = &self.tokens[place];
            if depth == 0 && is_wanted(place, token) {
                found.push(place);
            }
            depth += step(token);
        }
        found
    }

    fn close(&self, open: usize, end: usize) -> usize {
        let mut depth = 0;
        for (offset, token) in self.tokens[open..end].iter().enumerate() {
            depth += step(token);
            if depth == 0 {
                return open + offset;
            }
        }
        end
    }

    fn bare(&self, range: Range<usize>, may_declare: bool) -> Range<usize> {
        let inner = range.start + 1..range.end - 1;
        let is_wrapped = range.len() > 2
            && self.tokens[range.start].is(Kind::Symbol, "(")
            && self.close(range.start, range.end) == inner.end
            && (may_declare || !self.tokens[inner.start].is(Kind::Word, "var"))
            && self
                .outer(&inner, |_, token| token.is(Kind::Symbol, ","))
                .is_empty();
        if is_wrapped { inner } else { range }
    }

    fn write_whole(&mut self, range: Range<usize>, indent: usize, may_declare: bool) {
        let range = if self.is_line(&range, indent) {
            range
        } else {
            self.bare(range, may_declare)
        };
        self.write(range, indent);
    }

    fn write(&mut self, range: Range<usize>, indent: usize) {
        if self.is_line(&range, indent) {
            return self.copy(&range);
        }
        if self.tokens[range.start].is(Kind::Word, "var") {
            return self.declarations(range, indent);
        }
        for operator in ["|", "&"] {
            let joined = |place: usize, token: &Token| {
                place > range.start
                    && token.is(Kind::Symbol, operator)
                    && self.tokens[place - 1].is(Kind::Symbol, operator)
                    && self.tokens[place - 1].end == token.start
            };
            let joins = self.outer(&range, joined);
            if !joins.is_empty() {
                return self.joined(range, &joins, indent);
            }
        }
        self.calls(range, indent);
    }

    fn declarations(&mut self, range: Range<usize>, indent: usize) {
        let words = self.outer(&range, |_, token| {
            token.is(Kind::Word, "var") || token.is(Kind::Word, "return")
        });
        let ends = words.iter().skip(1).copied().chain([range.end]);
        for (index, (start, end)) in words.iter().copied().zip(ends).enumerate() {
            if index > 0 {
                self.line(indent);
            }
            if self.tokens[start].is(Kind::Word, "return") {
                self.copy(&(start..start + 1));
                self.line(indent + 1);
                return self.write_whole(start + 1..range.end, indent + 1, true);
            }
            if self.is_line(&(start..end), indent) {
                self.copy(&(start..end));
            } else {
                self.copy(&(start..start + 3));
                self.line(indent + 1);
                self.write_whole(start + 3..end, indent + 1, false);
            }
        }
    }

    fn joined(&mut self, range: Range<usize>, joins: &[usize], indent: usize) {
        let mut start = range.start;
        for join in joins {
            self.write(start..join - 1, indent);
            self.line(indent);
            self.copy(&(join - 1..join + 1));
            self.out.push(' ');
            start = join + 1;
        }
        self.write(start..range.end, indent);
    }

    fn calls(&mut self, range: Range<usize>, indent: usize) {
        let mut from = self.tokens[range.start].start;
        let end = self.tokens[range.end - 1].end;
        let mut place = range.start;
        while place < range.end {
            if !self.tokens[place].is(Kind::Symbol, "(") {
                place += 1;
                continue;
            }
            let close = self.close(place, range.end);
            let inner = place + 1..close;
            if close < range.end && !self.fits(&inner, SHORT_ARGUMENTS) {
                self.out.push_str(&self.text[from..self.tokens[place].end]);
                let commas = self.outer(&inner, |_, token| token.is(Kind::Symbol, ","));
                let mut start = inner.start;
                for comma in commas.into_iter().chain([close]) {
                    self.line(indent + 1);
                    self.write_whole(start..comma, indent + 1, true);
                    if comma < close {
                        self.out.push(',');
                    }
                    start = comma + 1;
                }
                self.line(indent);
                from = self.tokens[close].start;
            }
            place = close + 1;
        }
        self.out.push_str(&self.text[from..end]);
    }
}

pub(crate) fn laid_out(dax: &str) -> String {
    if dax.chars().count() <= LONG_FORMULA {
        return dax.to_owned();
    }
    let Some(tokens) = tokenize(dax).filter(|tokens| !tokens.is_empty()) else {
        return dax.to_owned();
    };
    let mut layout = Layout {
        text: dax,
        tokens: &tokens,
        out: String::with_capacity(dax.len() * 2),
    };
    let whole = layout.bare(0..tokens.len(), true);
    if tokens[whole.start].is(Kind::Word, "var") {
        layout.declarations(whole, 0);
    } else {
        layout.write(whole, 0);
    }
    layout.out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(dax: &str) -> Vec<String> {
        let tokens = tokenize(dax).expect("valid DAX").into_iter();
        tokens
            .filter(|token| !token.is(Kind::Symbol, "(") && !token.is(Kind::Symbol, ")"))
            .map(|token| dax[token.start..token.end].to_owned())
            .collect()
    }

    #[test]
    fn long_formulas_take_one_line_per_step_and_short_ones_stay_the_same() {
        let short = "(VAR __a = 1 RETURN IF(__a = 1, \"x, (y\", BLANK()))";
        assert_eq!(laid_out(short), short);
        let long = "(VAR __sales_1 = CALCULATE([Sales], FILTER(ALL('Date (all)'), (('Date (all)'[Year] = 1) && ('Date (all)'[Month Number] = 12) || FALSE))) RETURN IF(ISBLANK(__sales_1), BLANK(), (__sales_1 - 1)))";
        let written = laid_out(long);
        assert_eq!(
            written,
            "VAR __sales_1 =
    CALCULATE(
        [Sales],
        FILTER(
            ALL('Date (all)'),
            (('Date (all)'[Year] = 1) && ('Date (all)'[Month Number] = 12) || FALSE)
        )
    )
RETURN
    IF(ISBLANK(__sales_1), BLANK(), (__sales_1 - 1))"
        );
        assert_eq!(words(&written), words(long));
        let text = format!("\"{}\"", "a (b, \"\"c\"\" ".repeat(20));
        assert_eq!(laid_out(&text), text);
        let nested = format!(
            "{}{long} && NOT ISBLANK({long}){}",
            "IF(".repeat(9),
            ", 1)".repeat(9)
        );
        assert_eq!(words(&laid_out(&nested)), words(&nested));
    }
}
