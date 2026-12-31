BEGIN;
SET LOCAL lock_timeout = '5s';
SET LOCAL statement_timeout = '30s';
ALTER TABLE public.authoring_mutations ADD COLUMN external_load_result jsonb;
ALTER TABLE public.authoring_mutations ADD CONSTRAINT external_load_shape CHECK (
    external_load_result IS NULL OR (
        jsonb_typeof(external_load_result) = 'object'
        AND external_load_result ?& ARRAY['version','rows','skipped_columns']
        AND jsonb_typeof(external_load_result->'rows') = 'object'
        AND jsonb_typeof(external_load_result->'skipped_columns') = 'object'
        AND (external_load_result->'version'->>'id') IS NOT DISTINCT FROM result_version_id
    )
) NOT VALID;
INSERT INTO public.schema_migrations(version) VALUES (35);
COMMIT;
