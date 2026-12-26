BEGIN;

SELECT pg_advisory_xact_lock(hashtext('dataviz_schema_migrations'));
DROP TRIGGER IF EXISTS stamp_enterprise_document_binding ON public.enterprise_documents;
DROP FUNCTION IF EXISTS public.stamp_enterprise_document_binding();
ALTER TABLE public.enterprise_documents DROP COLUMN IF EXISTS binding_generation;
DROP TABLE IF EXISTS public.enterprise_source_bindings;
DELETE FROM public.schema_migrations WHERE version = 26;

COMMIT;
