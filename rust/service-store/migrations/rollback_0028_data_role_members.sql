BEGIN;
SELECT pg_advisory_xact_lock(hashtext('dataviz_schema_migrations'));
DROP TABLE IF EXISTS public.data_role_members;
DELETE FROM public.schema_migrations WHERE version = 28;
COMMIT;
