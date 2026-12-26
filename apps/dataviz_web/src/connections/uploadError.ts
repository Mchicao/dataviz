export class UploadError extends Error {
  override readonly name = 'UploadError';
  readonly code: string;
  readonly status: number;
  constructor(code: string, status = 0, message = '') { super(message); this.code = code; this.status = status; }
}

const FILE_PROBLEMS: ReadonlySet<string> = new Set([
  'FILE_UNREADABLE', 'INVALID_MIGRATION_INPUT', 'PBIX_EXTRACTION_FAILED', 'REQUEST_BODY_TOO_LARGE', 'SOURCE_SECURITY_POLICY_UNSUPPORTED',
  'UPLOAD_CONTENT_INVALID', 'UPLOAD_EMPTY', 'UPLOAD_NAME_INVALID', 'UPLOAD_TYPE_UNSUPPORTED',
]);

export function rejectsFile(code: string): boolean { return FILE_PROBLEMS.has(code); }

export function uploadError(error: unknown): UploadError {
  if (error instanceof UploadError) { return error; }
  return new UploadError(error instanceof Error && error.name === 'AuthenticationRequiredError' ? 'OIDC_TOKEN_INVALID' : 'NETWORK');
}
