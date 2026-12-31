use std::collections::{BTreeMap, BTreeSet};

use dataviz_service_core::external_source::{SourceCode, SourceOrigin, SourceQuery};

use super::mquery::{self, Expr, Token};

const MAX_QUERIES: usize = 50;
const MAX_ORIGINS: usize = 50;
const MAX_QUERY_BYTES: usize = 256 * 1024;
const MAX_TOTAL_BYTES: usize = 4 * 1024 * 1024;
const MAX_LOCATION_CHARS: usize = 500;

const CONNECTIONS: [&str; 39] = [
    "Access.Database",
    "AmazonRedshift.Database",
    "AnalysisServices.Database",
    "AnalysisServices.Databases",
    "AzureStorage.Blobs",
    "AzureStorage.DataLake",
    "CommonDataService.Database",
    "Databricks.Catalogs",
    "Databricks.Query",
    "Exchange.Contents",
    "File.Contents",
    "Folder.Contents",
    "Folder.Files",
    "GoogleAnalytics.Accounts",
    "GoogleBigQuery.Database",
    "IBM.Db2.Database",
    "Lakehouse.Contents",
    "MySQL.Database",
    "OData.Feed",
    "Odbc.DataSource",
    "Odbc.Query",
    "OleDb.DataSource",
    "OleDb.Query",
    "Oracle.Database",
    "PostgreSQL.Database",
    "PowerBI.Dataflows",
    "PowerPlatform.Dataflows",
    "Salesforce.Data",
    "Salesforce.Reports",
    "SapHana.Database",
    "SharePoint.Contents",
    "SharePoint.Files",
    "SharePoint.Tables",
    "Snowflake.Databases",
    "Sql.Database",
    "Sql.Databases",
    "Teradata.Database",
    "Web.BrowserContents",
    "Web.Contents",
];

pub(super) struct CodeReader<'a> {
    texts: &'a BTreeMap<String, String>,
    values: &'a BTreeMap<String, Expr>,
    remaining: usize,
}

impl<'a> CodeReader<'a> {
    pub(super) fn new(
        texts: &'a BTreeMap<String, String>,
        values: &'a BTreeMap<String, Expr>,
    ) -> Self {
        Self {
            texts,
            values,
            remaining: MAX_TOTAL_BYTES,
        }
    }

    pub(super) fn read<'q>(
        &mut self,
        queries: impl Iterator<Item = (&'q str, &'q str)>,
    ) -> SourceCode
    where
        'a: 'q,
    {
        let mut code = SourceCode::default();
        let mut pending: Vec<(&str, &str)> = queries.collect();
        let mut seen = BTreeSet::new();
        let mut at = 0;
        while let Some(&(name, text)) = pending.get(at) {
            at += 1;
            let text = text.trim();
            if text.is_empty() {
                continue;
            }
            if code.queries.len() == MAX_QUERIES
                || text.len() > MAX_QUERY_BYTES
                || text.len() > self.remaining
            {
                code.incomplete = true;
                continue;
            }
            self.remaining -= text.len();
            code.queries.push(SourceQuery {
                name: name.to_owned(),
                text: text.to_owned(),
            });
            let tokens = mquery::known_tokens(text);
            for (index, token) in tokens.iter().enumerate() {
                let (Token::Word(word) | Token::Quoted(word)) = token else {
                    continue;
                };
                if let Some((shared, text)) = self.texts.get_key_value(word)
                    && seen.insert(shared.as_str())
                {
                    pending.push((shared, text));
                }
                if matches!(token, Token::Word(_))
                    && CONNECTIONS.binary_search(&word.as_str()).is_ok()
                    && tokens.get(index + 1) == Some(&Token::Mark("("))
                {
                    let origin = SourceOrigin {
                        function: word.clone(),
                        location: self.location(&tokens[index + 2..]),
                    };
                    if code.origins.contains(&origin) {
                        continue;
                    }
                    if code.origins.len() == MAX_ORIGINS {
                        code.incomplete = true;
                    } else {
                        code.origins.push(origin);
                    }
                }
            }
        }
        code
    }

    fn location(&self, arguments: &[Token]) -> Vec<String> {
        let mut found = Vec::new();
        for pair in arguments.chunks(2).take(2) {
            let text = match &pair[0] {
                Token::Text(text) => Some(text),
                Token::Word(name) | Token::Quoted(name) => match self.values.get(name) {
                    Some(Expr::Text(text)) => Some(text),
                    _ => None,
                },
                _ => None,
            };
            let next = pair.get(1);
            let ends = next == Some(&Token::Mark(")"));
            let (Some(text), true) = (text, ends || next == Some(&Token::Mark(","))) else {
                break;
            };
            found.push(text.chars().take(MAX_LOCATION_CHARS).collect());
            if ends {
                break;
            }
        }
        found
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connection_functions_can_be_searched() {
        assert!(CONNECTIONS.is_sorted());
    }
}
