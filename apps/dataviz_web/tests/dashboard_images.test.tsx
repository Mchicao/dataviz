import React from 'react';
import { cleanup, fireEvent, render, screen } from '@testing-library/react';
import { afterEach, expect, test, vi } from 'vitest';
import { fetchDashboardImage } from '../src/runtime/dashboardImage';
import { App } from '../src/app';
import { renderPlan } from '../src/visuals/base/registry';

const digest = 'a'.repeat(64);
const endpoint = '/api/versions/v1/runtime';
const mime = 'image/svg+xml';
const blob = new Blob(['<svg xmlns="http://www.w3.org/2000/svg"/>'], { type: mime });
const image = { sha256: digest, content_type: mime, fit: 'cover', alt: 'Store logo', href: 'https://example.org/' };
const payload = {
  plan: { schema_version: '2.1.0', metadata: { origin: 'power_bi' }, visuals: [{ name: 'logo', kind: 'image', image }] },
  results: { schema_version: '2.0.0', visuals: { logo: { status: 'data_unavailable' } } },
};
const response = { ok: true, status: 200, statusText: 'OK', json: async () => payload, blob: async () => blob };

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

test('loads an authenticated layout-only image, follows fit and releases the blob', async () => {
  const revoke = vi.fn();
  const OriginalURL = URL;
  vi.stubGlobal('URL', class extends OriginalURL {
    static createObjectURL = () => 'blob:store';
    static revokeObjectURL = revoke;
  });
  const fetchImpl = vi.fn(async () => response);
  const options = { endpoint, authToken: 'test', fetchImpl };
  const view = render(<App {...options} />);
  const img = await screen.findByRole('img', { name: 'Store logo' });
  expect(img.style.objectFit).toBe('cover');
  expect(img.getAttribute('src')).toBe('blob:store');
  expect(img.closest('a')?.rel).toContain('noopener');
  expect(fetchImpl).toHaveBeenLastCalledWith(`/api/versions/v1/images/${digest}`,
    expect.objectContaining({ headers: { Accept: mime, Authorization: 'Bearer test' }, redirect: 'error' }));
  fireEvent.error(img);
  expect(screen.getByRole('link').textContent).toContain('Store logo');
  expect(screen.getByRole('note').textContent).toMatch(/imagen|image/i);
  view.unmount();
  expect(revoke).toHaveBeenCalledWith('blob:store');
});

test('leaves an ordinary safe link for web zones, rejects active URLs and shows a missing message', () => {
  const item = (href: string) => renderPlan({ schema_version: '2.1.0',
    visuals: [{ name: 'web', kind: 'image', image: { href, alt: 'Visit' } }] })[0];
  const view = render(item('https://example.org/'));
  expect(screen.getByRole('link').getAttribute('href')).toBe('https://example.org/');
  view.rerender(item('javascript:alert(1)'));
  expect(screen.queryByRole('link')).toBeNull();
  expect(screen.getByRole('note').textContent).toMatch(/imagen|image/i);
});

test('restricts auth to trusted API origins and resolves local image sidecars', async () => {
  const fetchImpl = vi.fn(async () => response);
  await expect(fetchDashboardImage({ fetchImpl, authToken: 'test', endpoint: `https://elsewhere.invalid${endpoint}` }, digest, mime)).rejects.toThrow();
  await expect(fetchDashboardImage({ fetchImpl, endpoint }, '../bad', mime)).rejects.toThrow();
  expect(fetchImpl).not.toHaveBeenCalled();
  await fetchDashboardImage({ fetchImpl, endpoint: '/bundle/runtime.json' }, digest, mime);
  expect(fetchImpl).toHaveBeenCalledWith(`/bundle/images/${digest}`, expect.anything());
});
