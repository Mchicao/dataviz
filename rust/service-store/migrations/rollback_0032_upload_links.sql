BEGIN;
SELECT pg_advisory_xact_lock(hashtext('dataviz_schema_migrations'));
DROP TABLE IF EXISTS public.upload_links;
DELETE FROM public.schema_migrations WHERE version = 32;
COMMIT;
