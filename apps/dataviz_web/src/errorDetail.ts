const MAX_ERROR_DETAIL = 500;

export function errorDetailOf(body: unknown): string | undefined {
  const detail = body && typeof body === 'object' && 'detail' in body ? body.detail : undefined;
  return typeof detail === 'string' && detail.trim() ? detail.trim().slice(0, MAX_ERROR_DETAIL) : undefined;
}
