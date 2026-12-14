use crate::model::{Fail, Res, Work};
use crate::text::{ci_eq, is_decimal, is_space, is_word};

#[derive(Debug)]
enum Item {
    Char(char),
    Space,
    Digit,
    Word,
}

#[derive(Debug)]
enum Node {
    Lit(char),
    Any,
    Class(Vec<Item>, bool),
    Start,
    End,
    Boundary,
    Group(Option<usize>, Vec<Vec<Node>>),
    Repeat(Box<Node>, usize, usize, bool),
    Backref(usize),
    Ahead(bool, Vec<Vec<Node>>),
    Behind(bool, Vec<Item>),
}

pub const I: u8 = 1;
pub const S: u8 = 2;

#[derive(Debug)]
pub struct Regex {
    alts: Vec<Vec<Node>>,
    groups: usize,
    ci: bool,
    dotall: bool,
}

pub struct Match {
    pub start: usize,
    pub end: usize,
    caps: Vec<Option<(usize, usize)>>,
}

impl Match {
    pub fn span(&self, group: usize) -> Option<(usize, usize)> {
        self.caps.get(group).copied().flatten()
    }

    pub fn get<'s>(&self, text: &'s [char], group: usize) -> Option<&'s [char]> {
        self.span(group).map(|(start, end)| &text[start..end])
    }

    pub fn text<'s>(&self, text: &'s [char], group: usize) -> &'s [char] {
        self.get(text, group).unwrap_or(&[])
    }
}

struct Parser {
    chars: Vec<char>,
    pos: usize,
    groups: usize,
}

impl Parser {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn eat(&mut self, c: char) -> bool {
        if self.peek() == Some(c) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn alternation(&mut self) -> Result<Vec<Vec<Node>>, &'static str> {
        let mut alts = vec![self.sequence()?];
        while self.eat('|') {
            alts.push(self.sequence()?);
        }
        Ok(alts)
    }

    fn sequence(&mut self) -> Result<Vec<Node>, &'static str> {
        let mut nodes = Vec::new();
        while let Some(c) = self.peek() {
            if c == '|' || c == ')' {
                break;
            }
            let atom = self.atom()?;
            nodes.push(self.quantified(atom)?);
        }
        Ok(nodes)
    }

    fn quantified(&mut self, atom: Node) -> Result<Node, &'static str> {
        let (min, max) = match self.peek() {
            Some('*') => (0, usize::MAX),
            Some('+') => (1, usize::MAX),
            Some('?') => (0, 1),
            _ => return Ok(atom),
        };
        self.pos += 1;
        let greedy = !self.eat('?');
        Ok(Node::Repeat(Box::new(atom), min, max, greedy))
    }

    fn escape_item(c: char) -> Item {
        match c {
            's' => Item::Space,
            'd' => Item::Digit,
            'w' => Item::Word,
            'r' => Item::Char('\r'),
            'n' => Item::Char('\n'),
            other => Item::Char(other),
        }
    }

    fn class(&mut self) -> Result<Node, &'static str> {
        let negated = self.eat('^');
        let mut items = Vec::new();
        loop {
            let c = self.peek().ok_or("unterminated_class")?;
            self.pos += 1;
            match c {
                ']' if !items.is_empty() => break,
                '\\' => {
                    let escaped = self.peek().ok_or("bad_escape")?;
                    self.pos += 1;
                    items.push(Self::escape_item(escaped));
                }
                other => items.push(Item::Char(other)),
            }
        }
        Ok(Node::Class(items, negated))
    }

    fn atom(&mut self) -> Result<Node, &'static str> {
        let c = self.peek().ok_or("unexpected_end")?;
        self.pos += 1;
        match c {
            '.' => Ok(Node::Any),
            '^' => Ok(Node::Start),
            '$' => Ok(Node::End),
            '[' => self.class(),
            '(' => {
                if self.eat('?') {
                    if self.eat(':') {
                        let alts = self.alternation()?;
                        self.close()?;
                        return Ok(Node::Group(None, alts));
                    }
                    if self.eat('!') {
                        let alts = self.alternation()?;
                        self.close()?;
                        return Ok(Node::Ahead(true, alts));
                    }
                    if self.eat('=') {
                        let alts = self.alternation()?;
                        self.close()?;
                        return Ok(Node::Ahead(false, alts));
                    }
                    if self.eat('<') {
                        let negated = if self.eat('!') {
                            true
                        } else if self.eat('=') {
                            false
                        } else {
                            return Err("bad_group");
                        };
                        if !self.eat('[') {
                            return Err("bad_lookbehind");
                        }
                        let Node::Class(items, false) = self.class()? else {
                            return Err("bad_lookbehind");
                        };
                        self.close()?;
                        return Ok(Node::Behind(negated, items));
                    }
                    return Err("bad_group");
                }
                self.groups += 1;
                let index = self.groups;
                let alts = self.alternation()?;
                self.close()?;
                Ok(Node::Group(Some(index), alts))
            }
            '\\' => {
                let escaped = self.peek().ok_or("bad_escape")?;
                self.pos += 1;
                Ok(match escaped {
                    'b' => Node::Boundary,
                    '1'..='9' => Node::Backref(escaped as usize - '0' as usize),
                    's' | 'd' | 'w' => Node::Class(vec![Self::escape_item(escaped)], false),
                    'W' => Node::Class(vec![Item::Word], true),
                    other => Node::Lit(other),
                })
            }
            '*' | '+' | '?' | ')' => Err("bad_quantifier"),
            other => Ok(Node::Lit(other)),
        }
    }

    fn close(&mut self) -> Result<(), &'static str> {
        if self.eat(')') {
            Ok(())
        } else {
            Err("unbalanced_group")
        }
    }
}

impl Regex {
    pub fn new(pattern: &str, flags: u8) -> Result<Self, &'static str> {
        let mut parser = Parser {
            chars: pattern.chars().collect(),
            pos: 0,
            groups: 0,
        };
        let alts = parser.alternation()?;
        if parser.pos != parser.chars.len() {
            return Err("trailing_pattern");
        }
        Ok(Self {
            alts,
            groups: parser.groups,
            ci: flags & I != 0,
            dotall: flags & S != 0,
        })
    }

    fn attempt(
        &self,
        text: &[char],
        start: usize,
        full: bool,
        work: &mut Work,
    ) -> Res<Option<Match>> {
        let mut ctx = Ctx {
            re: self,
            text,
            caps: vec![None; self.groups + 1],
            full,
            work,
            failed: None,
        };
        let mut found = None;
        for alt in &self.alts {
            if let Some(end) = ctx.run(alt, start, &Cont::Done) {
                found = Some(end);
                break;
            }
            if ctx.failed.is_some() {
                break;
            }
        }
        if let Some(fail) = ctx.failed.take() {
            return Err(fail);
        }
        Ok(found.map(|end| {
            let mut caps = ctx.caps;
            caps[0] = Some((start, end));
            Match { start, end, caps }
        }))
    }

    pub fn fullmatch(&self, text: &[char], work: &mut Work) -> Res<Option<Match>> {
        self.attempt(text, 0, true, work)
    }

    pub fn prefix(&self, text: &[char], work: &mut Work) -> Res<Option<Match>> {
        self.attempt(text, 0, false, work)
    }

    pub fn search_from(&self, text: &[char], from: usize, work: &mut Work) -> Res<Option<Match>> {
        for start in from..=text.len() {
            if let Some(found) = self.attempt(text, start, false, work)? {
                return Ok(Some(found));
            }
        }
        Ok(None)
    }

    pub fn search(&self, text: &[char], work: &mut Work) -> Res<Option<Match>> {
        self.search_from(text, 0, work)
    }

    pub fn find_all(&self, text: &[char], work: &mut Work) -> Res<Vec<Match>> {
        let mut out: Vec<Match> = Vec::new();
        let mut from = 0;
        while from <= text.len() {
            let Some(found) = self.search_from(text, from, work)? else {
                break;
            };
            from = if found.end == found.start {
                found.end + 1
            } else {
                found.end
            };
            out.push(found);
        }
        Ok(out)
    }

    pub fn sub(
        &self,
        text: &[char],
        work: &mut Work,
        mut replace: impl FnMut(&Match, &mut Work) -> Res<Vec<char>>,
    ) -> Res<Vec<char>> {
        let mut out = Vec::with_capacity(text.len());
        let mut last = 0;
        for found in self.find_all(text, work)? {
            out.extend_from_slice(&text[last..found.start]);
            out.extend(replace(&found, work)?);
            last = found.end;
        }
        out.extend_from_slice(&text[last..]);
        Ok(out)
    }
}

enum Cont<'a> {
    Done,
    Seq(&'a [Node], &'a Cont<'a>),
    Close(usize, usize, &'a Cont<'a>),
    Rep(&'a Node, usize, usize, &'a Cont<'a>),
}

struct Ctx<'r, 'w> {
    re: &'r Regex,
    text: &'r [char],
    caps: Vec<Option<(usize, usize)>>,
    full: bool,
    work: &'w mut Work,
    failed: Option<Fail>,
}

impl<'r> Ctx<'r, '_> {
    fn tick(&mut self) -> bool {
        if self.failed.is_some() {
            return false;
        }
        if let Err(fail) = self.work.tick() {
            self.failed = Some(fail);
            return false;
        }
        true
    }

    fn item(&self, item: &Item, c: char) -> bool {
        match item {
            Item::Char(expected) => {
                if self.re.ci {
                    ci_eq(*expected, c)
                } else {
                    *expected == c
                }
            }
            Item::Space => is_space(c),
            Item::Digit => is_decimal(c),
            Item::Word => is_word(c),
        }
    }

    fn single(&self, node: &Node, c: char) -> Option<bool> {
        match node {
            Node::Lit(expected) => Some(if self.re.ci {
                ci_eq(*expected, c)
            } else {
                *expected == c
            }),
            Node::Any => Some(self.re.dotall || c != '\n'),
            Node::Class(items, negated) => {
                Some(items.iter().any(|item| self.item(item, c)) != *negated)
            }
            _ => None,
        }
    }

    fn word_at(&self, index: usize) -> bool {
        self.text.get(index).is_some_and(|&c| is_word(c))
    }

    fn proceed(&mut self, k: &Cont<'_>, pos: usize) -> Option<usize> {
        match k {
            Cont::Done => {
                if self.full && pos != self.text.len() {
                    None
                } else {
                    Some(pos)
                }
            }
            Cont::Seq(nodes, next) => self.run(nodes, pos, next),
            Cont::Close(index, start, next) => {
                let previous = self.caps[*index];
                self.caps[*index] = Some((*start, pos));
                let result = self.proceed(next, pos);
                if result.is_none() {
                    self.caps[*index] = previous;
                }
                result
            }
            Cont::Rep(repeat, count, last, next) => {
                let Node::Repeat(_, min, ..) = repeat else {
                    return None;
                };
                if *count > *min && pos == *last {
                    return None;
                }
                self.repeat(repeat, *count, pos, next)
            }
        }
    }

    fn repeat(
        &mut self,
        repeat: &Node,
        count: usize,
        pos: usize,
        next: &Cont<'_>,
    ) -> Option<usize> {
        let Node::Repeat(node, min, max, greedy) = repeat else {
            return None;
        };
        let (node, min, max, greedy) = (&**node, *min, *max, *greedy);
        if !self.tick() {
            return None;
        }
        let again = Cont::Rep(repeat, count + 1, pos, next);
        if count < min {
            return self.run(std::slice::from_ref(node), pos, &again);
        }
        if greedy {
            if count < max {
                if let Some(end) = self.run(std::slice::from_ref(node), pos, &again) {
                    return Some(end);
                }
                if self.failed.is_some() {
                    return None;
                }
            }
            self.proceed(next, pos)
        } else {
            if let Some(end) = self.proceed(next, pos) {
                return Some(end);
            }
            if self.failed.is_some() || count >= max {
                return None;
            }
            self.run(std::slice::from_ref(node), pos, &again)
        }
    }

    fn run(&mut self, nodes: &[Node], pos: usize, k: &Cont<'_>) -> Option<usize> {
        let mut pos = pos;
        let mut nodes = nodes;
        loop {
            if !self.tick() {
                return None;
            }
            let Some((node, rest)) = nodes.split_first() else {
                return self.proceed(k, pos);
            };
            if let Some(matched) = self.text.get(pos).and_then(|&c| self.single(node, c)) {
                if !matched {
                    return None;
                }
                pos += 1;
                nodes = rest;
                continue;
            }
            match node {
                Node::Lit(_) | Node::Any | Node::Class(..) => return None,
                Node::Start => {
                    if pos != 0 {
                        return None;
                    }
                }
                Node::End => {
                    let len = self.text.len();
                    if !(pos == len || (pos + 1 == len && self.text[pos] == '\n')) {
                        return None;
                    }
                }
                Node::Boundary => {
                    if self.text.is_empty() {
                        return None;
                    }
                    let before = pos > 0 && self.word_at(pos - 1);
                    if before == self.word_at(pos) {
                        return None;
                    }
                }
                Node::Backref(index) => {
                    let (start, end) = self.caps.get(*index).copied().flatten()?;
                    let width = end - start;
                    if pos + width > self.text.len() {
                        return None;
                    }
                    for offset in 0..width {
                        let expected = self.text[start + offset];
                        let actual = self.text[pos + offset];
                        let equal = if self.re.ci {
                            expected == actual || expected.to_lowercase().eq(actual.to_lowercase())
                        } else {
                            expected == actual
                        };
                        if !equal {
                            return None;
                        }
                    }
                    pos += width;
                }
                Node::Behind(negated, items) => {
                    let hit = pos > 0 && {
                        let c = self.text[pos - 1];
                        items.iter().any(|item| self.item(item, c))
                    };
                    if hit == *negated {
                        return None;
                    }
                }
                Node::Ahead(negated, alts) => {
                    let saved = self.caps.clone();
                    let full = self.full;
                    self.full = false;
                    let mut hit = false;
                    for alt in alts {
                        if self.run(alt, pos, &Cont::Done).is_some() {
                            hit = true;
                            break;
                        }
                    }
                    self.full = full;
                    if self.failed.is_some() {
                        return None;
                    }
                    if *negated {
                        self.caps = saved;
                    }
                    if hit == *negated {
                        return None;
                    }
                }
                Node::Group(index, alts) => {
                    let next = Cont::Seq(rest, k);
                    for alt in alts {
                        let result = match index {
                            Some(group) => {
                                let close = Cont::Close(*group, pos, &next);
                                self.run(alt, pos, &close)
                            }
                            None => self.run(alt, pos, &next),
                        };
                        if result.is_some() {
                            return result;
                        }
                        if self.failed.is_some() {
                            return None;
                        }
                    }
                    return None;
                }
                Node::Repeat(inner, ..) => {
                    if matches!(**inner, Node::Lit(_) | Node::Any | Node::Class(..)) {
                        return self.repeat_single(node, pos, rest, k);
                    }
                    let next = Cont::Seq(rest, k);
                    return self.repeat(node, 0, pos, &next);
                }
            }
            nodes = rest;
        }
    }

    fn repeat_single(
        &mut self,
        repeat: &Node,
        pos: usize,
        rest: &[Node],
        k: &Cont<'_>,
    ) -> Option<usize> {
        let Node::Repeat(inner, min, max, greedy) = repeat else {
            return None;
        };
        let (inner, min, max) = (&**inner, *min, *max);
        if *greedy {
            let mut count = 0;
            while count < max
                && self
                    .text
                    .get(pos + count)
                    .and_then(|&c| self.single(inner, c))
                    .unwrap_or(false)
            {
                if !self.tick() {
                    return None;
                }
                count += 1;
            }
            if count < min {
                return None;
            }
            let mut take = count;
            loop {
                if let Some(end) = self.run(rest, pos + take, k) {
                    return Some(end);
                }
                if self.failed.is_some() || take == min {
                    return None;
                }
                take -= 1;
            }
        }
        let mut take = 0;
        while take < min {
            if !self
                .text
                .get(pos + take)
                .and_then(|&c| self.single(inner, c))
                .unwrap_or(false)
            {
                return None;
            }
            take += 1;
        }
        loop {
            if let Some(end) = self.run(rest, pos + take, k) {
                return Some(end);
            }
            if self.failed.is_some() || take >= max {
                return None;
            }
            let matched = self
                .text
                .get(pos + take)
                .and_then(|&c| self.single(inner, c))
                .unwrap_or(false);
            if !matched {
                return None;
            }
            take += 1;
        }
    }
}
