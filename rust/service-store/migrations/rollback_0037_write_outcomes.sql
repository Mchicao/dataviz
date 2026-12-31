BEGIN;
SET LOCAL lock_timeout = '5s';
SELECT pg_advisory_xact_lock(hashtext('dataviz_schema_migrations'));
DO $$
BEGIN
    IF (SELECT max(version) FROM public.schema_migrations) IS DISTINCT FROM 37 THEN
        RAISE EXCEPTION 'Rollback requires migration 37 to be the latest version';
    END IF;
    IF (SELECT minimum_reader FROM public.schema_migrations WHERE version = 37) IS DISTINCT FROM 36 THEN
        RAISE EXCEPTION 'Release 36 is not compatible with this database';
    END IF;
    RAISE NOTICE 'Use release 36 with the expanded schema. All write receipts are retained.';
END $$;
COMMIT;
