BEGIN;

CREATE FUNCTION public.notify_dataviz_jobs() RETURNS trigger
LANGUAGE plpgsql
SET search_path = pg_catalog
AS $$
BEGIN
    IF octet_length(NEW.tenant_id) < 8000 THEN
        PERFORM pg_notify('dataviz_jobs', NEW.tenant_id);
    END IF;
    RETURN NULL;
END;
$$;

CREATE TRIGGER jobs_notify_insert
AFTER INSERT ON public.jobs
FOR EACH ROW EXECUTE FUNCTION public.notify_dataviz_jobs();

CREATE TRIGGER jobs_notify_claimable
AFTER UPDATE ON public.jobs
FOR EACH ROW WHEN (
    (OLD.status = 'RUNNING' AND NEW.status <> 'RUNNING')
    OR (
        NEW.status = 'PENDING' AND NEW.attempt < NEW.max_attempts
        AND (OLD.status <> 'PENDING' OR OLD.attempt >= OLD.max_attempts
             OR OLD.tenant_id <> NEW.tenant_id)
    )
)
EXECUTE FUNCTION public.notify_dataviz_jobs();

INSERT INTO public.schema_migrations(version) VALUES (23);
COMMIT;
