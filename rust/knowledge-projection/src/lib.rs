pub mod canonical;
pub mod plan;
pub mod protocol;

pub use protocol::{Budget, DEFAULT_BUDGET, ProjectionError, error_response};

use crate::canonical::{drop_value_iterative, parse_strict_json};
use crate::plan::plan_projection_with_stats;
use crate::protocol::{BoundedWriter, prescan_json_with_stats};

pub fn handle_request(input: &[u8], budget: &Budget) -> Vec<u8> {
    let stats = match prescan_json_with_stats(input, budget) {
        Ok(stats) => stats,
        Err(err) => return error_response(&err),
    };
    let root = match parse_strict_json(input) {
        Ok(value) => value,
        Err(err) => return error_response(&err),
    };
    let planned = plan_projection_with_stats(&root, budget, stats);
    drop_value_iterative(root);
    let response = match planned {
        Ok(result) => result,
        Err(err) => return error_response(&err),
    };
    let mut writer = BoundedWriter::new(budget.max_output_bytes);
    match serde_json::to_writer(&mut writer, &response) {
        Ok(()) => writer.into_inner(),
        Err(_) if writer.exceeded() => error_response(&ProjectionError::bounds(
            "output_bytes",
            "response exceeds max_output_bytes",
        )),
        Err(_) => error_response(&ProjectionError::invalid(
            "serialization",
            "response serialization failed",
        )),
    }
}
