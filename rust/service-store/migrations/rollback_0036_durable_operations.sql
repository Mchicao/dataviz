BEGIN;
SET LOCAL lock_timeout = '5s';
SET LOCAL row_security = off;
SELECT pg_advisory_xact_lock(hashtext('dataviz_schema_migrations'));
LOCK TABLE public.write_receipts, public.pending_source_observations IN ACCESS EXCLUSIVE MODE;
DO $$
BEGIN
    IF (SELECT max(version) FROM public.schema_migrations) IS DISTINCT FROM 36 THEN
        RAISE EXCEPTION 'Rollback requires migration 36 to be the latest version';
    END IF;
    IF EXISTS (SELECT 1 FROM public.write_receipts)
        OR EXISTS (SELECT 1 FROM public.pending_source_observations) THEN
        RAISE EXCEPTION 'Rollback 36 would discard or invalidate existing data';
    END IF;
END $$;
DROP TABLE public.pending_source_observations, public.write_receipts;
ALTER TABLE public.upload_links DROP CONSTRAINT consumed_link_unclaimed;
ALTER TABLE public.tabular_refresh_runs DROP CONSTRAINT refresh_state_consistent;
ALTER TABLE public.jobs DROP CONSTRAINT jobs_state_consistent;
ALTER TABLE public.schema_migrations DROP COLUMN minimum_reader;
DELETE FROM public.schema_migrations WHERE version = 36;
COMMIT;
