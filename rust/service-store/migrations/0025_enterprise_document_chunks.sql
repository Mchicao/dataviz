BEGIN;

CREATE TABLE public.enterprise_document_chunks (
    tenant_id text NOT NULL,
    project_id text NOT NULL,
    source_id text NOT NULL,
    document_id text NOT NULL,
    ordinal integer NOT NULL CHECK (ordinal BETWEEN 0 AND 127),
    chunk_id text NOT NULL CHECK (length(chunk_id) = 64),
    start_char integer NOT NULL CHECK (start_char >= 0),
    end_char integer NOT NULL CHECK (end_char BETWEEN start_char AND 100000),
    heading text NOT NULL CHECK (length(heading) <= 200),
    body text NOT NULL CHECK (length(body) = end_char - start_char AND length(body) <= 1600),
    document_checksum text NOT NULL CHECK (length(document_checksum) = 64),
    content_checksum text NOT NULL CHECK (length(content_checksum) = 64),
    token_count integer NOT NULL CHECK (token_count >= 0),
    search_vector tsvector NOT NULL,
    embedding bytea,
    embedding_model text,
    embedding_dim integer CHECK (embedding_dim > 0),
    PRIMARY KEY (tenant_id, project_id, source_id, document_id, ordinal),
    FOREIGN KEY (tenant_id, project_id, source_id, document_id)
        REFERENCES public.enterprise_documents(tenant_id, project_id, source_id, document_id)
        ON DELETE CASCADE
);

CREATE INDEX enterprise_document_chunks_search_idx
    ON public.enterprise_document_chunks USING gin (search_vector);

ALTER TABLE public.enterprise_document_chunks ENABLE ROW LEVEL SECURITY;
ALTER TABLE public.enterprise_document_chunks FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON public.enterprise_document_chunks
    USING (tenant_id = current_setting('app.tenant_id', true))
    WITH CHECK (tenant_id = current_setting('app.tenant_id', true));

DO $$
BEGIN
    IF to_regrole('dataviz_runtime') IS NOT NULL THEN
        GRANT SELECT, INSERT, UPDATE, DELETE ON public.enterprise_document_chunks TO dataviz_runtime;
    END IF;
END $$;

INSERT INTO public.schema_migrations(version) VALUES (25);
COMMIT;
