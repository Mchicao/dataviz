BEGIN;
SELECT pg_advisory_xact_lock(hashtext('dataviz_schema_migrations'));
ALTER TABLE public.agent_proposals DROP CONSTRAINT IF EXISTS agent_proposals_doc_id_check;
ALTER TABLE public.agent_proposals
    ADD CONSTRAINT agent_proposals_doc_id_check
    CHECK (doc_id ~ '^[A-Za-z0-9_-]{1,128}$') NOT VALID;
DELETE FROM public.schema_migrations WHERE version = 30;
COMMIT;
