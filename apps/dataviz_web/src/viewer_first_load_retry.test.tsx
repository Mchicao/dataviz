import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import App from './app';
import type { AuthController, AuthSnapshot } from './auth/controller';
import type { RuntimeFetch, RuntimeResponse } from './runtime/client';
import { RENDER_PLAN_SCHEMA_VERSION, RUNTIME_RESULTS_SCHEMA_VERSION } from './runtime/types';
import SaaSEntry from './saas/SaaSEntry';

const REPORT_PAYLOAD = {
  materialization_token: 'tok-1',
  page_id: 'Sales',
  plan: {
    schema_version: RENDER_PLAN_SCHEMA_VERSION,
    visuals: [
      {
        data_roles: { value: 'measure:Sales' },
        kind: 'card',
        name: 'kpi_sales',
        page: 'Sales',
        query: { from_datasource: 'orders', select: [] },
        title: 'Total Sales',
      },
    ],
  },
  results: {
    schema_version: RUNTIME_RESULTS_SCHEMA_VERSION,
    visuals: {
      kpi_sales: { 'measure:Sales': 4200 },
    },
  },
};

function jsonResponse(body: unknown, status = 200, statusText = status === 200 ? 'OK' : 'Error'): RuntimeResponse {
  return {
    json: async () => body,
    ok: status >= 200 && status < 300,
    status,
    statusText,
  };
}

function deferred<T>() {
  let done!: (value: T) => void;
  let fail!: (reason?: unknown) => void;
  const promise = new Promise<T>((resolve, reject) => {
    done = resolve;
    fail = reject;
  });
  return { promise, reject: fail, resolve: done };
}

function saasController(fetchImpl: RuntimeFetch): AuthController {
  const snapshot: AuthSnapshot = {
    epoch: 1,
    identity: { displayName: 'Viewer', email: null, emailVerifiedClaim: false, issuer: 'https://id.example.test/oidc', subject: 'user-1' },
    status: 'authenticated',
  };
  return {
    completeCallback: async () => ({ ok: true, returnPath: '/app' }),
    config: { apiOrigins: [location.origin], kind: 'oidc', authority: 'https://id.example.test/oidc', callbackPath: '/auth/callback', clientId: 'test', redirectUri: `${location.origin}/auth/callback`, scopes: 'openid' },
    fetch: fetchImpl as unknown as AuthController['fetch'],
    getAccessToken: async () => 'tok',
    getSnapshot: () => snapshot,
    restoreSession: async () => snapshot,
    signIn: async () => {},
    signOut: async () => {},
    subscribe: () => () => {},
  } as unknown as AuthController;
}

beforeEach(() => {
  document.documentElement.lang = 'en';
  window.localStorage.setItem('dataviz-demo-lang', 'en');
  history.replaceState(null, '', '/');
});

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  window.localStorage.clear();
  history.replaceState(null, '', '/');
});

describe('first-load report retry', () => {
  it('offers Retry in the viewer, shows loading while retrying, sends one request, recovers without reload, and preserves focus', async () => {
    const second = deferred<RuntimeResponse>();
    let calls = 0;
    const fetchImpl = vi.fn<RuntimeFetch>(async () => {
      calls += 1;
      if (calls === 1) {return jsonResponse({ error: 'SERVICE_UNAVAILABLE' }, 503, 'Service Unavailable');}
      return second.promise;
    });

    render(<App endpoint="/api/versions/v1/runtime" fetchImpl={fetchImpl} persistBookmarks={false} />);

    const retry = await screen.findByRole('button', { name: 'Retry' });
    expect(screen.getByRole('alert').textContent).toContain('The data service is unavailable');
    expect(calls).toBe(1);

    retry.focus();
    fireEvent.click(retry);
    fireEvent.click(retry);

    await waitFor(() => expect(calls).toBe(2));
    expect(screen.queryByRole('button', { name: 'Retry' })).toBeNull();
    const loading = document.querySelector('.dv-runtime-loading');
    expect(loading?.getAttribute('aria-busy')).toBe('true');
    expect(document.activeElement).toBe(loading);

    second.resolve(jsonResponse(REPORT_PAYLOAD));
    await screen.findByText('Total Sales');
    expect(calls).toBe(2);
    expect(document.activeElement).not.toBe(document.body);
    expect(document.activeElement).toBe(document.querySelector('.dv-page'));
  });

  it('shows Reintentar in Spanish and returns focus to Retry when the retry fails again', async () => {
    document.documentElement.lang = 'es';
    let calls = 0;
    const fetchImpl = vi.fn<RuntimeFetch>(async () => {
      calls += 1;
      if (calls === 1) {throw new TypeError('offline');}
      return jsonResponse({ error: 'BAD_GATEWAY' }, 502, 'Bad Gateway');
    });

    render(<App endpoint="/api/versions/v1/runtime" fetchImpl={fetchImpl} persistBookmarks={false} />);

    const retry = await screen.findByRole('button', { name: 'Reintentar' });
    retry.focus();
    fireEvent.click(retry);

    await waitFor(() => expect(calls).toBe(2));
    const retryAgain = await screen.findByRole('button', { name: 'Reintentar' });
    expect(document.activeElement).toBe(retryAgain);
  });

  it.each([
    [401, 'Sign in again or ask for access to this report.'],
    [403, 'Sign in again or ask for access to this report.'],
    [404, 'The requested version was not found.'],
  ])('does not offer Retry for HTTP %i and keeps the current message', async (status, expectedMessage) => {
    const fetchImpl = vi.fn<RuntimeFetch>(async () => jsonResponse({ error: 'DENIED' }, status));

    render(<App endpoint="/api/versions/v1/runtime" fetchImpl={fetchImpl} persistBookmarks={false} />);

    const alert = await screen.findByRole('alert');
    expect(alert.textContent).toContain(expectedMessage);
    expect(screen.queryByRole('button', { name: /Retry|Reintentar/ })).toBeNull();
  });

  it('does not offer Retry when endpoint and versionId are missing', async () => {
    render(<App persistBookmarks={false} />);
    const alert = await screen.findByRole('alert');
    expect(alert.textContent).toContain('The report version is missing.');
    expect(screen.queryByRole('button', { name: /Retry|Reintentar/ })).toBeNull();
  });

  it('retries a failed first load inside the SaaS viewer and supports switching language', async () => {
    history.replaceState(null, '', '/app/view?version=v1&project=p1');
    let runtimeCalls = 0;
    const second = deferred<RuntimeResponse>();
    const fetchImpl = vi.fn<RuntimeFetch>(async (input) => {
      const url = new URL(input, location.origin);
      if (url.pathname === '/api/projects/p1/access') {
        return jsonResponse({ permissions: ['view'], principal: { id: 'user-1' }, project_name: 'Sales Report', published_version_id: 'v1' });
      }
      if (url.pathname === '/api/versions/v1/runtime') {
        runtimeCalls += 1;
        if (runtimeCalls === 1) {return jsonResponse({ error: 'SERVICE_UNAVAILABLE' }, 503);}
        return second.promise;
      }
      if (url.pathname === '/api/versions/v1/bookmarks') {
        return jsonResponse({ items: [] });
      }
      return jsonResponse({}, 404);
    });

    render(<SaaSEntry controller={saasController(fetchImpl)} />);

    const retry = await screen.findByRole('button', { name: 'Retry' });
    expect(retry.textContent).toBe('Retry');
    fireEvent.change(screen.getByRole('combobox'), { target: { value: 'es' } });
    const reintentar = await screen.findByRole('button', { name: 'Reintentar' });

    reintentar.focus();
    fireEvent.click(reintentar);
    await waitFor(() => expect(runtimeCalls).toBe(2));
    expect(document.querySelector('.dv-runtime-loading')?.getAttribute('aria-busy')).toBe('true');

    second.resolve(jsonResponse(REPORT_PAYLOAD));
    await screen.findByText('Total Sales');
    expect(runtimeCalls).toBe(2);
    expect(document.activeElement).not.toBe(document.body);
  });

  it.each([
    [403, 'Sign in again or ask for access to this report.'],
    [404, 'The requested version was not found.'],
  ])('does not offer Retry in the SaaS viewer for HTTP %i', async (status, expectedMessage) => {
    history.replaceState(null, '', '/app/view?version=v-denied&project=p1');
    const fetchImpl = vi.fn<RuntimeFetch>(async (input) => {
      const url = new URL(input, location.origin);
      if (url.pathname === '/api/projects/p1/access') {
        return jsonResponse({ permissions: ['view'], principal: { id: 'user-1' }, project_name: 'Sales Report' });
      }
      return jsonResponse({ error: 'DENIED' }, status);
    });

    render(<SaaSEntry controller={saasController(fetchImpl)} />);

    const alert = await screen.findByRole('alert');
    expect(alert.textContent).toContain(expectedMessage);
    expect(screen.queryByRole('button', { name: /Retry|Reintentar/ })).toBeNull();
  });
});
