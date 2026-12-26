mod compile;
mod errors;
mod execution;
mod lifecycle;
mod paths;
mod process;
mod pyjson;
mod snapshot;
mod spec;
mod validate;
mod worker;

pub use compile::{CompiledMotion, compile_motion, snapshot_hash, spec_hash};
pub use snapshot::{
    AnalysisEvidence, AnalysisSnapshot, Freshness, MAX_ROWS, SNAPSHOT_SCHEMA_VERSION, Scalar,
    Timestamp,
};
pub use spec::{
    Format, MAX_SCENES, MOTION_SCHEMA_VERSION, MotionBinding, MotionScene, MotionSpec, SceneKind,
};
pub use worker::{
    Clock, MotionTimeouts, MotionWorker, MotionWorkerOptions, PreparedMotion, RenderApproval,
    SnapshotAuthorizer,
};

#[cfg(test)]
mod execution_tests;
#[cfg(test)]
mod lifecycle_tests;
#[cfg(test)]
mod test_support;
#[cfg(test)]
mod worker_tests;
