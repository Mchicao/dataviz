const MAX_RETURN_PATH = 2048;
const UNSAFE = /[\u0000-\u001F\u007F\\]/;

export interface ReturnPathPolicy {
  readonly appOrigin: string;
  readonly prefixes: readonly string[];
  readonly fallback: string;
}

function underPrefix(pathname: string, prefix: string): boolean {
  return pathname === prefix || pathname.startsWith(`${prefix}/`);
}

export function sanitizeReturnPath(candidate: unknown, policy: ReturnPathPolicy): string {
  if (typeof candidate !== 'string' || candidate.length === 0 || candidate.length > MAX_RETURN_PATH) {return policy.fallback;}
  if (!candidate.startsWith('/') || candidate.startsWith('//') || UNSAFE.test(candidate)) {return policy.fallback;}
  let url: URL;
  try { url = new URL(candidate, policy.appOrigin); } catch { return policy.fallback; }
  if (url.origin !== policy.appOrigin) {return policy.fallback;}
  if (!policy.prefixes.some((prefix) => underPrefix(url.pathname, prefix))) {return policy.fallback;}
  return `${url.pathname}${url.search}${url.hash}`;
}
