use std::collections::BTreeSet;

use dataviz_service_core::external_source::{
    ColumnRef, ColumnType, Comparison, EntitySource, ExternalSource, JoinKind, Relation, RowFilter,
    SourceConnector, SourceLiteral, SourceOrigin, SourceOutcome,
};
use serde_json::{Map, Value, json};

use super::{powerbi, tableau};
use crate::source_ast::{SourceAst, SourceNode};

fn model(entity: &str, fields: &[(&str, &str, &str)]) -> Value {
    let fields: Vec<_> = fields
        .iter()
        .map(|(name, data_type, column)| {
            json!({
                "name": name,
                "data_type": data_type,
                "source_column": column,
                "expression": null,
            })
        })
        .collect();
    json!({"entities": [{"name": entity, "fields": fields}]})
}

fn ready(sources: &[EntitySource]) -> &ExternalSource {
    match &sources[0].outcome {
        SourceOutcome::Ready { source } => source,
        SourceOutcome::Unsupported { reason } => panic!("{reason}"),
    }
}

fn reason(sources: &[EntitySource]) -> &str {
    match &sources[0].outcome {
        SourceOutcome::Ready { source } => panic!("{source:?}"),
        SourceOutcome::Unsupported { reason } => reason,
    }
}

fn column(relation: &str, column: &str) -> ColumnRef {
    ColumnRef {
        relation: relation.into(),
        column: column.into(),
    }
}

fn table(schema: &str, name: &str, alias: &str) -> Relation {
    Relation::Table {
        schema: schema.into(),
        name: name.into(),
        alias: alias.into(),
    }
}

const SERVER: &str = "<named-connections><named-connection name='pg.1'>\
    <connection class='postgres' server='DB.example.com' port='6432' dbname='shop' username='report' schema='public'/>\
    </named-connection></named-connections>";

fn workbook(connection: &str, rest: &str) -> String {
    format!(
        "<workbook><datasources><datasource name='federated.1' caption='Sales'>\
         <connection class='federated'>{connection}</connection>{rest}\
         </datasource></datasources></workbook>"
    )
}

fn read_tableau(xml: &str, model: &Value) -> Vec<EntitySource> {
    tableau::sources(xml, model, &BTreeSet::new(), |_| false).unwrap()
}

#[test]
fn a_tableau_join_keeps_its_tables_and_original_columns() {
    let xml = workbook(
        &format!(
            "{SERVER}<relation join='left' type='join'>\
             <clause type='join'><expression op='AND'>\
             <expression op='='><expression op='[orders].[customer]'/><expression op='[customers].[id]'/></expression>\
             <expression op='='><expression op='[orders].[country]'/><expression op='[customers].[country]'/></expression>\
             </expression></clause>\
             <relation connection='pg.1' name='orders' table='[sales].[orders]' type='table'/>\
             <relation connection='pg.1' name='customers' table='[customers]' type='table'/>\
             </relation>\
             <cols><map key='[Amount]' value='[orders].[amount_usd]'/>\
             <map key='[country (customers)]' value='[customers].[country]'/></cols>"
        ),
        "",
    );
    let model = model(
        "federated.1",
        &[
            ("Revenue", "decimal", "Amount"),
            ("country (customers)", "string", "country (customers)"),
            ("Gone", "string", "Gone"),
        ],
    );
    let sources = read_tableau(&xml, &model);
    let source = ready(&sources);
    assert_eq!(source.server.host, "db.example.com");
    assert_eq!(source.server.port, 6432);
    assert_eq!(source.server.username, "report");
    assert_eq!(
        source.relation,
        Relation::Join {
            join: JoinKind::Left,
            left: Box::new(table("sales", "orders", "orders")),
            right: Box::new(table("public", "customers", "customers")),
            on: vec![
                (column("orders", "customer"), column("customers", "id")),
                (column("orders", "country"), column("customers", "country")),
            ],
        }
    );
    assert_eq!(source.columns[0].name, "Amount");
    assert_eq!(source.columns[0].from, column("orders", "amount_usd"));
    assert_eq!(source.columns[0].types, [ColumnType::Decimal]);
    assert_eq!(source.missing, ["Gone"]);
}

#[test]
fn tableau_custom_sql_and_data_source_filters_are_kept() {
    let xml = workbook(
        &format!(
            "{SERVER}<relation connection='pg.1' name='Custom SQL Query' type='text'>SELECT * FROM t WHERE a &lt;&lt; 3;</relation>\
             <metadata-records><metadata-record class='column'><remote-name>region</remote-name>\
             <local-name>[Region]</local-name><parent-name>[Custom SQL Query]</parent-name></metadata-record></metadata-records>"
        ),
        "<filter class='categorical' column='[Region]'><groupfilter function='except'>\
         <groupfilter function='level-members' level='[Region]'/>\
         <groupfilter function='union'>\
         <groupfilter function='member' level='[Region]' member='&quot;North&quot;'/>\
         <groupfilter function='member' level='[Region]' member='%null%'/>\
         </groupfilter></groupfilter></filter>",
    );
    let model = model("federated.1", &[("Region", "string", "Region")]);
    let sources = read_tableau(&xml, &model);
    let source = ready(&sources);
    assert_eq!(
        source.relation,
        Relation::Query {
            sql: "SELECT * FROM t WHERE a < 3".into(),
            alias: "Custom SQL Query".into(),
        }
    );
    let excluded = |literal| RowFilter::Compare {
        column: column("Custom SQL Query", "region"),
        comparison: Comparison::Ne,
        literal,
    };
    assert_eq!(
        source.filters,
        [RowFilter::All {
            items: vec![
                excluded(SourceLiteral::Text("North".into())),
                excluded(SourceLiteral::Null),
            ],
        }]
    );
}

#[test]
fn data_source_filters_of_packaged_data_name_what_they_cannot_apply() {
    let member = |column: &str| {
        format!(
            "<filter class='categorical' column='{column}'>\
             <groupfilter function='member' level='{column}' member='&quot;West&quot;'/></filter>"
        )
    };
    let xml = workbook(
        "",
        &format!(
            "{}{}{}<filter class='relative-date' column='[Day]' first-period='-1'/>",
            member("[Region]"),
            member("[Calculation_1]"),
            member("[Owner]")
        ),
    );
    let secured = BTreeSet::from([("federated.1".to_owned(), "[Owner]".to_owned())]);
    let filters = tableau::data_source_filters(&xml, &secured).unwrap();
    let found: Vec<_> = filters
        .iter()
        .map(|filter| {
            (
                filter.datasource.as_str(),
                filter.label.as_str(),
                filter.column.as_str(),
                filter.obstacle(|name| matches!(name, "Region" | "Day")),
            )
        })
        .collect();
    assert_eq!(
        found,
        [
            ("federated.1", "Sales", "[Region]", None),
            (
                "federated.1",
                "Sales",
                "[Calculation_1]",
                Some("a data source filter uses a calculated column"),
            ),
            (
                "federated.1",
                "Sales",
                "[Day]",
                Some("a data source filter is too complex"),
            ),
        ]
    );
    assert_eq!(
        filters[0].rows.as_deref().unwrap(),
        [RowFilter::Compare {
            column: column("", "Region"),
            comparison: Comparison::Eq,
            literal: SourceLiteral::Text("West".into()),
        }]
    );
}

#[test]
fn tableau_sources_that_would_load_other_rows_are_refused() {
    let relation = "<relation connection='pg.1' name='orders' table='[orders]' type='table'/>\
        <metadata-records><metadata-record class='column'><remote-name>id</remote-name>\
        <local-name>[Id]</local-name><parent-name>[orders]</parent-name></metadata-record></metadata-records>";
    let model = model("federated.1", &[("Id", "integer", "Id")]);
    let one = format!("{SERVER}{relation}");
    assert_eq!(
        ready(&read_tableau(&workbook(&one, ""), &model)).columns[0].from,
        column("orders", "id")
    );
    let refused = [
        (
            workbook(&one, "<extract><filter column='[Id]'/></extract>"),
            "only part of the rows",
        ),
        (
            workbook(
                &one,
                "<filter class='categorical' column='[Other]'><groupfilter function='member' level='[Other]' member='1'/></filter>",
            ),
            "calculated column",
        ),
        (
            workbook(
                &format!(
                    "{SERVER}<relation type='collection'>\
                     <relation connection='pg.1' name='a' table='[a]' type='table'/>\
                     <relation connection='pg.1' name='b' table='[b]' type='table'/></relation>"
                ),
                "",
            ),
            "relates several tables",
        ),
        (
            workbook(
                &format!(
                    "{SERVER}<relation connection='pg.1' name='q' type='text'>SELECT &lt;[Parameters].[P]&gt;</relation>"
                ),
                "",
            ),
            "Tableau parameter",
        ),
        (
            workbook(&one.replace("class='postgres'", "class='saphana'"), ""),
            "\"saphana\" connector",
        ),
    ];
    for (xml, expected) in refused {
        let sources = read_tableau(&xml, &model);
        assert!(reason(&sources).contains(expected), "{sources:?}");
    }
}

fn node(tag: &str, name: &str, attributes: Value) -> SourceNode {
    let Value::Object(attributes) = attributes else {
        panic!("attributes must be an object");
    };
    SourceNode {
        node_id: format!("sn_{tag}_{name}"),
        kind: "parameter".into(),
        origin_kind: "power_bi".into(),
        origin_tag: tag.into(),
        name: name.into(),
        attributes,
        raw_payload: None,
        children: Vec::new(),
    }
}

fn read_powerbi(query: &str, model: &Value) -> Vec<EntitySource> {
    let table = SourceNode {
        kind: "datasource".into(),
        children: vec![node(
            "partition",
            "p",
            json!({"source_kind": "m", "source_expression": query}),
        )],
        ..node("table", "Sales", json!({}))
    };
    let parameter =
        |name: &str, expression: &str| node("expression", name, json!({"expression": expression}));
    let source = SourceAst {
        origin_kind: "power_bi".into(),
        root: SourceNode {
            children: vec![
                table,
                parameter(
                    "Server Name",
                    "\"sql.example.com\" meta [IsParameterQuery=true, Type=\"Text\"]",
                ),
                parameter("RangeStart", "#datetime(2020, 1, 1, 0, 0, 0)"),
                parameter("Loop", "Loop"),
            ],
            ..node("document", "root", json!({}))
        },
        provenance: None,
        metadata: Map::new(),
    };
    powerbi::sources(&source, model)
}

#[test]
fn stored_dax_columns_are_not_remote_database_columns() {
    let query = r#"let s = PostgreSQL.Database("pg.example.com", "shop") in s{[Schema="public",Item="orders"]}[Data]"#;
    let model = model(
        "Sales",
        &[("Amount", "integer", "Amount"), ("Band", "string", "Band")],
    );
    let table = SourceNode {
        kind: "datasource".into(),
        children: vec![
            node(
                "partition",
                "p",
                json!({"source_kind":"m","source_expression":query}),
            ),
            node("column", "Band", json!({"materialized_calculation":true})),
        ],
        ..node("table", "Sales", json!({}))
    };
    let mut source = SourceAst {
        origin_kind: "power_bi".into(),
        root: SourceNode {
            children: vec![table],
            ..node("document", "root", json!({}))
        },
        provenance: None,
        metadata: Map::new(),
    };
    let sources = powerbi::sources(&source, &model);
    let found = ready(&sources);
    assert_eq!(found.columns.len(), 1);
    assert_eq!(found.columns[0].name, "Amount");
    assert_eq!(found.missing, ["Band"]);
    for guard in [
        node("security_role", "Reader", json!({})),
        node(
            "relationship",
            "r",
            json!({"to_table":"SALES","to_columns":["band"]}),
        ),
    ] {
        source.root.children.push(guard);
        assert!(reason(&powerbi::sources(&source, &model)).contains("calculated"));
        source.root.children.pop();
    }
    source.root.children[0].children[1]
        .attributes
        .insert("is_key".into(), true.into());
    assert!(reason(&powerbi::sources(&source, &model)).contains("calculated"));
}

#[test]
fn a_power_query_table_is_followed_back_to_the_database() {
    let query = r##"let
        // opens the warehouse
        Source = Sql.Database(#"Server Name", "Shop"),
        dbo_Orders = Source{[Schema="dbo",Item="Orders"]}[Data],
        #"Removed Columns" = Table.RemoveColumns(dbo_Orders,{"Notes"}),
        #"Renamed Columns" = Table.RenameColumns(#"Removed Columns",{{"ord_dt", "Order Date"}, {"amt", "Amount"}}),
        #"Changed Type" = Table.TransformColumnTypes(#"Renamed Columns",{{"Order Date", type date}, {"Amount", type number}}),
        #"Filtered Rows" = Table.SelectRows(#"Changed Type", each [Status] <> "Void" and ([Amount] >= 10 or [Amount] = null))
    in
        #"Filtered Rows""##;
    let model = model(
        "Sales",
        &[
            ("Order Date", "datetime", "Order Date"),
            ("Total", "decimal", "Amount"),
            ("Status", "string", "Status"),
            ("Notes", "string", "Notes"),
        ],
    );
    let sources = read_powerbi(query, &model);
    let source = ready(&sources);
    assert_eq!(source.server.connector, SourceConnector::SqlServer);
    assert_eq!(source.server.host, "sql.example.com");
    assert_eq!(source.relation, table("dbo", "Orders", "source"));
    assert_eq!(source.columns[0].from, column("source", "ord_dt"));
    assert_eq!(
        source.columns[0].types,
        [ColumnType::Date, ColumnType::DateTime]
    );
    assert_eq!(source.columns[1].name, "Amount");
    assert_eq!(source.columns[1].from, column("source", "amt"));
    assert_eq!(source.missing, ["Notes"]);
    let amount = |comparison, literal| RowFilter::Compare {
        column: column("source", "amt"),
        comparison,
        literal,
    };
    assert_eq!(
        source.filters,
        [RowFilter::All {
            items: vec![
                RowFilter::Compare {
                    column: column("source", "Status"),
                    comparison: Comparison::Ne,
                    literal: SourceLiteral::Text("Void".into()),
                },
                RowFilter::Any {
                    items: vec![
                        amount(Comparison::Ge, SourceLiteral::Number("10".into())),
                        amount(Comparison::Eq, SourceLiteral::Null),
                    ],
                },
            ],
        }]
    );
}

#[test]
fn power_query_navigation_and_sql_reach_every_supported_database() {
    let model = model("Sales", &[("id", "integer", "id")]);
    let cases = [
        (
            r#"let s = PostgreSQL.Database("pg.example.com:6543", "shop"), t = s{[Schema="public",Item="orders"]}[Data] in t"#,
            SourceConnector::Postgres,
            6543,
            table("public", "orders", "source"),
        ),
        (
            r#"let s = AmazonRedshift.Database("rs.example.com","dw"), p = s{[Name="sales"]}[Data], t = p{[Name="orders"]}[Data] in t"#,
            SourceConnector::Redshift,
            5439,
            table("sales", "orders", "source"),
        ),
        (
            r#"Sql.Databases("sql.example.com,1444"){[Name="shop"]}[Data]{[Schema="dbo",Item="orders"]}[Data]"#,
            SourceConnector::SqlServer,
            1444,
            table("dbo", "orders", "source"),
        ),
        (
            r#"Sql.Database("sql.example.com\SALES,1533", "shop"){[Schema="dbo",Item="orders"]}[Data]"#,
            SourceConnector::SqlServer,
            1533,
            table("dbo", "orders", "source"),
        ),
        (
            r#"MySQL.Database("my.example.com", "shop", [ReturnSingleDatabase=true, Query="SELECT id#(lf)FROM orders"])"#,
            SourceConnector::MySql,
            3306,
            Relation::Query {
                sql: "SELECT id\nFROM orders".into(),
                alias: "source".into(),
            },
        ),
        (
            r#"Value.NativeQuery(PostgreSQL.Database("pg.example.com", "shop"), "SELECT id FROM orders", null, [EnableFolding=true])"#,
            SourceConnector::Postgres,
            5432,
            Relation::Query {
                sql: "SELECT id FROM orders".into(),
                alias: "source".into(),
            },
        ),
    ];
    for (query, connector, port, relation) in cases {
        let sources = read_powerbi(query, &model);
        let source = ready(&sources);
        assert_eq!(source.server.connector, connector);
        assert_eq!(source.server.port, port);
        assert_eq!(source.relation, relation);
    }
}

#[test]
fn power_query_steps_that_cannot_be_reproduced_are_refused() {
    let model = model("Sales", &[("id", "integer", "id")]);
    let orders = r#"Sql.Database("a.example.com","b"){[Schema="dbo",Item="o"]}[Data]"#;
    let cases = [
        (
            format!("Table.Group({orders}, {{\"id\"}}, {{}})"),
            "Table.Group",
        ),
        (
            format!("Table.SelectRows({orders}, each [d] >= RangeStart)"),
            "incremental refresh",
        ),
        (
            format!("Table.SelectRows({orders}, each Text.Length([d]) > 2)"),
            "calculation",
        ),
        (
            "Snowflake.Databases(\"x.example.com\",\"w\")".to_owned(),
            "Snowflake.Databases",
        ),
        (
            r#"Sql.Database("sql.example.com\SALES", "shop"){[Schema="dbo",Item="o"]}[Data]"#
                .to_owned(),
            "named instance",
        ),
        ("Loop".to_owned(), "too complex"),
        (
            r#"Sql.Database("a.example.com","b",[Query="DELETE FROM o"])"#.to_owned(),
            "single SELECT",
        ),
        (
            r#"Sql.Database("a.example.com","b",[Query="SELECT 1; DROP TABLE o"])"#.to_owned(),
            "single SELECT",
        ),
        (
            r#"Sql.Database("http://a.example.com/x","b"){[Schema="dbo",Item="o"]}[Data]"#
                .to_owned(),
            "server",
        ),
    ];
    for (query, expected) in cases {
        let sources = read_powerbi(&query, &model);
        assert!(reason(&sources).contains(expected), "{query}: {sources:?}");
    }
}

#[test]
fn a_table_keeps_its_query_code_with_everything_it_uses() {
    let orders = r##"let
    Source = Sql.Database(#"Server Name", "Shop"),
    Rates = try Json.Document(Web.Contents("https://rates.example.com/v1")) otherwise null,
    First = Source{0}?[Data]?
in
    Table.NestedJoin(First, {"id"}, Loop, {"id"}, "x")"##;
    let sources = read_powerbi(orders, &model("Sales", &[("id", "integer", "id")]));
    reason(&sources);
    let code = &sources[0].code;
    let origin = |function: &str, location: &[&str]| SourceOrigin {
        function: function.into(),
        location: location.iter().map(|part| (*part).into()).collect(),
    };
    assert_eq!(
        code.origins,
        [
            origin("Sql.Database", &["sql.example.com", "Shop"]),
            origin("Web.Contents", &["https://rates.example.com/v1"]),
        ]
    );
    let names: Vec<_> = code.queries.iter().map(|query| &query.name).collect();
    assert_eq!(names, ["Sales", "Server Name", "Loop"]);
    assert_eq!(code.queries[0].text, orders);
    assert!(!code.incomplete);
}

#[test]
fn a_query_that_is_too_long_is_reported_instead_of_cut() {
    let long = format!("\"{}\"", "x".repeat(300 * 1024));
    let sources = read_powerbi(&long, &model("Sales", &[("id", "integer", "id")]));
    assert!(sources[0].code.queries.is_empty());
    assert!(sources[0].code.incomplete);
}
