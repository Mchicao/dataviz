BEGIN;

CREATE TABLE public.version_bookmarks (
    tenant_id text NOT NULL REFERENCES public.tenants(id) ON DELETE CASCADE,
    id text NOT NULL CHECK (id ~ '^bm_[0-9a-f]{32}$'),
    project_id text NOT NULL CHECK (
        length(project_id) BETWEEN 1 AND 200
        AND btrim(project_id) = project_id
        AND project_id !~ '[[:cntrl:]]'
    ),
    version_id text NOT NULL CHECK (
        length(version_id) BETWEEN 1 AND 200
        AND btrim(version_id) = version_id
        AND version_id !~ '[[:cntrl:]]'
    ),
    owner_principal_id text NOT NULL CHECK (
        length(owner_principal_id) BETWEEN 1 AND 200
        AND btrim(owner_principal_id) = owner_principal_id
        AND owner_principal_id !~ '[[:cntrl:]]'
    ),
    name text NOT NULL CHECK (
        length(name) BETWEEN 1 AND 120
        AND btrim(name) = name
        AND name !~ '[[:cntrl:]]'
    ),
    description text CHECK (
        description IS NULL
        OR (
            length(description) BETWEEN 1 AND 500
            AND btrim(description) = description
            AND description !~ '[[:cntrl:]]'
        )
    ),
    visibility text NOT NULL DEFAULT 'private' CHECK (visibility IN ('private', 'shared', 'version')),
    shared_with text[] NOT NULL DEFAULT '{}'::text[],
    state jsonb NOT NULL CHECK (
        jsonb_typeof(state) = 'object'
        AND octet_length(state::text) <= 49152
    ),
    created_at timestamptz NOT NULL DEFAULT now(),
    updated_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, id),
    FOREIGN KEY (tenant_id, project_id, version_id)
        REFERENCES public.versions(tenant_id, project_id, id) ON DELETE CASCADE,
    CONSTRAINT version_bookmarks_updated_not_before_created CHECK (updated_at >= created_at),
    CONSTRAINT version_bookmarks_shared_with_1d_no_nulls CHECK (
        (array_ndims(shared_with) IS NULL OR array_ndims(shared_with) = 1)
        AND array_position(shared_with, NULL::text) IS NULL
    ),
    CONSTRAINT version_bookmarks_shared_with_matches_visibility CHECK (
        (visibility = 'shared' AND cardinality(shared_with) BETWEEN 1 AND 50)
        OR (visibility <> 'shared' AND cardinality(shared_with) = 0)
    )
);

CREATE FUNCTION public.guard_version_bookmarks_integrity() RETURNS trigger
LANGUAGE plpgsql
SET search_path = pg_catalog
AS $$
DECLARE
    recipient text;
    distinct_count integer;
BEGIN
    IF TG_OP = 'UPDATE' THEN
        IF NEW.tenant_id IS DISTINCT FROM OLD.tenant_id
           OR NEW.id IS DISTINCT FROM OLD.id
           OR NEW.project_id IS DISTINCT FROM OLD.project_id
           OR NEW.version_id IS DISTINCT FROM OLD.version_id
           OR NEW.owner_principal_id IS DISTINCT FROM OLD.owner_principal_id
           OR NEW.created_at IS DISTINCT FROM OLD.created_at THEN
            RAISE EXCEPTION 'version_bookmarks identity columns are immutable after insert';
        END IF;
    END IF;

    IF array_ndims(NEW.shared_with) IS NOT NULL AND array_ndims(NEW.shared_with) <> 1 THEN
        RAISE EXCEPTION 'version_bookmarks shared_with must be a one-dimensional array';
    END IF;

    IF cardinality(NEW.shared_with) > 0 THEN
        FOREACH recipient IN ARRAY NEW.shared_with LOOP
            IF recipient IS NULL
               OR length(recipient) NOT BETWEEN 1 AND 200
               OR btrim(recipient) <> recipient
               OR recipient ~ '[[:cntrl:]]'
               OR recipient = NEW.owner_principal_id THEN
                RAISE EXCEPTION 'version_bookmarks shared_with contains an invalid recipient';
            END IF;
        END LOOP;

        SELECT count(DISTINCT item) INTO distinct_count
        FROM unnest(NEW.shared_with) AS item;
        IF distinct_count <> cardinality(NEW.shared_with) THEN
            RAISE EXCEPTION 'version_bookmarks shared_with must not contain duplicates';
        END IF;
    END IF;

    RETURN NEW;
END;
$$;

CREATE TRIGGER version_bookmarks_integrity_fence
    BEFORE INSERT OR UPDATE ON public.version_bookmarks
    FOR EACH ROW EXECUTE FUNCTION public.guard_version_bookmarks_integrity();

CREATE INDEX version_bookmarks_version_owner_idx
    ON public.version_bookmarks (tenant_id, version_id, owner_principal_id, updated_at DESC, id DESC);

CREATE INDEX version_bookmarks_version_visibility_idx
    ON public.version_bookmarks (tenant_id, version_id, visibility, updated_at DESC, id DESC);

CREATE INDEX version_bookmarks_shared_with_gin_idx
    ON public.version_bookmarks USING GIN (shared_with)
    WHERE visibility = 'shared';

ALTER TABLE public.version_bookmarks ENABLE ROW LEVEL SECURITY;
ALTER TABLE public.version_bookmarks FORCE ROW LEVEL SECURITY;
CREATE POLICY tenant_isolation ON public.version_bookmarks
    USING (tenant_id = current_setting('app.tenant_id', true))
    WITH CHECK (tenant_id = current_setting('app.tenant_id', true));

DO $$
BEGIN
    IF to_regrole('dataviz_runtime') IS NOT NULL THEN
        GRANT SELECT, INSERT, UPDATE, DELETE ON public.version_bookmarks TO dataviz_runtime;
    END IF;
END $$;

INSERT INTO public.schema_migrations(version) VALUES (24);
COMMIT;
