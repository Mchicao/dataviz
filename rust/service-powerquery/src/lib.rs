pub mod evaluator;
pub mod hydrate;
pub mod model;
pub mod parquet_io;
pub mod scalar;
pub mod syntax;
pub mod xlsx;

pub use evaluator::{EvaluatorConfig, ExcelQueryEvaluator, ExcelTable};
pub use hydrate::{
    DecodeFailure, EmbeddedMDecoder, HydrateRequest, hydrate_powerbi_datasets,
    hydrate_powerbi_datasets_async, parse_decoder_output,
};
pub use model::{
    DEFAULT_MAX_EXPRESSION_BYTES, DEFAULT_MAX_OUTPUT_BYTES, DatasetColumn, DecodedTable,
    DecoderUnavailable, HydrationLimits, MAX_EXACT_INTEGER, MaterializedDataset, NodeKind,
    PROTOCOL, ParquetDatasetMeta, PowerBIHydration, PowerQueryError, REDACTED, SourceAst,
    SourceNode, SourceStatus, SourceUnavailable, dataset_parquet_filename, format_arrow_type,
};
pub use parquet_io::{BoundTable, write_bound_table};
pub use scalar::{
    Scalar, convert_scalar, ensure_typed_value, parse_iso_timestamp, parse_iso_timestamp_naive,
    parse_iso_timestamp_utc, scalar_order, scalars_equal,
};
pub use syntax::{Expression, SyntaxKind, parse_power_query};
pub use xlsx::{LoadedWorkbook, TableMeta, parse_range_boundaries, validate_table_meta};
