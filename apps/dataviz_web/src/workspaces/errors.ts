export class WorkspaceApiError extends Error {
  readonly code: string;
  readonly status: number;
  constructor(code: string, status: number) {
    super(code);
    this.name = 'WorkspaceApiError';
    this.code = code;
    this.status = status;
  }
}
