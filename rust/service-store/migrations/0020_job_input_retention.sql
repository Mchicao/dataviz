BEGIN;


ALTER TABLE jobs ADD COLUMN input_sha256 text
    CONSTRAINT jobs_input_sha256_check
    CHECK (input_sha256 IS NULL OR input_sha256 ~ '^[0-9a-f]{64}$');

INSERT INTO schema_migrations(version) VALUES (20);
COMMIT;
