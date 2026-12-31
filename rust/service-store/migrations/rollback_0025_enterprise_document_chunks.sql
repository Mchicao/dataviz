BEGIN;

SET LOCAL lock_timeout = '5s';
SET LOCAL row_security = off;
SELECT pg_advisory_xact_lock(hashtext('dataviz_schema_migrations'));
LOCK TABLE public.enterprise_document_chunks IN ACCESS EXCLUSIVE MODE;
DO $$
BEGIN
    IF (SELECT max(version) FROM public.schema_migrations) IS DISTINCT FROM 25 THEN
        RAISE EXCEPTION 'Rollback requires migration 25 to be the latest version';
    END IF;
    IF EXISTS (SELECT 1 FROM public.enterprise_document_chunks) THEN
        RAISE EXCEPTION 'Rollback 25 would discard or invalidate existing data';
    END IF;
END $$;
DROP TABLE IF EXISTS public.enterprise_document_chunks;
DELETE FROM public.schema_migrations WHERE version = 25;

COMMIT;
