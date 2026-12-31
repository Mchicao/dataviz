BEGIN;
SET LOCAL lock_timeout = '5s';
SET LOCAL statement_timeout = '30s';

ALTER TABLE public.tabular_refresh_schedules ADD COLUMN requested_due_at timestamptz;
ALTER TABLE public.enterprise_refresh_schedules ADD COLUMN requested_due_at timestamptz;

ALTER TABLE public.tabular_refresh_runs
    ADD CONSTRAINT tabular_refresh_runs_generation_slot_key
    UNIQUE (tenant_id, schedule_id, generation, scheduled_for);
ALTER TABLE public.tabular_refresh_runs
    DROP CONSTRAINT tabular_refresh_runs_tenant_id_schedule_id_scheduled_for_key;

INSERT INTO public.schema_migrations(version) VALUES (34);
COMMIT;
