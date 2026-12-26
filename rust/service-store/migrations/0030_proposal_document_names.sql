BEGIN;

ALTER TABLE agent_proposals DROP CONSTRAINT agent_proposals_doc_id_check;
ALTER TABLE agent_proposals
    ADD CONSTRAINT agent_proposals_doc_id_check
    CHECK (btrim(doc_id) <> '' AND char_length(doc_id) <= 512);

INSERT INTO schema_migrations(version) VALUES (30) ON CONFLICT DO NOTHING;

COMMIT;
