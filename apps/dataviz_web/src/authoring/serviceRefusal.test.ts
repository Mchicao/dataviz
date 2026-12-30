import { afterEach, describe, expect, it } from 'vitest';
import { describeServiceRefusal, serviceCodeOf } from './serviceRefusal';

afterEach(() => { document.documentElement.lang = ''; });

describe('service refusal', () => {
  it.each(['en', 'es'])('explains every authoring refusal in %s without its code', (lang) => {
    document.documentElement.lang = lang;
    for (const [task, status, code] of [
      ['save', 400, 'INVALID_AUTHORING_REQUEST'], ['save', 413, 'REQUEST_BODY_TOO_LARGE'], ['save', 401, 'OIDC_TOKEN_INVALID'],
      ['save', 403, 'SEMANTIC_RLS_FORBIDDEN'], ['publish', 409, 'PUBLICATION_CONFLICT'], ['publish', 503, 'PUBLICATION_UNAVAILABLE'],
      ['publish', 429, 'QUOTA_EXCEEDED'], ['save', 502, ''], ['publish', 422, 'SOMETHING_NEW'], ['publish', 403, ''],
    ] as const) {
      const refusal = describeServiceRefusal(task, status, code);
      expect(refusal.reason).not.toMatch(/HTTP|\b\d{3}\b|[A-Z_]{4,}/);
      expect(refusal.reason.length).toBeGreaterThan(20);
    }
    expect(describeServiceRefusal('save', 400, 'INVALID_AUTHORING_REQUEST')).toMatchObject({ retry: false, showsDetail: true });
    expect(describeServiceRefusal('save', 413, 'REQUEST_BODY_TOO_LARGE').retry).toBe(false);
    expect(describeServiceRefusal('publish', 409, 'PUBLICATION_CONFLICT').retry).toBe(false);
    expect(describeServiceRefusal('save', 500, 'INTERNAL_SERVER_ERROR')).toMatchObject({ retry: true, showsDetail: false });
    expect(describeServiceRefusal('save', 403, '')).toEqual(describeServiceRefusal('save', 403, 'ACCESS_DENIED'));
    expect(serviceCodeOf({ error: { message: 'x' } })).toBe('');
    expect(serviceCodeOf({ error: 'ACCESS_DENIED' })).toBe('ACCESS_DENIED');
  });
});
