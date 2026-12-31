BEGIN;

SET LOCAL lock_timeout = '5s';
SET LOCAL row_security = off;
SELECT pg_advisory_xact_lock(hashtext('dataviz_schema_migrations'));
LOCK TABLE public.version_bookmarks IN ACCESS EXCLUSIVE MODE;
DO $$
BEGIN
    IF (SELECT max(version) FROM public.schema_migrations) IS DISTINCT FROM 24 THEN
        RAISE EXCEPTION 'Rollback requires migration 24 to be the latest version';
    END IF;
    IF EXISTS (SELECT 1 FROM public.version_bookmarks) THEN
        RAISE EXCEPTION 'Rollback 24 would discard or invalidate existing data';
    END IF;
END $$;
DROP TABLE IF EXISTS public.version_bookmarks;
DROP FUNCTION IF EXISTS public.guard_version_bookmarks_integrity();
DELETE FROM public.schema_migrations WHERE version = 24;

COMMIT;
