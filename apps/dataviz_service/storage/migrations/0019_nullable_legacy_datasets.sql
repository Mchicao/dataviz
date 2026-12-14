BEGIN;



ALTER TABLE versions ALTER COLUMN datasets DROP NOT NULL;

INSERT INTO schema_migrations(version) VALUES (19);
COMMIT;
