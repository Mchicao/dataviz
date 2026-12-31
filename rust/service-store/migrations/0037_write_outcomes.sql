BEGIN;
SET LOCAL lock_timeout = '5s';
SET LOCAL statement_timeout = '60s';

ALTER TABLE public.jobs VALIDATE CONSTRAINT jobs_state_consistent;
ALTER TABLE public.tabular_refresh_runs VALIDATE CONSTRAINT refresh_state_consistent;
ALTER TABLE public.upload_links VALIDATE CONSTRAINT consumed_link_unclaimed;
ALTER TABLE public.authoring_mutations VALIDATE CONSTRAINT external_load_shape;

ALTER TABLE public.write_receipts
    ADD COLUMN state text NOT NULL DEFAULT 'uncertain',
    ADD COLUMN attempt bigint NOT NULL DEFAULT 1,
    ADD COLUMN updated_at timestamptz NOT NULL DEFAULT now(),
    ADD CONSTRAINT write_receipt_state CHECK (
        state IN ('pending', 'completed', 'uncertain', 'retryable') AND attempt > 0
    ) NOT VALID;
DO $$
BEGIN
    IF to_regrole('dataviz_runtime') IS NOT NULL THEN
        GRANT UPDATE(state,attempt,updated_at) ON public.write_receipts TO dataviz_runtime;
    END IF;
END $$;

INSERT INTO public.schema_migrations(version, minimum_reader, sha256)
    VALUES (37, 36, current_setting('dataviz.migration_sha256', true));
COMMIT;
