import { expect, test } from 'vitest';
import { createAuthorizedFetch } from './authorizedFetch';

test('scopes keys to a logical write and preserves client-supplied retry identity', async () => {
  const keys: (string | null)[] = [];
  const origin = 'https://app.example.test';
  const request = createAuthorizedFetch({
    appOrigin: origin,
    allowedOrigins: [origin],
    getAccessToken: async () => null,
    onUnauthorized: () => {},
    baseFetch: async (input) => {
      keys.push((input as Request).headers.get('Idempotency-Key'));
      return Response.json({});
    },
  });
  for (const path of ['invitations', 'upload-links', 'uploads', 'bookmarks', 'analysis', 'data-roles', 'analysis/s1/replay']) {
    await request(`/api/projects/test/${path}`, { method: 'POST' });
  }
  expect(keys.every(Boolean)).toBe(true);
  expect(new Set(keys).size).toBe(7);
  await request('/api/projects/test/uploads', { method: 'POST', headers: { 'idempotency-key': 'replay' } });
  await request('/api/projects/test/bookmarks');
  await request('/api/versions/v1/query', { method: 'POST' });
  expect(keys.slice(7)).toEqual(['replay', null, null]);
});
