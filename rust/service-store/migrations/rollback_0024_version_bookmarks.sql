BEGIN;

SELECT pg_advisory_xact_lock(hashtext('dataviz_schema_migrations'));
DROP TABLE IF EXISTS public.version_bookmarks;
DROP FUNCTION IF EXISTS public.guard_version_bookmarks_integrity();
DELETE FROM public.schema_migrations WHERE version = 24;

COMMIT;
