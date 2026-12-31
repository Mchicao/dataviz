BEGIN;
SELECT pg_advisory_xact_lock(hashtext('dataviz_schema_migrations'));
DROP TABLE IF EXISTS public.principal_emails;
DELETE FROM public.schema_migrations WHERE version = 33;
COMMIT;
