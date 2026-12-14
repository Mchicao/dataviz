






BEGIN;

DROP TABLE IF EXISTS workspace_invitations;
DROP INDEX IF EXISTS permission_assignments_resource_idx;
DROP INDEX IF EXISTS role_assignments_resource_idx;
DELETE FROM schema_migrations WHERE version = 21;

COMMIT;
