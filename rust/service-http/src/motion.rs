use crate::{AnalysisService, Endpoint::*, MotionWorker, http::*, router::Context};
use axum::{
    body::Body,
    http::{HeaderValue, Method, header},
    response::Response,
};
use dataviz_service_core::{Permission, Principal, Scope, ServiceError, ServiceResult};
use serde_json::{Value, json};
use uuid::Uuid;

const BAD: &str = "INVALID_MOTION_REQUEST";

fn motion_error(e: ServiceError) -> ServiceError {
    match e.code.as_str() {
        "MOTION_UNAVAILABLE" | "MOTION_DEPENDENCY_UNAVAILABLE" | "IO_ERROR" => {
            unavailable("MOTION_DEPENDENCY_UNAVAILABLE")
        }
        "PERMISSION_DENIED" => ServiceError::access_denied(),
        _ => bad_input(e, BAD),
    }
}

fn draft(snapshot: Value, digest: String) -> ServiceResult<Value> {
    let bad = || invalid(BAD);
    let mut scenes = Vec::new();
    let evidence = &snapshot["evidence"][0]["evidence_id"];
    if !text(evidence, 1, 256) || !text(&snapshot["snapshot_id"], 1, 256) {
        return Err(bad());
    }
    'rows: for (row, item) in snapshot["rows"]
        .as_array()
        .ok_or_else(bad)?
        .iter()
        .enumerate()
    {
        for (column, value) in item.as_object().ok_or_else(bad)? {
            if !value.is_number() {
                continue;
            }
            if column.is_empty() || column.chars().count() > 256 || row > 9999 {
                return Err(bad());
            }
            scenes.push(json!({"scene_id":format!("scene_{}",scenes.len()),"kind":"metric","title":column.chars().take(80).collect::<String>(),"annotation":"","duration_seconds":4.0,"binding":{"row":row,"column":column,"evidence_id":evidence},"bar_maximum":null}));
            if scenes.len() == 15 {
                break 'rows;
            }
        }
    }
    if scenes.is_empty() {
        return Err(bad());
    }
    Ok(
        json!({"spec":{"schema_version":"1.0.0","motion_id":format!("motion_{}",Uuid::new_v4().simple()),"snapshot_id":snapshot["snapshot_id"],"snapshot_hash":digest,"title":"Análisis DataVIZ","format":"landscape","fps":30,"background":"#111827","foreground":"#f8fafc","accent":"#38bdf8","audio":null,"scenes":scenes}}),
    )
}

impl Context {
    pub(crate) async fn motion(&self, body: Body) -> ServiceResult<Response> {
        let analysis = self.app.analysis.as_deref().ok_or_else(denied)?;
        analysis.authorize(&self.p, self.project()).await?;
        let worker = self
            .app
            .motion_worker
            .as_deref()
            .ok_or_else(|| unavailable("MOTION_UNAVAILABLE"))?;
        self.motion_request(body, analysis, worker)
            .await
            .map_err(motion_error)
    }

    async fn motion_job(
        &self,
        analysis: &dyn AnalysisService,
        worker: &dyn MotionWorker,
        id: &str,
    ) -> ServiceResult<Value> {
        let snapshot = worker.get_snapshot(id, &self.p).await?;
        if snapshot["project_id"] != self.project()
            || snapshot["tenant_id"] != self.p.tenant_id.as_str()
        {
            return Err(denied());
        }
        let mut metadata = worker.metadata(id, &self.p).await?;
        if metadata["principal_id"] != self.p.id.as_str() {
            return Err(denied());
        }
        let snapshot_id = snapshot["snapshot_id"].as_str().ok_or_else(denied)?;
        let stored = analysis
            .get_snapshot(&self.p, self.project(), snapshot_id)
            .await?;
        analysis.validate_snapshot(&self.p, &snapshot).await?;
        if worker.snapshot_hash(&stored)? != worker.snapshot_hash(&snapshot)? {
            return Err(denied());
        }
        if metadata["status"] == "completed" && metadata["render_verified"] == true {
            metadata["output_url"] = json!(format!(
                "/api/projects/{}/motion/{id}/video",
                self.project()
            ));
        }
        Ok(metadata)
    }

    async fn motion_request(
        &self,
        body: Body,
        analysis: &dyn AnalysisService,
        worker: &dyn MotionWorker,
    ) -> ServiceResult<Response> {
        let post = self.method == Method::POST;
        if post {
            self.scope(&[Scope::Write])?;
        }
        let action = match self.endpoint {
            Motion => "prepare",
            MotionDraft => "draft",
            MotionJob => "status",
            _ => self.id("action"),
        };
        if post || action == "review" {
            let resource = analysis.authorize(&self.p, self.project()).await?;
            self.app
                .authorization
                .authorize(&self.p, Permission::Author, &resource)
                .await?;
        }
        let mut input = if post {
            self.json(body, BAD).await?
        } else {
            json!({})
        };
        let bad = || invalid(BAD);
        if !input.is_object() {
            return Err(bad());
        }
        if matches!(self.endpoint, Motion | MotionDraft) {
            if !fields(&input, &["snapshot_id", "spec"])
                || (input.get("spec").is_some() != (self.endpoint == Motion))
            {
                return Err(bad());
            }
            let snapshot_id = input["snapshot_id"].as_str().ok_or_else(bad)?;
            let snapshot = analysis
                .get_snapshot(&self.p, self.project(), snapshot_id)
                .await?;
            if snapshot["project_id"] != self.project()
                || snapshot["tenant_id"] != self.p.tenant_id.as_str()
                || snapshot["snapshot_id"] != snapshot_id
            {
                return Err(denied());
            }
            if self.endpoint == MotionDraft {
                let digest = worker.snapshot_hash(&snapshot)?;
                return ok(blocking(move || draft(snapshot, digest)).await?).await;
            }
            if !input["spec"].is_object() || input["spec"]["snapshot_id"] != snapshot_id {
                return Err(bad());
            }
            analysis.validate_snapshot(&self.p, &snapshot).await?;
            let id = worker
                .prepare(input["spec"].take(), snapshot, &self.p)
                .await?;
            return ok(self.motion_job(analysis, worker, &id).await?).await;
        }
        let id = self.id("job_id");
        let job = self.motion_job(analysis, worker, id).await?;
        if !post {
            return match action {
                "review" => ok(json!({"job":job,"spec":worker.get_spec(id, &self.p).await?})).await,
                "video" => {
                    let mut res = response(200, worker.get_output(id, &self.p).await?, "video/mp4");
                    res.headers_mut().insert(
                        header::CONTENT_DISPOSITION,
                        HeaderValue::from_static("attachment; filename=\"dataviz.mp4\""),
                    );
                    Ok(res)
                }
                "captions" => Ok(response(
                    200,
                    worker.get_captions(id, &self.p).await?,
                    "text/vtt; charset=utf-8",
                )),
                "status" => ok(job).await,
                _ => Err(bad()),
            };
        }
        if !fields(&input, &["spec_hash"])
            || !input["spec_hash"].is_string()
            || input["spec_hash"] != job["spec_hash"]
        {
            return Err(bad());
        }
        let result_id = match action {
            "render" => {
                if job["status"] != "prepared" {
                    return Err(bad());
                }
                self.start_motion(id).await?;
                id.to_owned()
            }
            "cancel" => {
                worker.cancel(id, &self.p).await?;
                id.to_owned()
            }
            "retry" => worker.retry(id, &self.p).await?,
            _ => return Err(bad()),
        };
        ok(self.motion_job(analysis, worker, &result_id).await?).await
    }

    async fn start_motion(&self, id: &str) -> ServiceResult<()> {
        let app = self.app.clone();
        let worker = app
            .motion_worker
            .clone()
            .ok_or_else(|| unavailable("MOTION_UNAVAILABLE"))?;
        let principal: Principal = self.p.clone();
        let id = id.to_owned();
        tokio::spawn(async move {
            let mut jobs = app.motion_jobs.lock().await;
            if jobs.contains(&id) {
                return Err(invalid(BAD));
            }
            worker.claim(&id, &principal).await?;
            jobs.insert(id.clone());
            drop(jobs);
            tokio::spawn(async move {
                if let Ok(_permit) = app.motion_slots.acquire().await
                    && worker.execute(&id, true, &principal, &id).await.is_err()
                {
                    tracing::info!("motion_execution_stopped");
                }
                if worker.release_claim(&id, &principal).await.is_err() {
                    tracing::warn!("motion_claim_release_failed");
                }
                app.motion_jobs.lock().await.remove(&id);
            });
            Ok(())
        })
        .await
        .map_err(ServiceError::internal)?
    }
}
