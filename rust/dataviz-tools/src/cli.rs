use std::collections::BTreeMap;
use std::fmt;
use std::io::{self, Write};

use dataviz_semantic_authoring::value::py_str;

pub struct Streams<'a> {
    pub out: &'a mut dyn Write,
    pub err: &'a mut dyn Write,
}

#[derive(Debug)]
pub enum Failure {
    Usage(String),
    Help(String),
    Message(String),
}

impl Failure {
    pub fn new(message: impl Into<String>) -> Self {
        Self::Message(message.into())
    }

    pub fn raised(class: &str, message: impl fmt::Display) -> Self {
        Self::Message(format!("{class}: {message}"))
    }

    pub fn io(path: &std::path::Path, error: &io::Error) -> Self {
        let shown = py_str(&path.to_string_lossy());
        match error.kind() {
            io::ErrorKind::NotFound => Self::raised(
                "FileNotFoundError",
                format!("[Errno 2] No such file or directory: {shown}"),
            ),
            io::ErrorKind::PermissionDenied => Self::raised(
                "PermissionError",
                format!("[Errno 13] Permission denied: {shown}"),
            ),
            _ => Self::raised("OSError", format!("{error}: {shown}")),
        }
    }
}

impl From<io::Error> for Failure {
    fn from(error: io::Error) -> Self {
        Self::raised("OSError", error)
    }
}

pub type Outcome<T = u8> = Result<T, Failure>;

pub const REPORT_ARG: Arg = Arg::value(
    &["--report", "--output", "-o"],
    "Destination JSON report path.",
);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Value,
    Append,
    Flag,
    Positional,
}

#[derive(Debug, Clone, Copy)]
pub struct Arg {
    names: &'static [&'static str],
    kind: Kind,
    required: bool,
    help: &'static str,
    choices: &'static [&'static str],
}

impl Arg {
    const fn new(names: &'static [&'static str], kind: Kind, help: &'static str) -> Self {
        Self {
            names,
            kind,
            required: matches!(kind, Kind::Positional),
            help,
            choices: &[],
        }
    }

    pub const fn value(names: &'static [&'static str], help: &'static str) -> Self {
        Self::new(names, Kind::Value, help)
    }

    pub const fn append(names: &'static [&'static str], help: &'static str) -> Self {
        Self::new(names, Kind::Append, help)
    }

    pub const fn flag(names: &'static [&'static str], help: &'static str) -> Self {
        Self::new(names, Kind::Flag, help)
    }

    pub const fn positional(names: &'static [&'static str], help: &'static str) -> Self {
        Self::new(names, Kind::Positional, help)
    }

    pub const fn required(mut self) -> Self {
        self.required = true;
        self
    }

    pub const fn choices(mut self, choices: &'static [&'static str]) -> Self {
        self.choices = choices;
        self
    }

    fn key(&self) -> &'static str {
        self.names
            .iter()
            .find(|name| name.starts_with("--"))
            .or(self.names.first())
            .copied()
            .unwrap_or_default()
    }

    fn label(&self) -> String {
        self.names.join("/")
    }

    fn metavar(&self) -> String {
        if !self.choices.is_empty() {
            return format!("{{{}}}", self.choices.join(","));
        }
        if self.kind == Kind::Positional {
            return self.key().to_owned();
        }
        self.key()
            .trim_start_matches('-')
            .replace('-', "_")
            .to_uppercase()
    }

    fn usage(&self) -> String {
        let first = self.names.first().copied().unwrap_or_default();
        let body = match self.kind {
            Kind::Positional => self.metavar(),
            Kind::Flag => first.to_owned(),
            Kind::Value | Kind::Append => format!("{first} {}", self.metavar()),
        };
        if self.required {
            body
        } else {
            format!("[{body}]")
        }
    }
}

#[derive(Debug, Default)]
pub struct Matches(BTreeMap<&'static str, Vec<String>>);

impl Matches {
    pub fn all(&self, key: &str) -> &[String] {
        self.0.get(key).map(Vec::as_slice).unwrap_or_default()
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.all(key).last().map(String::as_str)
    }

    pub fn text(&self, key: &str) -> &str {
        self.get(key).unwrap_or_default()
    }

    pub fn or<'a>(&'a self, key: &str, default: &'a str) -> &'a str {
        self.get(key).unwrap_or(default)
    }

    pub fn flag(&self, key: &str) -> bool {
        self.0.contains_key(key)
    }
}

pub struct Parser<'a> {
    pub prog: &'a str,
    pub description: &'a str,
    pub args: &'a [Arg],
    pub exclusive: &'a [&'a str],
}

impl<'a> Parser<'a> {
    pub fn new(prog: &'a str, description: &'a str, args: &'a [Arg]) -> Self {
        Self {
            prog,
            description,
            args,
            exclusive: &[],
        }
    }

    fn usage(&self) -> String {
        let (positional, options): (Vec<&Arg>, Vec<&Arg>) = self
            .args
            .iter()
            .partition(|arg| arg.kind == Kind::Positional);
        let parts: Vec<String> = options
            .into_iter()
            .chain(positional)
            .map(Arg::usage)
            .collect();
        format!("usage: {} [-h] {}", self.prog, parts.join(" "))
            .trim_end()
            .to_owned()
    }

    pub fn error(&self, message: impl fmt::Display) -> Failure {
        Failure::Usage(format!("{}\n{}: error: {message}", self.usage(), self.prog))
    }

    pub fn invalid(&self, key: &str, message: impl fmt::Display) -> Failure {
        let label = self
            .args
            .iter()
            .find(|arg| arg.key() == key)
            .map_or_else(|| key.to_owned(), Arg::label);
        self.error(format!("argument {label}: {message}"))
    }

    pub fn number<T: std::str::FromStr>(
        &self,
        matches: &Matches,
        key: &str,
        kind: &str,
    ) -> Outcome<Option<T>> {
        matches
            .get(key)
            .map(|raw| {
                raw.trim().parse().map_err(|_| {
                    self.invalid(key, format!("invalid {kind} value: {}", py_str(raw)))
                })
            })
            .transpose()
    }

    fn help(&self) -> String {
        let mut text = format!("{}\n", self.usage());
        if !self.description.is_empty() {
            text.push_str(&format!("\n{}\n", self.description));
        }
        text.push_str("\noptions:\n  -h, --help\n        show this help message and exit\n");
        for arg in self.args {
            let names = match arg.kind {
                Kind::Positional => arg.metavar(),
                Kind::Flag => arg.names.join(", "),
                Kind::Value | Kind::Append => format!("{} {}", arg.names.join(", "), arg.metavar()),
            };
            text.push_str(&format!("  {names}\n"));
            if !arg.help.is_empty() {
                text.push_str(&format!("        {}\n", arg.help));
            }
        }
        text
    }

    fn option(&self, name: &str) -> Outcome<Option<&'a Arg>> {
        let exact = self
            .args
            .iter()
            .find(|arg| arg.kind != Kind::Positional && arg.names.contains(&name));
        if exact.is_some() || !name.starts_with("--") || name == "--" {
            return Ok(exact);
        }
        let candidates: Vec<(&'a Arg, &str)> = self
            .args
            .iter()
            .flat_map(|arg| arg.names.iter().map(move |option| (arg, *option)))
            .filter(|(_, option)| option.starts_with(name))
            .collect();
        match candidates.as_slice() {
            [] => Ok(None),
            [(arg, _)] => Ok(Some(arg)),
            several => Err(self.error(format!(
                "ambiguous option: {name} could match {}",
                several
                    .iter()
                    .map(|(_, option)| *option)
                    .collect::<Vec<_>>()
                    .join(", ")
            ))),
        }
    }

    fn split(&self, raw: &str) -> Outcome<Option<(&'a Arg, Option<String>)>> {
        if let Some(arg) = self.option(raw)? {
            return Ok(Some((arg, None)));
        }
        if let Some((name, value)) = raw.split_once('=')
            && let Some(arg) = self.option(name)?
        {
            return Ok(Some((arg, Some(value.to_owned()))));
        }
        if !raw.starts_with("--")
            && let Some((index, _)) = raw.char_indices().nth(2)
            && let Some(arg) = self.option(&raw[..index])?
        {
            return Ok(Some((arg, Some(raw[index..].to_owned()))));
        }
        Ok(None)
    }

    fn is_option(&self, raw: &str) -> Outcome<bool> {
        if !raw.starts_with('-') || raw == "-" {
            return Ok(false);
        }
        if matches!(raw, "-h" | "--help") || self.split(raw)?.is_some() {
            return Ok(true);
        }
        let negative = raw
            .strip_prefix('-')
            .is_some_and(|rest| rest.parse::<f64>().is_ok() && !rest.starts_with(['+', '-']));
        Ok(!negative && !raw.contains(' '))
    }

    fn store(&self, matches: &mut Matches, arg: &Arg, value: String) -> Outcome<()> {
        if !arg.choices.is_empty() && !arg.choices.contains(&value.as_str()) {
            return Err(self.error(format!(
                "argument {}: invalid choice: {} (choose from {})",
                arg.label(),
                py_str(&value),
                arg.choices.join(", ")
            )));
        }
        let values = matches.0.entry(arg.key()).or_default();
        if arg.kind != Kind::Append {
            values.clear();
        }
        values.push(value);
        Ok(())
    }

    pub fn parse(&self, args: &[String]) -> Outcome<Matches> {
        let mut matches = Matches::default();
        let mut positionals = self.args.iter().filter(|arg| arg.kind == Kind::Positional);
        let mut unrecognized = Vec::new();
        let mut excluded: Option<&str> = None;
        let mut only_positionals = false;
        let mut index = 0;
        while let Some(raw) = args.get(index) {
            index += 1;
            if !only_positionals && raw == "--" {
                only_positionals = true;
                continue;
            }
            if only_positionals || !self.is_option(raw)? {
                match positionals.next() {
                    Some(arg) => self.store(&mut matches, arg, raw.clone())?,
                    None => unrecognized.push(raw.clone()),
                }
                continue;
            }
            if matches!(raw.as_str(), "-h" | "--help") {
                return Err(Failure::Help(self.help()));
            }
            let Some((arg, explicit)) = self.split(raw)? else {
                unrecognized.push(raw.clone());
                continue;
            };
            if self.exclusive.contains(&arg.key()) {
                if let Some(previous) = excluded.filter(|previous| *previous != arg.key()) {
                    return Err(
                        self.invalid(arg.key(), format!("not allowed with argument {previous}"))
                    );
                }
                excluded = Some(arg.key());
            }
            let value = match (arg.kind, explicit) {
                (Kind::Flag, None) => String::new(),
                (Kind::Flag, Some(value)) => {
                    return Err(self.invalid(
                        arg.key(),
                        format!("ignored explicit argument {}", py_str(&value)),
                    ));
                }
                (_, Some(value)) => value,
                (_, None) => match args.get(index) {
                    Some(next) if next != "--" && !self.is_option(next)? => {
                        index += 1;
                        next.clone()
                    }
                    _ => return Err(self.invalid(arg.key(), "expected one argument")),
                },
            };
            self.store(&mut matches, arg, value)?;
        }
        let missing: Vec<String> = self
            .args
            .iter()
            .filter(|arg| arg.required && !matches.0.contains_key(arg.key()))
            .map(Arg::label)
            .collect();
        if !missing.is_empty() {
            return Err(self.error(format!(
                "the following arguments are required: {}",
                missing.join(", ")
            )));
        }
        if !unrecognized.is_empty() {
            return Err(self.error(format!(
                "unrecognized arguments: {}",
                unrecognized.join(" ")
            )));
        }
        Ok(matches)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ARGS: &[Arg] = &[
        Arg::value(&["--twb", "-t"], "").required(),
        Arg::value(&["--output", "-o"], ""),
        Arg::append(&["--page"], ""),
        Arg::flag(&["--pbir"], ""),
        Arg::flag(&["--pbirs"], ""),
    ];

    fn parse(args: &[&str]) -> Result<Matches, String> {
        let args: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
        let parser = Parser {
            exclusive: &["--pbir", "--pbirs"],
            ..Parser::new("tool", "", ARGS)
        };
        parser.parse(&args).map_err(|failure| match failure {
            Failure::Usage(text) => text.lines().last().unwrap_or_default().to_owned(),
            other => format!("{other:?}"),
        })
    }

    #[test]
    fn accepts_every_argparse_spelling() {
        let matches = parse(&["-tbook.twb", "--out=x", "--page", "A", "--page", "B"]).unwrap();
        assert_eq!(matches.text("--twb"), "book.twb");
        assert_eq!(matches.text("--output"), "x");
        assert_eq!(matches.all("--page"), ["A", "B"]);
        assert!(!matches.flag("--pbir"));
    }

    #[test]
    fn reports_errors_like_argparse() {
        let cases: &[(&[&str], &str)] = &[
            (
                &[],
                "tool: error: the following arguments are required: --twb/-t",
            ),
            (
                &["--twb"],
                "tool: error: argument --twb/-t: expected one argument",
            ),
            (
                &["--twb", "a", "extra", "--nope"],
                "tool: error: unrecognized arguments: extra --nope",
            ),
            (
                &["--twb", "a", "--pbir", "--pbirs"],
                "tool: error: argument --pbirs: not allowed with argument --pbir",
            ),
            (
                &["--twb", "a", "--pbir=1"],
                "tool: error: argument --pbir: ignored explicit argument '1'",
            ),
            (
                &["--twb", "a", "--p", "1"],
                "tool: error: ambiguous option: --p could match --page, --pbir, --pbirs",
            ),
        ];
        for (args, expected) in cases {
            assert_eq!(parse(args).unwrap_err(), *expected);
        }
    }
}
