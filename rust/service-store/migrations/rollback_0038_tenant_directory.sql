BEGIN;
SET LOCAL lock_timeout = '5s';
SELECT pg_advisory_xact_lock(hashtext('dataviz_schema_migrations'));
DO $$
BEGIN
    IF (SELECT max(version) FROM public.schema_migrations) IS DISTINCT FROM 38 THEN
        RAISE EXCEPTION 'Rollback requires migration 38 to be the latest version';
    END IF;
END $$;
DROP FUNCTION public.active_tenant_ids();
DROP POLICY tenant_directory ON public.tenants;
DELETE FROM public.schema_migrations WHERE version = 38;
COMMIT;
