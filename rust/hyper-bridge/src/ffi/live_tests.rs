use hyperdb_api::{Connection, CreateMode, HyperProcess};
use tempfile::TempDir;

use super::tests::{call, packed};
use super::*;

const TABLE: &str = r#"CREATE TABLE "Extract"."Kinds" (
    "id" BIGINT NOT NULL, "small" SMALLINT, "whole" INTEGER, "real" DOUBLE PRECISION, "flag" BOOLEAN,
    "text" TEXT, "day" DATE, "moment" TIMESTAMP, "amount" NUMERIC(18, 3))"#;
const ROWS: &str = r#"INSERT INTO "Extract"."Kinds" VALUES
    (1, 2, 3, 1.5, true, 'ñ', DATE '1969-12-31', TIMESTAMP '1970-01-01 00:00:01.000002', -0.005),
    (2, NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL)"#;

fn handle_of(reply: &[u8]) -> u64 {
    u64::from_le_bytes(reply[..8].try_into().expect("handle"))
}

fn hyperd_path() -> String {
    std::env::var("DATAVIZ_TEST_HYPERD_PATH")
        .expect("DATAVIZ_TEST_HYPERD_PATH must point to hyperd")
}

fn create_extract(hyperd: &str, path: &std::path::Path, directory: &std::path::Path) {
    let mut settings = hyperdb_api::Parameters::new();
    settings.set("log_dir", directory.to_string_lossy());
    let process =
        HyperProcess::new(Some(std::path::Path::new(hyperd)), Some(&settings)).expect("hyperd");
    let connection =
        Connection::new(&process, path, CreateMode::CreateAndReplace).expect("connection");
    for sql in ["CREATE SCHEMA \"Extract\"", TABLE, ROWS] {
        connection.execute_command(sql).expect(sql);
    }
    drop(connection);
    process
        .shutdown_timeout(Duration::from_secs(5))
        .expect("shutdown");
}

#[test]
#[ignore = "requires hyperd"]
fn an_extract_is_read_through_the_c_interface() {
    let folder = TempDir::new().expect("folder");
    let extract = folder.path().join("kinds.hyper");
    let hyperd = hyperd_path();
    create_extract(&hyperd, &extract, folder.path());
    let path = extract.to_string_lossy().into_owned();
    let logs = folder.path().to_string_lossy().into_owned();
    let settings = packed(&[
        ("no_default_parameters", ""),
        ("init_user", "tableau_internal_user"),
        ("language", "en_US"),
        ("log_dir", &logs),
        ("no_password", ""),
        ("skip_license", ""),
        ("default_database_version", "3"),
    ]);
    let text = |sql: &str| (sql.as_ptr(), sql.len());
    unsafe {
        let process = handle_of(
            &call(|reply| {
                dv_hyper_start(
                    hyperd.as_ptr(),
                    hyperd.len(),
                    settings.as_ptr(),
                    settings.len(),
                    reply,
                )
            })
            .expect("start"),
        );
        let connection = handle_of(
            &call(|reply| dv_hyper_connect(process, path.as_ptr(), path.len(), reply))
                .expect("connect"),
        );
        let (table, size) = text("SELECT COUNT(*) FROM \"Extract\".\"Kinds\"");
        assert_eq!(
            call(|reply| dv_hyper_count(connection, table, size, reply)),
            Ok(vec![1, 2, 0, 0, 0, 0, 0, 0, 0])
        );
        let (sql, size) = text("SELECT * FROM \"Extract\".\"Kinds\" ORDER BY \"id\"");
        let opened = call(|reply| dv_hyper_query(connection, sql, size, reply)).expect("query");
        let cursor = handle_of(&opened);
        assert_eq!(opened[8..16], [1, 0, 0, 0, 9, 0, 0, 0]);
        let kinds: Vec<u8> = opened[16..].chunks(8).map(|entry| entry[0]).collect();
        assert_eq!(kinds, [2, 2, 2, 3, 1, 4, 5, 6, 7]);
        assert_eq!(opened[opened.len() - 6..opened.len() - 4], [18, 3]);
        let batch = call(|reply| dv_hyper_next(cursor, reply)).expect("batch");
        assert_eq!(batch[..13], [1, 2, 0, 0, 0, 0, 0, 0, 0, 9, 0, 0, 0]);
        assert_eq!(call(|reply| dv_hyper_next(cursor, reply)), Ok(vec![0]));
        dv_hyper_close(cursor);

        let spill = folder.path().join("rows.parquet");
        let spill = spill.to_string_lossy();
        let copy = format!(
            "COPY (SELECT * FROM \"Extract\".\"Kinds\" ORDER BY \"id\") TO '{spill}' WITH (FORMAT => 'parquet')"
        );
        assert_eq!(
            call(|reply| dv_hyper_execute(connection, copy.as_ptr(), copy.len(), reply)),
            Ok(Vec::new())
        );
        let opened = call(|reply| dv_hyper_open_spill(spill.as_ptr(), spill.len(), 65536, reply))
            .expect("spill");
        assert_eq!(opened[8..16], [2, 0, 0, 0, 0, 0, 0, 0]);
        let cursor = handle_of(&opened);
        assert_eq!(call(|reply| dv_hyper_next(cursor, reply)), Ok(batch));
        dv_hyper_close(cursor);

        let (broken, size) = text("SELECT nothing FROM nowhere");
        let refused = call(|reply| dv_hyper_query(connection, broken, size, reply));
        assert!(
            refused
                .expect_err("refusal")
                .starts_with("server error (42")
        );
        dv_hyper_disconnect(connection);
        assert_eq!(
            call(|reply| dv_hyper_stop(process, 5, reply)),
            Ok(Vec::new())
        );
        assert!(call(|reply| dv_hyper_stop(process, 5, reply)).is_err());
    }
}
