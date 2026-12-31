BEGIN;

SET LOCAL lock_timeout = '5s';
SET LOCAL row_security = off;
SELECT pg_advisory_xact_lock(hashtext('dataviz_schema_migrations'));
LOCK TABLE public.enterprise_source_bindings, public.enterprise_documents IN ACCESS EXCLUSIVE MODE;
DO $$
BEGIN
    IF (SELECT max(version) FROM public.schema_migrations) IS DISTINCT FROM 26 THEN
        RAISE EXCEPTION 'Rollback requires migration 26 to be the latest version';
    END IF;
    IF EXISTS (SELECT 1 FROM public.enterprise_source_bindings)
        OR EXISTS (SELECT 1 FROM public.enterprise_documents WHERE binding_generation IS NOT NULL) THEN
        RAISE EXCEPTION 'Rollback 26 would discard or invalidate existing data';
    END IF;
END $$;
DROP TRIGGER IF EXISTS stamp_enterprise_document_binding ON public.enterprise_documents;
DROP FUNCTION IF EXISTS public.stamp_enterprise_document_binding();
ALTER TABLE public.enterprise_documents DROP COLUMN IF EXISTS binding_generation;
DROP TABLE IF EXISTS public.enterprise_source_bindings;
DELETE FROM public.schema_migrations WHERE version = 26;

COMMIT;
