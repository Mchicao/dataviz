BEGIN;

SELECT pg_advisory_xact_lock(hashtext('dataviz_schema_migrations'));
DROP TABLE IF EXISTS public.enterprise_document_chunks;
DELETE FROM public.schema_migrations WHERE version = 25;

COMMIT;
