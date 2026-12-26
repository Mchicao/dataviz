BEGIN;
SELECT pg_advisory_xact_lock(hashtext('dataviz_schema_migrations'));
ALTER TABLE public.authoring_mutations DROP COLUMN IF EXISTS preparation;
DELETE FROM public.schema_migrations WHERE version = 27;
COMMIT;
