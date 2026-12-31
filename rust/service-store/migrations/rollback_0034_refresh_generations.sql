BEGIN;
SET LOCAL lock_timeout = '5s';
SET LOCAL row_security = off;
SELECT pg_advisory_xact_lock(hashtext('dataviz_schema_migrations'));
LOCK TABLE public.tabular_refresh_runs, public.tabular_refresh_schedules, public.enterprise_refresh_schedules IN ACCESS EXCLUSIVE MODE;
DO $$
BEGIN
    IF (SELECT max(version) FROM public.schema_migrations) IS DISTINCT FROM 34 THEN
        RAISE EXCEPTION 'Rollback requires migration 34 to be the latest version';
    END IF;
    IF EXISTS (SELECT 1 FROM public.tabular_refresh_runs GROUP BY tenant_id, schedule_id, scheduled_for HAVING count(*) > 1)
        OR EXISTS (SELECT 1 FROM public.tabular_refresh_schedules WHERE requested_due_at IS NOT NULL)
        OR EXISTS (SELECT 1 FROM public.enterprise_refresh_schedules WHERE requested_due_at IS NOT NULL) THEN
        RAISE EXCEPTION 'Rollback 34 would discard or invalidate existing data';
    END IF;
END $$;
ALTER TABLE public.tabular_refresh_runs
    ADD CONSTRAINT tabular_refresh_runs_tenant_id_schedule_id_scheduled_for_key
    UNIQUE (tenant_id, schedule_id, scheduled_for);
ALTER TABLE public.tabular_refresh_runs
    DROP CONSTRAINT IF EXISTS tabular_refresh_runs_generation_slot_key;
ALTER TABLE public.tabular_refresh_schedules DROP COLUMN IF EXISTS requested_due_at;
ALTER TABLE public.enterprise_refresh_schedules DROP COLUMN IF EXISTS requested_due_at;
DELETE FROM public.schema_migrations WHERE version = 34;
COMMIT;
