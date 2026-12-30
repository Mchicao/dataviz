use std::collections::BTreeMap;
use std::error::Error as StdError;
use std::sync::Arc;
use std::time::{Duration, Instant};

use arrow_array::builder::{
    BooleanBuilder, Date32Builder, Decimal128Builder, Float64Builder, Int64Builder, StringBuilder,
    TimestampMicrosecondBuilder,
};
use arrow_array::{ArrayRef, RecordBatch};
use async_trait::async_trait;
use dataviz_service_core::{ServiceError, ServiceResult};
use tokio_postgres::config::SslMode;
use tokio_postgres::types::{FromSql, ToSql, Type};
use tokio_postgres::{Client, Config, Row};
use tokio_postgres_rustls::MakeRustlsConnect;

use crate::postgres::compile::{
    CredentialRef, Expression, PostgresColumnInfo, PostgresConfig, PostgresSourceProfile,
    PostgresTableInfo, PredicateValue, QuerySpec, SelectItem, check_schema_drift, compile_query,
    needs_text_cast, neutral_types, quote_column,
};
use crate::types::{
    AuthorizeGuard, CancelGuard, PhysicalField, PhysicalType, TimestampUnit, TypedTable,
    arrow_schema, budget_error, canonical_frames_header_len, hash_batch_canonical_bytes,
    source_read_error,
};

pub const EXTRACT_BATCH_SIZE: usize = 256;
pub const EXTRACT_CURSOR_NAME: &str = "dv_extract_cursor";

const FETCH_BATCH_SQL: &str = "FETCH FORWARD 256 FROM dv_extract_cursor";
const CLOSE_CURSOR_SQL: &str = "CLOSE dv_extract_cursor";
const BEGIN_READ_ONLY_SQL: &str = "BEGIN READ ONLY ISOLATION LEVEL REPEATABLE READ";
const PG_EPOCH_UNIX_DAYS: i32 = 10_957;
const PG_EPOCH_UNIX_MICROS: i64 = 946_684_800_000_000;
const PG_NUMERIC_NEG: u16 = 0x4000;
const PG_NUMERIC_NAN: u16 = 0xC000;
const PG_NUMERIC_PINF: u16 = 0xD000;
const PG_NUMERIC_NINF: u16 = 0xF000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PgNumeric {
    negative: bool,
    weight: i16,
    dscale: u16,
    digits: Vec<i16>,
}

impl PgNumeric {
    pub fn from_binary(raw: &[u8]) -> Result<Self, Box<dyn StdError + Sync + Send>> {
        if raw.len() < 8 {
            return Err("truncated PostgreSQL numeric value".into());
        }
        let ndigits = i16::from_be_bytes([raw[0], raw[1]]);
        let weight = i16::from_be_bytes([raw[2], raw[3]]);
        let sign = u16::from_be_bytes([raw[4], raw[5]]);
        let dscale = u16::from_be_bytes([raw[6], raw[7]]);
        if matches!(sign, PG_NUMERIC_NAN | PG_NUMERIC_PINF | PG_NUMERIC_NINF) {
            return Err("non-finite PostgreSQL numeric value".into());
        }
        if sign != 0 && sign != PG_NUMERIC_NEG {
            return Err("invalid PostgreSQL numeric sign".into());
        }
        if ndigits < 0 {
            return Err("negative PostgreSQL numeric digit count".into());
        }
        let count = ndigits as usize;
        let expected_len = 8usize
            .checked_add(count.checked_mul(2).ok_or("numeric length overflow")?)
            .ok_or("numeric length overflow")?;
        if raw.len() != expected_len {
            return Err("invalid PostgreSQL numeric length".into());
        }
        let mut digits = Vec::with_capacity(count);
        for index in 0..count {
            let offset = 8 + index * 2;
            let digit = i16::from_be_bytes([raw[offset], raw[offset + 1]]);
            if !(0..=9999).contains(&digit) {
                return Err("invalid PostgreSQL base-10000 digit".into());
            }
            digits.push(digit);
        }
        Ok(Self {
            negative: sign == PG_NUMERIC_NEG,
            weight,
            dscale,
            digits,
        })
    }

    pub fn to_i128(&self, precision: u8, scale: u8) -> ServiceResult<i128> {
        let invalid = || ServiceError::bad_request("Decimal precision/scale overflow");
        if !(1..=38).contains(&precision) || scale > precision {
            return Err(invalid());
        }
        if self.digits.is_empty() {
            return Ok(0);
        }
        let mut dec_digits: Vec<u8> = Vec::with_capacity(self.digits.len() * 4);
        for &group in &self.digits {
            dec_digits.push(((group / 1000) % 10) as u8);
            dec_digits.push(((group / 100) % 10) as u8);
            dec_digits.push(((group / 10) % 10) as u8);
            dec_digits.push((group % 10) as u8);
        }
        let highest_exp = (i32::from(self.weight) + 1) * 4 - 1;
        let first_nz = match dec_digits.iter().position(|&d| d != 0) {
            Some(idx) => idx,
            None => return Ok(0),
        };
        let last_nz = dec_digits.iter().rposition(|&d| d != 0).unwrap_or(first_nz);
        let sig = &dec_digits[first_nz..=last_nz];
        let min_exp = highest_exp
            .checked_sub(i32::try_from(last_nz).map_err(|_| invalid())?)
            .ok_or_else(invalid)?;
        let target_exp = -i32::from(scale);
        if min_exp < target_exp {
            return Err(invalid());
        }
        let shift = usize::try_from(min_exp - target_exp).map_err(|_| invalid())?;
        if sig.len().saturating_add(shift) > usize::from(precision) {
            return Err(invalid());
        }
        let mut coeff: i128 = 0;
        for &digit in sig {
            coeff = coeff
                .checked_mul(10)
                .and_then(|value| value.checked_add(i128::from(digit)))
                .ok_or_else(invalid)?;
        }
        for _ in 0..shift {
            coeff = coeff.checked_mul(10).ok_or_else(invalid)?;
        }
        let _ = self.dscale;
        if self.negative {
            coeff.checked_neg().ok_or_else(invalid)
        } else {
            Ok(coeff)
        }
    }
}

impl<'a> FromSql<'a> for PgNumeric {
    fn from_sql(_ty: &Type, raw: &'a [u8]) -> Result<Self, Box<dyn StdError + Sync + Send>> {
        Self::from_binary(raw)
    }

    fn accepts(ty: &Type) -> bool {
        *ty == Type::NUMERIC
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PgFiniteDate(pub i32);

impl<'a> FromSql<'a> for PgFiniteDate {
    fn from_sql(_ty: &Type, raw: &'a [u8]) -> Result<Self, Box<dyn StdError + Sync + Send>> {
        if raw.len() != 4 {
            return Err("invalid PostgreSQL date length".into());
        }
        let pg_days = i32::from_be_bytes([raw[0], raw[1], raw[2], raw[3]]);
        if pg_days == i32::MIN || pg_days == i32::MAX {
            return Err("PostgreSQL infinite temporal values are not representable.".into());
        }
        let unix_days = pg_days
            .checked_add(PG_EPOCH_UNIX_DAYS)
            .ok_or("PostgreSQL date out of range")?;
        Ok(Self(unix_days))
    }

    fn accepts(ty: &Type) -> bool {
        *ty == Type::DATE
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PgFiniteTimestamp(pub i64);

impl<'a> FromSql<'a> for PgFiniteTimestamp {
    fn from_sql(_ty: &Type, raw: &'a [u8]) -> Result<Self, Box<dyn StdError + Sync + Send>> {
        if raw.len() != 8 {
            return Err("invalid PostgreSQL timestamp length".into());
        }
        let pg_micros = i64::from_be_bytes([
            raw[0], raw[1], raw[2], raw[3], raw[4], raw[5], raw[6], raw[7],
        ]);
        if pg_micros == i64::MIN || pg_micros == i64::MAX {
            return Err("PostgreSQL infinite temporal values are not representable.".into());
        }
        let unix_micros = pg_micros
            .checked_add(PG_EPOCH_UNIX_MICROS)
            .ok_or("PostgreSQL timestamp out of range")?;
        Ok(Self(unix_micros))
    }

    fn accepts(ty: &Type) -> bool {
        *ty == Type::TIMESTAMP
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PgFiniteTimestamptz(pub i64);

impl<'a> FromSql<'a> for PgFiniteTimestamptz {
    fn from_sql(_ty: &Type, raw: &'a [u8]) -> Result<Self, Box<dyn StdError + Sync + Send>> {
        if raw.len() != 8 {
            return Err("invalid PostgreSQL timestamptz length".into());
        }
        let pg_micros = i64::from_be_bytes([
            raw[0], raw[1], raw[2], raw[3], raw[4], raw[5], raw[6], raw[7],
        ]);
        if pg_micros == i64::MIN || pg_micros == i64::MAX {
            return Err("PostgreSQL infinite temporal values are not representable.".into());
        }
        let unix_micros = pg_micros
            .checked_add(PG_EPOCH_UNIX_MICROS)
            .ok_or("PostgreSQL timestamptz out of range")?;
        Ok(Self(unix_micros))
    }

    fn accepts(ty: &Type) -> bool {
        *ty == Type::TIMESTAMPTZ
    }
}

#[async_trait]
pub trait SecretResolver: Send + Sync {
    async fn resolve(&self, credential_ref: &CredentialRef) -> ServiceResult<String>;
}

#[async_trait]
pub trait PostgresExtractSession: Send {
    async fn begin_read_only(&mut self, timeout_ms: u64) -> ServiceResult<()>;
    async fn refresh_timeout(&mut self, timeout_ms: u64) -> ServiceResult<()>;
    async fn discover_relation(
        &mut self,
        schema_name: &str,
        table_name: &str,
        column_limit: usize,
    ) -> ServiceResult<PostgresTableInfo>;
    async fn open_stream(
        &mut self,
        sql: &str,
        params: &[PredicateValue],
        schema: &[PhysicalField],
    ) -> ServiceResult<()>;
    async fn fetch_batch(
        &mut self,
        schema: &[PhysicalField],
        timeout_ms: u64,
    ) -> ServiceResult<Option<RecordBatch>>;
    async fn close(mut self: Box<Self>);
}

#[async_trait]
pub trait PostgresConnectionFactory: Send + Sync {
    async fn connect(
        &self,
        config: &PostgresConfig,
        password: &str,
    ) -> ServiceResult<Box<dyn PostgresExtractSession>>;
}

#[derive(Clone)]
pub struct VerifiedTlsPostgresFactory {
    tls: MakeRustlsConnect,
}

impl VerifiedTlsPostgresFactory {
    pub fn new() -> ServiceResult<Self> {
        let native = rustls_native_certs::load_native_certs();
        let mut roots = rustls::RootCertStore::empty();
        roots.add_parsable_certificates(native.certs);
        Self::with_roots(roots)
    }

    pub fn trusting(authorities: &std::path::Path) -> ServiceResult<Self> {
        let native = rustls_native_certs::load_native_certs();
        let added = rustls_native_certs::load_certs_from_paths(Some(authorities), None);
        let mut roots = rustls::RootCertStore::empty();
        let (valid, _) = roots.add_parsable_certificates(added.certs);
        if valid == 0 || !added.errors.is_empty() {
            return Err(ServiceError::bad_request(
                "The additional certificate authorities could not be read",
            ));
        }
        roots.add_parsable_certificates(native.certs);
        Self::with_roots(roots)
    }

    pub fn with_roots(roots: rustls::RootCertStore) -> ServiceResult<Self> {
        let provider = rustls::crypto::ring::default_provider();
        let client_config = rustls::ClientConfig::builder_with_provider(provider.into())
            .with_safe_default_protocol_versions()
            .map_err(ServiceError::internal)?
            .with_root_certificates(roots)
            .with_no_client_auth();
        Ok(Self {
            tls: MakeRustlsConnect::new(client_config),
        })
    }

    pub(crate) fn connector(self) -> MakeRustlsConnect {
        self.tls
    }

    fn build_pg_config(config: &PostgresConfig, password: &str) -> ServiceResult<Config> {
        config.validate()?;
        if config.sslmode != "verify-full" {
            return Err(ServiceError::bad_request(
                "Configured extracts require verified TLS with sslmode=verify-full",
            ));
        }
        let connect_timeout = Duration::from_secs_f64(config.connect_timeout_seconds);
        let mut pg_config = Config::new();
        pg_config
            .host(&config.host)
            .port(config.port)
            .dbname(&config.database)
            .user(&config.username)
            .password(password)
            .connect_timeout(connect_timeout)
            .ssl_mode(SslMode::Require);
        Ok(pg_config)
    }
}

#[async_trait]
impl PostgresConnectionFactory for VerifiedTlsPostgresFactory {
    async fn connect(
        &self,
        config: &PostgresConfig,
        password: &str,
    ) -> ServiceResult<Box<dyn PostgresExtractSession>> {
        let pg_config = Self::build_pg_config(config, password)?;
        let connect_timeout = Duration::from_secs_f64(config.connect_timeout_seconds);
        let (client, connection) =
            tokio::time::timeout(connect_timeout, pg_config.connect(self.tls.clone()))
                .await
                .map_err(|_| source_read_error("Configured PostgreSQL source could not be read."))?
                .map_err(|_| {
                    source_read_error("Configured PostgreSQL source could not be read.")
                })?;
        tokio::spawn(async move {
            if connection.await.is_err() {
                tracing::warn!("extract_postgres_connection_closed");
            }
        });
        Ok(Box::new(TokioPostgresSession::new(client)))
    }
}

pub struct TokioPostgresSession {
    client: Option<Client>,
    in_transaction: bool,
    cursor_open: bool,
}

impl TokioPostgresSession {
    pub fn new(client: Client) -> Self {
        Self {
            client: Some(client),
            in_transaction: false,
            cursor_open: false,
        }
    }

    fn require_client(&self) -> ServiceResult<&Client> {
        self.client
            .as_ref()
            .ok_or_else(|| source_read_error("Configured PostgreSQL source could not be read."))
    }

    async fn rollback_and_reset(&mut self) {
        if let Some(client) = &self.client {
            if self.cursor_open {
                let _ = client.batch_execute(CLOSE_CURSOR_SQL).await;
                self.cursor_open = false;
            }
            if self.in_transaction {
                let _ = client.batch_execute("ROLLBACK").await;
                self.in_transaction = false;
            }
        }
    }
}

fn map_pg_error(error: &tokio_postgres::Error) -> ServiceError {
    if error
        .as_db_error()
        .is_some_and(|db| db.code().code() == "57014")
    {
        return budget_error("Source extraction cancelled or exceeded its time budget.");
    }
    source_read_error("Configured PostgreSQL source could not be read.")
}

fn build_bound_params(params: &[PredicateValue]) -> Vec<Box<dyn ToSql + Sync + Send>> {
    let mut owned: Vec<Box<dyn ToSql + Sync + Send>> = Vec::with_capacity(params.len());
    for value in params {
        match value {
            PredicateValue::Null => owned.push(Box::new(Option::<String>::None)),
            PredicateValue::Bool(flag) => owned.push(Box::new(*flag)),
            PredicateValue::Int64(num) => owned.push(Box::new(*num)),
            PredicateValue::Float64(num) => owned.push(Box::new(*num)),
            PredicateValue::String(text) => owned.push(Box::new(text.clone())),
        }
    }
    owned
}

#[async_trait]
impl PostgresExtractSession for TokioPostgresSession {
    async fn begin_read_only(&mut self, timeout_ms: u64) -> ServiceResult<()> {
        let clamped = timeout_ms.max(1).to_string();
        if let Err(err) = self
            .require_client()?
            .batch_execute(BEGIN_READ_ONLY_SQL)
            .await
        {
            return Err(map_pg_error(&err));
        }
        self.in_transaction = true;
        if let Err(err) = self
            .require_client()?
            .query_one(
                "SELECT set_config('statement_timeout', $1::text, true)",
                &[&clamped],
            )
            .await
        {
            let mapped = map_pg_error(&err);
            self.rollback_and_reset().await;
            return Err(mapped);
        }
        Ok(())
    }

    async fn refresh_timeout(&mut self, timeout_ms: u64) -> ServiceResult<()> {
        let clamped = timeout_ms.max(1).to_string();
        let client = self.require_client()?;
        if let Err(err) = client
            .query_one(
                "SELECT set_config('statement_timeout', $1::text, true)",
                &[&clamped],
            )
            .await
        {
            let mapped = map_pg_error(&err);
            self.rollback_and_reset().await;
            return Err(mapped);
        }
        Ok(())
    }

    async fn discover_relation(
        &mut self,
        schema_name: &str,
        table_name: &str,
        column_limit: usize,
    ) -> ServiceResult<PostgresTableInfo> {
        let _ = quote_column(schema_name)?;
        let _ = quote_column(table_name)?;
        if !(1..=500).contains(&column_limit) {
            return Err(ServiceError::bad_request("Invalid column discovery budget"));
        }
        let limit_i64 = (column_limit + 1) as i64;
        let client = self.require_client()?;
        let rows = match client
            .query(
                "SELECT column_name, data_type, udt_name, is_nullable, numeric_precision, numeric_scale \
                 FROM information_schema.columns WHERE table_schema=$1::text AND table_name=$2::text \
                 ORDER BY ordinal_position LIMIT $3::bigint",
                &[&schema_name, &table_name, &limit_i64],
            )
            .await
        {
            Ok(rows) => rows,
            Err(err) => {
                let mapped = map_pg_error(&err);
                self.rollback_and_reset().await;
                return Err(mapped);
            }
        };
        if rows.is_empty() || rows.len() > column_limit {
            self.rollback_and_reset().await;
            return Err(ServiceError::bad_request(
                "Relation is missing or exceeds the column budget",
            ));
        }
        let mut sources = Vec::with_capacity(rows.len());
        let mut raw_cols = Vec::with_capacity(rows.len());
        for row in rows {
            let name: String = row.try_get(0).map_err(|_| {
                source_read_error("Configured PostgreSQL source could not be read.")
            })?;
            let data_type: Option<String> = row.try_get(1).map_err(|_| {
                source_read_error("Configured PostgreSQL source could not be read.")
            })?;
            let udt_name: Option<String> = row.try_get(2).map_err(|_| {
                source_read_error("Configured PostgreSQL source could not be read.")
            })?;
            let is_nullable: String = row.try_get(3).map_err(|_| {
                source_read_error("Configured PostgreSQL source could not be read.")
            })?;
            let precision: Option<i32> = row.try_get(4).map_err(|_| {
                source_read_error("Configured PostgreSQL source could not be read.")
            })?;
            let scale: Option<i32> = row.try_get(5).map_err(|_| {
                source_read_error("Configured PostgreSQL source could not be read.")
            })?;
            let source = data_type.clone().or(udt_name).unwrap_or_default();
            sources.push(source.clone());
            raw_cols.push((
                name,
                data_type.unwrap_or_default(),
                is_nullable == "YES",
                precision.and_then(|v| u8::try_from(v).ok()),
                scale.and_then(|v| u8::try_from(v).ok()),
                source,
            ));
        }
        let neutral_map = neutral_types(&sources);
        let columns = raw_cols
            .into_iter()
            .map(|(name, source_type, nullable, precision, scale, source)| {
                let neutral_type = neutral_map
                    .get(&source)
                    .cloned()
                    .unwrap_or_else(|| "string".into());
                PostgresColumnInfo {
                    name,
                    neutral_type,
                    source_type,
                    nullable: Some(nullable),
                    precision,
                    scale,
                }
            })
            .collect();
        Ok(PostgresTableInfo {
            schema_name: schema_name.to_owned(),
            name: table_name.to_owned(),
            columns,
        })
    }

    async fn open_stream(
        &mut self,
        sql: &str,
        params: &[PredicateValue],
        _schema: &[PhysicalField],
    ) -> ServiceResult<()> {
        if !sql.starts_with("SELECT ") || sql.contains(';') {
            self.rollback_and_reset().await;
            return Err(ServiceError::bad_request(
                "Only a single SELECT statement may be opened as a cursor.",
            ));
        }
        let declare_sql = format!("DECLARE {EXTRACT_CURSOR_NAME} NO SCROLL CURSOR FOR {sql}");
        let owned_params = build_bound_params(params);
        let param_refs: Vec<&(dyn ToSql + Sync)> = owned_params
            .iter()
            .map(|item| item.as_ref() as &(dyn ToSql + Sync))
            .collect();
        let client = self.require_client()?;
        if let Err(err) = client.execute(&declare_sql, &param_refs).await {
            let mapped = map_pg_error(&err);
            self.rollback_and_reset().await;
            return Err(mapped);
        }
        self.cursor_open = true;
        Ok(())
    }

    async fn fetch_batch(
        &mut self,
        schema: &[PhysicalField],
        timeout_ms: u64,
    ) -> ServiceResult<Option<RecordBatch>> {
        if !self.cursor_open {
            return Ok(None);
        }
        let client = self.require_client()?;
        let timeout = format!("SET LOCAL statement_timeout = {}", timeout_ms.max(1));
        let result = tokio::try_join!(biased;
            client.batch_execute(&timeout),
            client.query_typed(FETCH_BATCH_SQL, &[]),
        );
        let rows = match result {
            Ok(((), rows)) => rows,
            Err(err) => {
                let mapped = map_pg_error(&err);
                self.rollback_and_reset().await;
                return Err(mapped);
            }
        };
        if rows.is_empty() {
            return Ok(None);
        }
        match rows_to_record_batch(&rows, schema) {
            Ok(batch) => Ok(Some(batch)),
            Err(err) => {
                self.rollback_and_reset().await;
                Err(err)
            }
        }
    }

    async fn close(mut self: Box<Self>) {
        self.rollback_and_reset().await;
        drop(self.client.take());
    }
}

pub fn rows_to_record_batch(rows: &[Row], schema: &[PhysicalField]) -> ServiceResult<RecordBatch> {
    let built_schema = Arc::new(arrow_schema(schema)?);
    if let Some(first) = rows.first() {
        if first.columns().len() != schema.len() {
            return Err(ServiceError::bad_request("Source projection changed."));
        }
        for (col, field) in first.columns().iter().zip(schema.iter()) {
            if col.name() != field.name {
                return Err(ServiceError::bad_request("Source projection changed."));
            }
        }
    }
    let mut columns: Vec<ArrayRef> = Vec::with_capacity(schema.len());
    for (col_idx, field) in schema.iter().enumerate() {
        columns.push(pg_column_to_arrow(rows, col_idx, field)?);
    }
    RecordBatch::try_new(built_schema, columns).map_err(ServiceError::internal)
}

pub(crate) fn pg_column_to_arrow(
    rows: &[Row],
    col_idx: usize,
    field: &PhysicalField,
) -> ServiceResult<ArrayRef> {
    match field.physical_type {
        PhysicalType::Boolean => {
            let mut builder = BooleanBuilder::with_capacity(rows.len());
            for row in rows {
                let value: Option<bool> = row.try_get(col_idx).map_err(|_| {
                    source_read_error("Configured PostgreSQL source could not be read.")
                })?;
                match value {
                    Some(flag) => builder.append_value(flag),
                    None if field.nullable => builder.append_null(),
                    None => {
                        return Err(ServiceError::bad_request(format!(
                            "Non-nullable field {:?}",
                            field.name
                        )));
                    }
                }
            }
            Ok(Arc::new(builder.finish()))
        }
        PhysicalType::Int64 => {
            let mut builder = Int64Builder::with_capacity(rows.len());
            for row in rows {
                let col_type = row.columns()[col_idx].type_();
                let value: Option<i64> = if *col_type == Type::INT2 {
                    row.try_get::<_, Option<i16>>(col_idx)
                        .map(|opt| opt.map(i64::from))
                        .map_err(|_| {
                            source_read_error("Configured PostgreSQL source could not be read.")
                        })?
                } else if *col_type == Type::INT4 {
                    row.try_get::<_, Option<i32>>(col_idx)
                        .map(|opt| opt.map(i64::from))
                        .map_err(|_| {
                            source_read_error("Configured PostgreSQL source could not be read.")
                        })?
                } else {
                    row.try_get(col_idx).map_err(|_| {
                        source_read_error("Configured PostgreSQL source could not be read.")
                    })?
                };
                match value {
                    Some(num) => builder.append_value(num),
                    None if field.nullable => builder.append_null(),
                    None => {
                        return Err(ServiceError::bad_request(format!(
                            "Non-nullable field {:?}",
                            field.name
                        )));
                    }
                }
            }
            Ok(Arc::new(builder.finish()))
        }
        PhysicalType::Decimal => {
            let precision = field
                .precision
                .ok_or_else(|| ServiceError::bad_request("Invalid decimal precision/scale"))?;
            let scale = field
                .scale
                .ok_or_else(|| ServiceError::bad_request("Invalid decimal precision/scale"))?;
            let scale_i8 = i8::try_from(scale)
                .map_err(|_| ServiceError::bad_request("Invalid decimal precision/scale"))?;
            let mut builder = Decimal128Builder::with_capacity(rows.len())
                .with_precision_and_scale(precision, scale_i8)
                .map_err(|_| ServiceError::bad_request("Invalid decimal precision/scale"))?;
            for row in rows {
                let value: Option<PgNumeric> = row.try_get(col_idx).map_err(|_| {
                    source_read_error("Configured PostgreSQL source could not be read.")
                })?;
                match value {
                    Some(num) => builder.append_value(num.to_i128(precision, scale)?),
                    None if field.nullable => builder.append_null(),
                    None => {
                        return Err(ServiceError::bad_request(format!(
                            "Non-nullable field {:?}",
                            field.name
                        )));
                    }
                }
            }
            Ok(Arc::new(builder.finish()))
        }
        PhysicalType::String => {
            let mut builder = StringBuilder::with_capacity(rows.len(), rows.len() * 8);
            for row in rows {
                let value: Option<String> = row.try_get(col_idx).map_err(|_| {
                    source_read_error("Configured PostgreSQL source could not be read.")
                })?;
                match value {
                    Some(text) => builder.append_value(text),
                    None if field.nullable => builder.append_null(),
                    None => {
                        return Err(ServiceError::bad_request(format!(
                            "Non-nullable field {:?}",
                            field.name
                        )));
                    }
                }
            }
            Ok(Arc::new(builder.finish()))
        }
        PhysicalType::Date => {
            let mut builder = Date32Builder::with_capacity(rows.len());
            for row in rows {
                let value: Option<PgFiniteDate> = row.try_get(col_idx).map_err(|_| {
                    source_read_error("Configured PostgreSQL source could not be read.")
                })?;
                match value {
                    Some(date) => builder.append_value(date.0),
                    None if field.nullable => builder.append_null(),
                    None => {
                        return Err(ServiceError::bad_request(format!(
                            "Non-nullable field {:?}",
                            field.name
                        )));
                    }
                }
            }
            Ok(Arc::new(builder.finish()))
        }
        PhysicalType::Timestamp => {
            if field.time_unit != Some(TimestampUnit::Us) {
                return Err(ServiceError::bad_request(
                    "Configured extracts require exact types and microsecond timestamps",
                ));
            }
            let aware = field.timezone.as_deref() == Some("UTC");
            let mut builder = TimestampMicrosecondBuilder::with_capacity(rows.len())
                .with_timezone_opt(field.timezone.clone());
            for row in rows {
                let value: Option<i64> = if aware {
                    row.try_get::<_, Option<PgFiniteTimestamptz>>(col_idx)
                        .map(|opt| opt.map(|v| v.0))
                        .map_err(|_| {
                            source_read_error("Configured PostgreSQL source could not be read.")
                        })?
                } else {
                    row.try_get::<_, Option<PgFiniteTimestamp>>(col_idx)
                        .map(|opt| opt.map(|v| v.0))
                        .map_err(|_| {
                            source_read_error("Configured PostgreSQL source could not be read.")
                        })?
                };
                match value {
                    Some(micros) => builder.append_value(micros),
                    None if field.nullable => builder.append_null(),
                    None => {
                        return Err(ServiceError::bad_request(format!(
                            "Non-nullable field {:?}",
                            field.name
                        )));
                    }
                }
            }
            Ok(Arc::new(builder.finish()))
        }
        PhysicalType::Float64 => {
            let mut builder = Float64Builder::with_capacity(rows.len());
            for row in rows {
                let value: Option<f64> = row.try_get(col_idx).map_err(|_| {
                    source_read_error("Configured PostgreSQL source could not be read.")
                })?;
                match value {
                    Some(num) => builder.append_value(num),
                    None if field.nullable => builder.append_null(),
                    None => {
                        return Err(ServiceError::bad_request(format!(
                            "Non-nullable field {:?}",
                            field.name
                        )));
                    }
                }
            }
            Ok(Arc::new(builder.finish()))
        }
    }
}

pub struct PostgresSourceDirectory {
    profiles: BTreeMap<(String, String, String), PostgresSourceProfile>,
    secret_resolver: Arc<dyn SecretResolver>,
    connection_factory: Arc<dyn PostgresConnectionFactory>,
}

impl PostgresSourceDirectory {
    pub fn new(
        profiles: Vec<PostgresSourceProfile>,
        secret_resolver: Arc<dyn SecretResolver>,
        connection_factory: Arc<dyn PostgresConnectionFactory>,
    ) -> ServiceResult<Self> {
        let mut map = BTreeMap::new();
        for profile in profiles {
            profile.validate()?;
            let key = (
                profile.tenant_id.clone(),
                profile.project_id.clone(),
                profile.profile_id.clone(),
            );
            if map.insert(key, profile).is_some() {
                return Err(ServiceError::bad_request(
                    "Duplicate configured PostgreSQL profiles",
                ));
            }
        }
        Ok(Self {
            profiles: map,
            secret_resolver,
            connection_factory,
        })
    }

    pub fn available(
        &self,
        tenant_id: &str,
        project_id: &str,
        principal_id: &str,
    ) -> ServiceResult<Vec<serde_json::Value>> {
        let mut entries = Vec::new();
        for profile in self.profiles.values() {
            if profile.tenant_id == tenant_id
                && profile.project_id == project_id
                && profile.admits(principal_id)
            {
                entries.push(profile.available_entry()?);
            }
        }
        Ok(entries)
    }

    pub fn resolve(
        &self,
        tenant_id: &str,
        project_id: &str,
        principal_id: &str,
        profile_id: &str,
    ) -> ServiceResult<PostgresSourceProfile> {
        let key = (
            tenant_id.to_owned(),
            project_id.to_owned(),
            profile_id.to_owned(),
        );
        let profile = self.profiles.get(&key).ok_or_else(|| {
            ServiceError::new(
                "Configured source is unavailable or not authorized.",
                403,
                "ACCESS_DENIED",
            )
        })?;
        if !profile.admits(principal_id) {
            return Err(ServiceError::new(
                "Configured source is unavailable or not authorized.",
                403,
                "ACCESS_DENIED",
            ));
        }
        Ok(profile.clone())
    }

    pub async fn read(
        &self,
        profile: &PostgresSourceProfile,
        schema: &[PhysicalField],
        max_rows: usize,
        authorize: Arc<dyn AuthorizeGuard>,
        cancel: Arc<dyn CancelGuard>,
    ) -> ServiceResult<TypedTable> {
        if schema != profile.projection.as_slice() {
            return Err(ServiceError::bad_request(
                "Configured source schema changed; create a new source instead.",
            ));
        }
        let started = Instant::now();
        let row_limit = max_rows.min(profile.max_rows);
        let mut bytes_seen = canonical_frames_header_len(schema)?;
        if bytes_seen > profile.max_bytes {
            return Err(budget_error("Source exceeds the import scan byte budget."));
        }

        authorize.authorize().await?;
        check_budget(profile, started, bytes_seen, cancel.as_ref()).await?;

        let password = self
            .secret_resolver
            .resolve(&profile.config.credential_ref)
            .await
            .map_err(|_| {
                ServiceError::new(
                    "secret resolver failed for configured credential reference",
                    502,
                    "CREDENTIAL_RESOLUTION_ERROR",
                )
            })?;
        if password.is_empty() {
            return Err(ServiceError::new(
                "secret resolver returned an unusable secret",
                502,
                "CREDENTIAL_RESOLUTION_ERROR",
            ));
        }

        let mut session = self
            .connection_factory
            .connect(&profile.config, &password)
            .await
            .map_err(|_| source_read_error("Configured PostgreSQL source could not be read."))?;
        drop(password);

        let mut ctx = ExtractContext {
            profile,
            schema,
            row_limit,
            started,
            bytes_seen: &mut bytes_seen,
            authorize: authorize.as_ref(),
            cancel: cancel.as_ref(),
        };
        let outcome = self.read_within_session(session.as_mut(), &mut ctx).await;
        session.close().await;
        outcome
    }

    async fn read_within_session(
        &self,
        session: &mut dyn PostgresExtractSession,
        ctx: &mut ExtractContext<'_>,
    ) -> ServiceResult<TypedTable> {
        let initial_timeout = remaining_timeout_ms(ctx.profile, ctx.started, ctx.cancel).await?;
        session.begin_read_only(initial_timeout).await?;
        ctx.authorize.authorize().await?;
        let table = session
            .discover_relation(&ctx.profile.schema_name, &ctx.profile.table_name, 128)
            .await?;
        ctx.authorize.authorize().await?;
        check_schema_drift(ctx.schema, &table.columns)?;
        check_budget(ctx.profile, ctx.started, *ctx.bytes_seen, ctx.cancel).await?;

        let limit_param = i64::try_from(ctx.row_limit.saturating_add(1)).unwrap_or(i64::MAX);
        let spec = QuerySpec {
            from_datasource: format!("{}.{}", ctx.profile.schema_name, ctx.profile.table_name),
            select: ctx
                .schema
                .iter()
                .map(|field| SelectItem {
                    expression: Expression::field_ref(&field.name),
                    alias: String::new(),
                    as_text: needs_text_cast(field, &table.columns),
                })
                .collect(),
            filters: Vec::new(),
            selections: Vec::new(),
            group_by: false,
            sort_by: Vec::new(),
            limit: Some(limit_param),
        };
        let compiled = compile_query(&spec, Some(limit_param))?;
        let open_timeout = remaining_timeout_ms(ctx.profile, ctx.started, ctx.cancel).await?;
        session.refresh_timeout(open_timeout).await?;
        session
            .open_stream(&compiled.sql, &compiled.params, ctx.schema)
            .await?;

        let expected_names: Vec<&str> =
            ctx.schema.iter().map(|field| field.name.as_str()).collect();
        let mut batches = Vec::new();
        let mut total_rows = 0usize;
        loop {
            ctx.authorize.authorize().await?;
            check_budget(ctx.profile, ctx.started, *ctx.bytes_seen, ctx.cancel).await?;
            let batch_timeout = remaining_timeout_ms(ctx.profile, ctx.started, ctx.cancel).await?;
            let Some(batch) = session.fetch_batch(ctx.schema, batch_timeout).await? else {
                break;
            };
            if batch.num_rows() == 0 {
                break;
            }
            let batch_schema = batch.schema();
            let actual_names: Vec<&str> = batch_schema
                .fields()
                .iter()
                .map(|field| field.name().as_str())
                .collect();
            if actual_names != expected_names {
                return Err(ServiceError::bad_request("Source projection changed."));
            }
            total_rows = total_rows.saturating_add(batch.num_rows());
            if total_rows > ctx.row_limit {
                return Err(budget_error("Source exceeds the import row budget."));
            }
            let batch_bytes = hash_batch_canonical_bytes(ctx.schema, &batch)?;
            *ctx.bytes_seen = ctx.bytes_seen.saturating_add(batch_bytes);
            check_budget(ctx.profile, ctx.started, *ctx.bytes_seen, ctx.cancel).await?;
            ctx.authorize.authorize().await?;
            batches.push(batch);
        }
        check_budget(ctx.profile, ctx.started, *ctx.bytes_seen, ctx.cancel).await?;
        ctx.authorize.authorize().await?;
        let source_id = ctx.profile.source_id()?;
        TypedTable::from_batches(source_id, ctx.schema.to_vec(), batches)
    }
}

async fn check_budget(
    profile: &PostgresSourceProfile,
    started: Instant,
    bytes: usize,
    cancel: &dyn CancelGuard,
) -> ServiceResult<()> {
    if bytes > profile.max_bytes {
        return Err(budget_error("Source exceeds the import scan byte budget."));
    }
    if cancel.is_cancelled().await || started.elapsed().as_secs_f64() > profile.max_seconds {
        return Err(budget_error(
            "Source extraction cancelled or exceeded its time budget.",
        ));
    }
    Ok(())
}

async fn remaining_timeout_ms(
    profile: &PostgresSourceProfile,
    started: Instant,
    cancel: &dyn CancelGuard,
) -> ServiceResult<u64> {
    if cancel.is_cancelled().await {
        return Err(budget_error(
            "Source extraction cancelled or exceeded its time budget.",
        ));
    }
    let remaining = profile.max_seconds - started.elapsed().as_secs_f64();
    if remaining <= 0.0 {
        return Err(budget_error(
            "Source extraction cancelled or exceeded its time budget.",
        ));
    }
    Ok((remaining * 1000.0).max(1.0) as u64)
}

struct ExtractContext<'a> {
    profile: &'a PostgresSourceProfile,
    schema: &'a [PhysicalField],
    row_limit: usize,
    started: Instant,
    bytes_seen: &'a mut usize,
    authorize: &'a dyn AuthorizeGuard,
    cancel: &'a dyn CancelGuard,
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::FutureExt;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn fetch_sends_timeout_and_execute_before_the_first_reply() {
        let (wire, mut server) = tokio::io::duplex(4096);
        server
            .write_all(b"R\0\0\0\x08\0\0\0\0Z\0\0\0\x05I")
            .await
            .unwrap();
        let (client, connection) = Config::new()
            .user("reader")
            .ssl_mode(SslMode::Disable)
            .connect_raw(wire, tokio_postgres::NoTls)
            .await
            .unwrap();
        let mut bytes = [0; 4096];
        let startup = server.read_u32().await.unwrap() as usize;
        server.read_exact(&mut bytes[..startup - 4]).await.unwrap();
        let mut session = TokioPostgresSession::new(client);
        session.in_transaction = true;
        session.cursor_open = true;
        let mut fetch = session.fetch_batch(&[], 73);
        assert!(fetch.as_mut().now_or_never().is_none());
        let mut connection = std::pin::pin!(connection);
        assert!(connection.as_mut().now_or_never().is_none());
        let len = server.read(&mut bytes).now_or_never().unwrap().unwrap();
        let mut frames = &bytes[..len];
        let mut tags = Vec::new();
        while !frames.is_empty() {
            tags.push(frames[0]);
            let size = u32::from_be_bytes(frames[1..5].try_into().unwrap()) as usize;
            frames = &frames[1 + size..];
        }
        assert_eq!(tags, b"QPBDES");
        let request = String::from_utf8_lossy(&bytes[..len]);
        assert!(request.contains("SET LOCAL statement_timeout = 73"));
        assert!(request.contains(FETCH_BATCH_SQL));
    }
}
