use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use dataviz_service_core::{Job, ServiceResult, SharedObjects};
use serde_json::{Map, Value};

use crate::errors::{JobFailure, unsupported_job_type};
use crate::powerbi_job::{PowerBiDependencies, PowerBiLimits, PowerBiMigrationHandler};
use crate::tableau_job::{TableauDependencies, TableauLimits, TableauMigrationHandler};
use crate::worker::{CheckpointWriter, JobCompletion, JobHandler};

pub const JOB_TYPE_TABLEAU_IMPORT: &str = "TABLEAU_IMPORT";
pub const JOB_TYPE_TABLEAU_TO_PBIP: &str = "TABLEAU_TO_PBIP";
pub const JOB_TYPE_POWER_BI_IMPORT: &str = "POWER_BI_IMPORT";
pub const JOB_TYPE_ENTERPRISE_REFRESH: &str = "ENTERPRISE_REFRESH";

#[derive(Default)]
pub struct JobDispatcher {
    handlers: BTreeMap<String, Arc<dyn JobHandler>>,
}

impl JobDispatcher {
    pub fn register(&mut self, job_type: &str, handler: Arc<dyn JobHandler>) {
        self.handlers.insert(job_type.to_owned(), handler);
    }

    pub fn job_types(&self) -> Vec<&str> {
        self.handlers.keys().map(String::as_str).collect()
    }
}

#[async_trait]
impl JobHandler for JobDispatcher {
    async fn handle(
        &self,
        job: &Job,
        input: &Map<String, Value>,
        checkpoint: &dyn CheckpointWriter,
        resume: Option<&Value>,
    ) -> Result<JobCompletion, JobFailure> {
        match self.handlers.get(&job.job_type) {
            Some(handler) => handler.handle(job, input, checkpoint, resume).await,
            None => Err(unsupported_job_type().into()),
        }
    }
}

pub fn production_handlers(
    objects: &SharedObjects,
    tableau: TableauDependencies,
    powerbi: PowerBiDependencies,
    enterprise_refresh: Option<Arc<dyn JobHandler>>,
) -> ServiceResult<JobDispatcher> {
    let tableau: Arc<dyn JobHandler> = Arc::new(TableauMigrationHandler::new(
        Arc::clone(objects),
        tableau,
        TableauLimits::default(),
    )?);
    let powerbi: Arc<dyn JobHandler> = Arc::new(PowerBiMigrationHandler::new(
        Arc::clone(objects),
        powerbi,
        PowerBiLimits::default(),
    )?);
    let mut dispatcher = JobDispatcher::default();
    dispatcher.register(JOB_TYPE_TABLEAU_IMPORT, Arc::clone(&tableau));
    dispatcher.register(JOB_TYPE_TABLEAU_TO_PBIP, tableau);
    dispatcher.register(JOB_TYPE_POWER_BI_IMPORT, powerbi);
    if let Some(refresh) = enterprise_refresh {
        dispatcher.register(JOB_TYPE_ENTERPRISE_REFRESH, refresh);
    }
    Ok(dispatcher)
}
