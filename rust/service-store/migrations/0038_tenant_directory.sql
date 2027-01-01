BEGIN;
SET LOCAL lock_timeout = '5s';
SET LOCAL statement_timeout = '60s';

CREATE POLICY tenant_directory ON public.tenants FOR SELECT TO CURRENT_USER
    USING (status = 'active' AND current_setting('app.tenant_directory', true) = 'on');

CREATE FUNCTION public.active_tenant_ids() RETURNS SETOF text
    LANGUAGE plpgsql SECURITY DEFINER
    SET search_path = pg_catalog
    AS $$
BEGIN
    PERFORM set_config('app.tenant_directory', 'on', true);
    RETURN QUERY SELECT id FROM public.tenants WHERE status = 'active' ORDER BY id;
    PERFORM set_config('app.tenant_directory', '', true);
END $$;
REVOKE ALL ON FUNCTION public.active_tenant_ids() FROM PUBLIC;
DO $$
BEGIN
    IF to_regrole('dataviz_runtime') IS NOT NULL THEN
        GRANT EXECUTE ON FUNCTION public.active_tenant_ids() TO dataviz_runtime;
    END IF;
END $$;

INSERT INTO public.schema_migrations(version, minimum_reader, sha256)
    VALUES (38, 36, current_setting('dataviz.migration_sha256', true));
COMMIT;
