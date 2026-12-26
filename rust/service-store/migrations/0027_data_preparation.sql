BEGIN;

ALTER TABLE public.authoring_mutations
    ADD COLUMN preparation jsonb CHECK (
        preparation IS NULL OR (
            jsonb_typeof(preparation) = 'object'
            AND preparation ?& ARRAY['source_id', 'steps']
            AND jsonb_typeof(preparation->'source_id') = 'string'
            AND jsonb_typeof(preparation->'steps') = 'array'
            AND jsonb_array_length(preparation->'steps') <= 64
        )
    );

CREATE INDEX authoring_preparation_lookup ON public.authoring_mutations
    (tenant_id, project_id, created_by, (preparation->>'source_id'), base_version DESC)
    WHERE preparation IS NOT NULL;

INSERT INTO public.schema_migrations(version) VALUES (27);
COMMIT;
