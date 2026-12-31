BEGIN;
SET LOCAL lock_timeout = '5s';
SET LOCAL row_security = off;
SELECT pg_advisory_xact_lock(hashtext('dataviz_schema_migrations'));
LOCK TABLE public.authoring_mutations IN ACCESS EXCLUSIVE MODE;
DO $$
BEGIN
    IF (SELECT max(version) FROM public.schema_migrations) IS DISTINCT FROM 27 THEN
        RAISE EXCEPTION 'Rollback requires migration 27 to be the latest version';
    END IF;
    IF EXISTS (SELECT 1 FROM public.authoring_mutations WHERE preparation IS NOT NULL) THEN
        RAISE EXCEPTION 'Rollback 27 would discard or invalidate existing data';
    END IF;
END $$;
ALTER TABLE public.authoring_mutations DROP COLUMN IF EXISTS preparation;
DELETE FROM public.schema_migrations WHERE version = 27;
COMMIT;
