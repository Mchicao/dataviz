use axum::{
    http::{HeaderValue, header},
    response::Response,
};
use dataviz_service_core::{Permission, Scope, ServiceError, ServiceResult};
use serde_json::json;

use crate::{Endpoint, http::*, router::Context};

const MEDIA_TYPE: &str = "application/zip";
const NEXT_STEP: &str =
    "Unzip it and open the .pbip file. In Power BI Desktop, press Refresh to load the data.";

impl Context {
    pub(crate) async fn power_bi(&self) -> ServiceResult<Response> {
        self.scope(&[Scope::Read])?;
        self.query_keys(&[], "INVALID_POWER_BI_EXPORT")?;
        self.authorize(Permission::Author).await?;
        let slot = self.app.export_slot.clone();
        let permit = slot.try_acquire_owned().map_err(|_| {
            explained(
                429,
                "POWER_BI_EXPORT_BUSY",
                "Another Power BI file is being prepared. Try again in a moment.".into(),
            )
        })?;
        let store = self.app.store.clone();
        let (principal, project, version) = (
            self.p.clone(),
            self.project().to_owned(),
            self.version().to_owned(),
        );
        let include_data = self.endpoint == Endpoint::PowerBiFile;
        let built = tokio::spawn(async move {
            let _permit = permit;
            store
                .power_bi_project(&principal, &project, &version, include_data)
                .await
        })
        .await
        .map_err(ServiceError::internal)??;
        self.unexpired()?;
        self.authorize(Permission::Author).await?;
        if self.endpoint == Endpoint::PowerBi {
            return ok(json!({
                "file_name": built.file_name,
                "media_type": MEDIA_TYPE,
                "api_path": format!(
                    "/api/projects/{}/versions/{}/power-bi/file",
                    self.project(),
                    self.version()
                ),
                "next_step": NEXT_STEP,
                "notices": built.notices,
            }))
            .await;
        }
        let disposition = format!("attachment; filename=\"{}\"", built.file_name);
        let mut file = response(200, built.content, MEDIA_TYPE);
        let headers = file.headers_mut();
        headers.insert(
            header::CONTENT_DISPOSITION,
            HeaderValue::from_str(&disposition).map_err(ServiceError::internal)?,
        );
        headers.insert(
            header::X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        );
        Ok(file)
    }
}
