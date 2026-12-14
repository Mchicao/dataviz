BEGIN;














CREATE TABLE tabular_refresh_schedules (
    tenant_id text NOT NULL,
    id text NOT NULL,
    project_id text NOT NULL,
    profile_id text NOT NULL CHECK (length(profile_id) BETWEEN 1 AND 128),



    expected_source_id text NOT NULL CHECK (expected_source_id ~ '^pgsrc_[0-9a-f]{64}$'),
    principal_id text NOT NULL CHECK (length(principal_id) BETWEEN 1 AND 200),

    generation text NOT NULL CHECK (length(generation) BETWEEN 1 AND 64),
    interval_seconds integer NOT NULL CHECK (interval_seconds BETWEEN 60 AND 604800),
    missed_run_policy text NOT NULL DEFAULT 'coalesce'
        CHECK (missed_run_policy IN ('coalesce', 'skip')),
    max_attempts integer NOT NULL DEFAULT 3 CHECK (max_attempts BETWEEN 1 AND 5),
    next_due_at timestamptz NOT NULL,
    enabled boolean NOT NULL DEFAULT true,
    last_success_at timestamptz,
    last_success_run_id text,
    last_success_version_id text,
    last_success_rows bigint CHECK (last_success_rows IS NULL OR last_success_rows >= 0),
    last_failure_at timestamptz,
    last_failure_code text CHECK (last_failure_code IS NULL OR length(last_failure_code) <= 64),
    last_failure_message text CHECK (last_failure_message IS NULL OR length(last_failure_message) <= 300),
    created_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, id),
    UNIQUE (tenant_id, project_id, profile_id),
    FOREIGN KEY (tenant_id, project_id) REFERENCES projects(tenant_id, id) ON DELETE CASCADE
);
CREATE INDEX tabular_refresh_due ON tabular_refresh_schedules(tenant_id, next_due_at) WHERE enabled;

CREATE TABLE tabular_refresh_runs (
    tenant_id text NOT NULL,
    id text NOT NULL,
    schedule_id text NOT NULL,
    project_id text NOT NULL,
    profile_id text NOT NULL,
    generation text NOT NULL,


    scheduled_for timestamptz NOT NULL,
    status text NOT NULL
        CHECK (status IN ('pending', 'running', 'succeeded', 'failed', 'cancelled', 'skipped')),
    attempt integer NOT NULL DEFAULT 0 CHECK (attempt >= 0),
    max_attempts integer NOT NULL DEFAULT 3 CHECK (max_attempts BETWEEN 1 AND 5),
    lease_token text,
    lease_expires_at timestamptz,
    next_attempt_at timestamptz NOT NULL DEFAULT now(),
    cancel_requested boolean NOT NULL DEFAULT false,
    draft_version_id text,
    source_rows bigint CHECK (source_rows IS NULL OR source_rows >= 0),
    error_code text CHECK (error_code IS NULL OR length(error_code) <= 64),
    error_message text CHECK (error_message IS NULL OR length(error_message) <= 300),
    created_at timestamptz NOT NULL DEFAULT now(),
    started_at timestamptz,
    finished_at timestamptz,
    PRIMARY KEY (tenant_id, id),
    UNIQUE (tenant_id, schedule_id, scheduled_for),
    FOREIGN KEY (tenant_id, schedule_id)
        REFERENCES tabular_refresh_schedules(tenant_id, id) ON DELETE CASCADE
);


CREATE UNIQUE INDEX tabular_refresh_one_active
    ON tabular_refresh_runs(tenant_id, schedule_id)
    WHERE status IN ('pending', 'running');
CREATE INDEX tabular_refresh_claim
    ON tabular_refresh_runs(tenant_id, next_attempt_at) WHERE status = 'pending';

ALTER TABLE tabular_refresh_schedules ENABLE ROW LEVEL SECURITY;
ALTER TABLE tabular_refresh_schedules FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON tabular_refresh_schedules
    USING (tenant_id=current_setting('app.tenant_id',true))
    WITH CHECK (tenant_id=current_setting('app.tenant_id',true));
ALTER TABLE tabular_refresh_runs ENABLE ROW LEVEL SECURITY;
ALTER TABLE tabular_refresh_runs FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON tabular_refresh_runs
    USING (tenant_id=current_setting('app.tenant_id',true))
    WITH CHECK (tenant_id=current_setting('app.tenant_id',true));

INSERT INTO schema_migrations(version) VALUES (22);
COMMIT;
