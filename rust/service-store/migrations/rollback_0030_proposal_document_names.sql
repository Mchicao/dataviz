BEGIN;
SET LOCAL lock_timeout = '5s';
SET LOCAL row_security = off;
SELECT pg_advisory_xact_lock(hashtext('dataviz_schema_migrations'));
LOCK TABLE public.agent_proposals IN ACCESS EXCLUSIVE MODE;
DO $$
BEGIN
    IF (SELECT max(version) FROM public.schema_migrations) IS DISTINCT FROM 30 THEN
        RAISE EXCEPTION 'Rollback requires migration 30 to be the latest version';
    END IF;
    IF EXISTS (SELECT 1 FROM public.agent_proposals WHERE doc_id !~ '^[A-Za-z0-9_-]{1,128}$') THEN
        RAISE EXCEPTION 'Rollback 30 would discard or invalidate existing data';
    END IF;
END $$;
ALTER TABLE public.agent_proposals DROP CONSTRAINT IF EXISTS agent_proposals_doc_id_check;
ALTER TABLE public.agent_proposals
    ADD CONSTRAINT agent_proposals_doc_id_check
    CHECK (doc_id ~ '^[A-Za-z0-9_-]{1,128}$') NOT VALID;
DELETE FROM public.schema_migrations WHERE version = 30;
COMMIT;
