import type { INavigator } from 'oidc-client-ts';
import { afterEach, expect, test, vi } from 'vitest';
import { parseAuthBootstrap } from '../src/auth/config';
import { createAuthController } from '../src/auth/controller';

const APP = 'https://app.example.test';
const AUTHORITY = 'https://id.example.test/oidc';

const pendingForever = new Promise<{ url: string }>(() => {});

afterEach(() => { vi.unstubAllGlobals(); });

test('re-enables sign-in when Back restores the page from bfcache mid-redirect', async () => {
  vi.stubGlobal('fetch', vi.fn(async () => Response.json({
    issuer: AUTHORITY, authorization_endpoint: `${AUTHORITY}/auth`, token_endpoint: `${AUTHORITY}/token`, jwks_uri: `${AUTHORITY}/jwks`,
  })));
  const navigated: string[] = [];
  const navigator: INavigator = {
    prepare: async () => ({ navigate: ({ url }) => { navigated.push(url); return pendingForever; }, close: () => null }),
    callback: async () => { navigated.push('unexpected-callback'); },
  };
  const config = parseAuthBootstrap({ mode: 'oidc', authority: AUTHORITY, clientId: 'dataviz-spa', resource: 'https://api.example.test' }, APP);
  const controller = createAuthController(config, { stateStorage: window.sessionStorage, redirectNavigator: navigator });
  try {
    void controller.signIn('/app');
    await vi.waitFor(() => expect(navigated).toHaveLength(1));
    expect(controller.getSnapshot()).toMatchObject({ status: 'working', action: 'redirecting' });

    window.dispatchEvent(new PageTransitionEvent('pageshow', { persisted: false }));
    expect(controller.getSnapshot().status).toBe('working');
    window.dispatchEvent(new PageTransitionEvent('pageshow', { persisted: true }));
    expect(controller.getSnapshot()).toMatchObject({ status: 'signed-out', reason: 'initial' });
  } finally {
    controller.dispose();
    window.sessionStorage.clear();
  }
});
