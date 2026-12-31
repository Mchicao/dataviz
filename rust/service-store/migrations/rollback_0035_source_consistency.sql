BEGIN;
SET LOCAL lock_timeout = '5s';
SET LOCAL row_security = off;
SELECT pg_advisory_xact_lock(hashtext('dataviz_schema_migrations'));
LOCK TABLE public.authoring_mutations IN ACCESS EXCLUSIVE MODE;
DO $$
BEGIN
    IF (SELECT max(version) FROM public.schema_migrations) IS DISTINCT FROM 35 THEN
        RAISE EXCEPTION 'Rollback requires migration 35 to be the latest version';
    END IF;
    IF EXISTS (SELECT 1 FROM public.authoring_mutations WHERE external_load_result IS NOT NULL) THEN
        RAISE EXCEPTION 'Rollback 35 would discard or invalidate existing data';
    END IF;
END $$;
ALTER TABLE public.authoring_mutations DROP COLUMN IF EXISTS external_load_result;
DELETE FROM public.schema_migrations WHERE version = 35;
COMMIT;
