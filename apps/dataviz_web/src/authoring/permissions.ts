export type AuthoringPermission =
  | 'consume'
  | 'author'
  | 'request_publish'
  | 'publish'
  | 'revert'
  | 'manage_connections';

export const ALL_AUTHORING_PERMISSIONS: readonly AuthoringPermission[] = [
  'consume', 'author', 'request_publish', 'publish', 'revert', 'manage_connections',
] as const;

const AUTHORING_PERMISSION_VALUES: ReadonlySet<string> = new Set<string>(ALL_AUTHORING_PERMISSIONS);

export function parseAuthoringPermissions(value: string | null | undefined): readonly AuthoringPermission[] {
  const tokens = (value ?? '')
    .split(',')
    .map((token) => token.trim().toLowerCase())
    .filter(Boolean);
  const known = [...new Set(tokens.filter((token) => AUTHORING_PERMISSION_VALUES.has(token)))] as AuthoringPermission[];
  return known.length > 0 ? known : ALL_AUTHORING_PERMISSIONS;
}

export function hasAuthoringPermission(
  permissions: readonly AuthoringPermission[],
  permission: AuthoringPermission,
): boolean {
  return permissions.includes(permission);
}
