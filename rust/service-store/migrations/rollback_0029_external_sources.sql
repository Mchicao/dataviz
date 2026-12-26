BEGIN;
SELECT pg_advisory_xact_lock(hashtext('dataviz_schema_migrations'));
DROP TABLE IF EXISTS public.external_source_credentials;
DROP TABLE IF EXISTS public.external_sources;
DELETE FROM public.schema_migrations WHERE version = 29;
COMMIT;
