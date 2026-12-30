import { StrictMode } from 'react';
import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { AuthCallbackPage, AuthProvider, RequireAuth, SignOutButton, useAuth } from '../src/auth/AuthProvider';
import { parseAuthBootstrap } from '../src/auth/config';
import type { AuthCallbackResult, AuthController, AuthSnapshot } from '../src/auth/controller';

const APP = 'https://app.example.test';
const oidc = parseAuthBootstrap({ mode: 'oidc', authority: 'https://id.example.test/oidc', clientId: 'dataviz-spa', resource: 'https://api.example.test' }, APP);

function stubController(initial: AuthSnapshot, callback: AuthCallbackResult = { ok: true, returnPath: '/app' }) {
  let snapshot = initial;
  const listeners = new Set<() => void>();
  const controller: AuthController = {
    config: initial.status === 'disabled' ? parseAuthBootstrap(undefined, APP) : oidc,
    getSnapshot: () => snapshot,
    subscribe: (listener) => { listeners.add(listener); return () => { listeners.delete(listener); }; },
    onSessionChange: () => () => {},
    signIn: vi.fn(async () => {}),
    restoreSession: vi.fn(async () => {}),
    completeSignIn: vi.fn(async () => callback),
    signOut: vi.fn(async () => {}),
    getAccessToken: vi.fn(async () => null),
    fetch: vi.fn(),
    dispose: () => {},
  };
  const set = (next: AuthSnapshot) => { snapshot = next; for (const listener of listeners) {listener();} };
  return { controller, set };
}

function Identity() {
  const { snapshot } = useAuth();
  const label = snapshot.status === 'authenticated'
    ? snapshot.identity.subject
    : snapshot.status === 'local-demo'
      ? 'local-demo'
      : 'none';
  return <output>{label}</output>;
}

afterEach(() => { cleanup(); vi.restoreAllMocks(); });

describe('auth UI', () => {
  it('shows the unconfigured state without any sign-in attempt or protected content', () => {
    const { controller } = stubController({ status: 'disabled', epoch: 0, reason: 'unconfigured', problems: [] });
    render(<StrictMode><AuthProvider controller={controller}><RequireAuth><p>secret workspace</p></RequireAuth></AuthProvider></StrictMode>);
    expect(screen.getByRole('status').textContent).toBe('Sign-in is not configured for this environment.');
    expect(screen.queryByRole('button')).toBeNull();
    expect(screen.queryByText('secret workspace')).toBeNull();
    expect(controller.signIn).not.toHaveBeenCalled();
  });

  it('never redirects on mount and signs in only when the user asks', () => {
    const { controller } = stubController({ status: 'signed-out', epoch: 0, reason: 'expired' });
    render(<StrictMode><AuthProvider controller={controller}><RequireAuth locale="es" returnPath="/app/w/1"><p>secret</p></RequireAuth></AuthProvider></StrictMode>);
    expect(controller.signIn).not.toHaveBeenCalled();
    expect(screen.getByRole('status').textContent).toBe('Tu sesión caducó. Inicia sesión de nuevo para continuar.');
    fireEvent.click(screen.getByRole('button', { name: 'Iniciar sesión' }));
    expect(controller.signIn).toHaveBeenCalledExactlyOnceWith('/app/w/1');
  });

  it('renders protected content and identity once a session appears, and offers sign-out', () => {
    const subject = crypto.randomUUID();
    const { controller, set } = stubController({ status: 'signed-out', epoch: 0, reason: 'initial' });
    render(<AuthProvider controller={controller}><RequireAuth><Identity /><SignOutButton /></RequireAuth></AuthProvider>);
    expect(screen.queryByRole('status')?.textContent).toBe('Sign in to open your workspaces.');
    act(() => set({ status: 'authenticated', epoch: 1, identity: { subject, issuer: 'https://id.example.test/oidc', displayName: null, email: null, emailVerifiedClaim: false } }));
    expect(screen.getByText(subject).tagName).toBe('OUTPUT');
    fireEvent.click(screen.getByRole('button', { name: 'Sign out' }));
    expect(controller.signOut).toHaveBeenCalledOnce();
  });

  it('renders local demo content without an account identity', () => {
    const { controller } = stubController({ status: 'local-demo', epoch: 0 });
    render(<AuthProvider controller={controller}><RequireAuth><Identity /><SignOutButton /></RequireAuth></AuthProvider>);
    expect(screen.getByText('local-demo')).toBeTruthy();
    expect(screen.queryByRole('button')).toBeNull();
  });

  it('cleans the callback URL immediately and completes once under StrictMode', async () => {
    const returnPath = `/app/w/${crypto.randomUUID()}`;
    const { controller } = stubController({ status: 'signed-out', epoch: 0, reason: 'initial' }, { ok: true, returnPath });
    const replaceUrl = vi.fn();
    const onComplete = vi.fn();
    const callbackUrl = `${APP}/auth/callback?code=abc&state=xyz`;
    render(<StrictMode><AuthProvider controller={controller}><AuthCallbackPage callbackUrl={callbackUrl} replaceUrl={replaceUrl} onComplete={onComplete} /></AuthProvider></StrictMode>);
    expect(replaceUrl).toHaveBeenCalledWith('/auth/callback');
    await waitFor(() => expect(onComplete).toHaveBeenCalledExactlyOnceWith(returnPath));
    expect(vi.mocked(controller.completeSignIn).mock.calls.every(([url]) => url === callbackUrl)).toBe(true);
  });

  it('shows only mapped copy on callback errors and lets the user retry', async () => {
    const { controller } = stubController({ status: 'signed-out', epoch: 0, reason: 'initial' }, { ok: false, code: 'state_mismatch' });
    const onComplete = vi.fn();
    render(<AuthProvider controller={controller}><AuthCallbackPage locale="es" callbackUrl={`${APP}/auth/callback?error=x&error_description=%3Cb%3Einjected%3C%2Fb%3E&state=s`} replaceUrl={vi.fn()} onComplete={onComplete} /></AuthProvider>);
    const alert = await screen.findByRole('alert');
    expect(alert.textContent).toContain('Este enlace de inicio de sesión ya no es válido');
    expect(document.body.textContent).not.toContain('injected');
    expect(onComplete).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole('button', { name: 'Iniciar sesión de nuevo' }));
    expect(controller.signIn).toHaveBeenCalledOnce();
  });

  it('offers only the way home when an already signed-in user revisits a used callback', async () => {
    const identity = { subject: crypto.randomUUID(), issuer: 'https://id.example.test/oidc', displayName: null, email: null, emailVerifiedClaim: false };
    const { controller } = stubController({ status: 'authenticated', epoch: 1, identity }, { ok: false, code: 'invalid_callback' });
    render(<AuthProvider controller={controller}><AuthCallbackPage callbackUrl={`${APP}/auth/callback`} replaceUrl={vi.fn()} homePath="/app" onComplete={vi.fn()} /></AuthProvider>);
    await screen.findByRole('alert');
    expect(screen.queryByRole('button')).toBeNull();
    expect(screen.getByRole('link').getAttribute('href')).toBe('/app');
  });
});
