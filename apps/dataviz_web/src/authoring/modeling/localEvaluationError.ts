export class LocalEvaluationError extends Error {
  constructor(message: string) {
    super(message);
    this.name = 'LocalEvaluationError';
  }
}

export function isLocalEvaluationError(error: unknown): boolean {
  return error instanceof LocalEvaluationError;
}
