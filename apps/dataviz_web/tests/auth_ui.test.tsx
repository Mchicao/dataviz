import { StrictMode } from 'react';
import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { AuthCallbackPage, AuthProvider, OrganizationSwitcher, RequireAuth, SignOutButton, useAuth } from '../src/auth/AuthProvider';
import { parseAuthBootstrap } from '../src/auth/config';
import type { AuthCallbackResult, AuthController, AuthSnapshot } from '../src/auth/controller';

const APP = 'https://app.example.test';
const oidc = parseAuthBootstrap({ mode: 'oidc', authority: 'https://id.example.test/oidc', clientId: 'dataviz-spa', resource: 'https://api.example.test' }, APP);

function stubController(
  initial: AuthSnapshot,
  callback: AuthCallbackResult = { ok: true, returnPath: '/app' },
  configOverride = initial.status === 'disabled' ? parseAuthBootstrap(undefined, APP) : oidc,
) {
  let snapshot = initial;
  const listeners = new Set<() => void>();
  const controller: AuthController = {
    config: configOverride,
    getSnapshot: () => snapshot,
    subscribe: (listener) => { listeners.add(listener); return () => { listeners.delete(listener); }; },
    onSessionChange: () => () => {},
    signIn: vi.fn(async () => {}),
    switchAccount: vi.fn(async () => {}),
    selectOrganization: vi.fn(async () => {}),
    retryAccess: vi.fn(() => {}),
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

  it('disables callback retry while redirecting and shows a new error if retry fails', async () => {
    const { controller, set } = stubController({ status: 'signed-out', epoch: 0, reason: 'initial' }, { ok: false, code: 'state_mismatch' });
    render(<AuthProvider controller={controller}><AuthCallbackPage locale="en" callbackUrl={`${APP}/auth/callback?code=x&state=s`} replaceUrl={vi.fn()} onComplete={vi.fn()} /></AuthProvider>);
    await screen.findByRole('alert');
    const retry = screen.getByRole<HTMLButtonElement>('button', { name: 'Start sign-in again' });
    act(() => set({ status: 'working', epoch: 0, action: 'redirecting' }));
    expect(retry.disabled).toBe(true);
    act(() => set({ status: 'error', epoch: 0, code: 'network' }));
    expect(retry.disabled).toBe(false);
    expect(screen.getByRole('alert').textContent).toContain('connection');
  });

  it('shows direct Google and Microsoft buttons plus company account only when configured', () => {
    const withDirect = parseAuthBootstrap({
      mode: 'oidc',
      authority: 'https://id.example.test/oidc',
      clientId: 'dataviz-spa',
      resource: 'https://api.example.test',
      directSignIn: ['google', 'microsoft'],
    }, APP);
    const { controller } = stubController({ status: 'signed-out', epoch: 0, reason: 'initial' }, undefined, withDirect);
    render(<AuthProvider controller={controller}><RequireAuth locale="es" returnPath="/app"><p>secret</p></RequireAuth></AuthProvider>);
    fireEvent.click(screen.getByRole('button', { name: 'Entrar con Google' }));
    expect(controller.signIn).toHaveBeenLastCalledWith('/app', { directSignIn: 'google' });
    fireEvent.click(screen.getByRole('button', { name: 'Entrar con Microsoft' }));
    expect(controller.signIn).toHaveBeenLastCalledWith('/app', { directSignIn: 'microsoft' });
    fireEvent.click(screen.getByRole('button', { name: 'Usar mi cuenta de empresa' }));
    expect(controller.signIn).toHaveBeenLastCalledWith('/app');
  });

  it.each([
    ['no_company', 'es', 'Sin empresa asignada', 'no pertenece a ninguna empresa'],
    ['no_company', 'en', 'No company assigned', 'does not belong to a company'],
    ['no_role', 'es', 'Sin rol asignado', 'no tiene un rol'],
    ['no_role', 'en', 'No role assigned yet', 'does not have a role'],
    ['access_denied', 'es', 'Acceso no disponible', 'método de inicio de sesión actual'],
    ['access_denied', 'en', 'Access not available', 'current sign-in method'],
  ] as const)('renders %s in %s with alert announcement, heading focus, and ways out', (problem, locale, heading, snippet) => {
    const identity = { subject: 'sub-1', issuer: 'https://id.example.test/oidc', displayName: 'Ana', email: 'ana@example.test', emailVerifiedClaim: true };
    const { controller } = stubController({ status: 'authenticated', epoch: 1, identity, accessProblem: problem });
    render(
      <AuthProvider controller={controller}>
        <RequireAuth locale={locale} returnPath="/app" invitationHref="/app/invitations/accept"><p>secret</p></RequireAuth>
      </AuthProvider>,
    );
    expect(screen.queryByText('secret')).toBeNull();
    const title = screen.getByRole('heading', { name: heading });
    expect(document.activeElement).toBe(title);
    const alert = screen.getByRole('alert');
    expect(alert.textContent).toContain(snippet);
    if (problem === 'access_denied') {
      expect(alert.textContent?.toLowerCase()).not.toMatch(/not found|does not exist|no existe/);
    }
    fireEvent.click(screen.getByRole('button', { name: locale === 'es' ? 'Volver a intentar' : 'Try again' }));
    expect(controller.retryAccess).toHaveBeenCalledWith('/app');
    fireEvent.click(screen.getByRole('button', { name: locale === 'es' ? 'Usar otra cuenta' : 'Use another account' }));
    expect(controller.switchAccount).toHaveBeenCalledWith('/app');
    fireEvent.click(screen.getByRole('button', { name: locale === 'es' ? 'Cerrar sesión' : 'Sign out' }));
    expect(controller.signOut).toHaveBeenCalledOnce();
    const inviteLink = screen.queryByRole('link', { name: locale === 'es' ? 'Aceptar invitación' : 'Accept invitation' });
    expect(inviteLink?.getAttribute('href') ?? null).toBe(problem === 'no_role' ? '/app/invitations/accept' : null);
  });

  it('renders rejected session and unreachable identity service with alerts and ways out', () => {
    const rejected = stubController({ status: 'signed-out', epoch: 1, reason: 'rejected' });
    const view = render(<AuthProvider controller={rejected.controller}><RequireAuth locale="es" returnPath="/app"><p>secret</p></RequireAuth></AuthProvider>);
    expect(screen.getByRole('alert').textContent).toContain('El servidor no aceptó tu sesión');
    fireEvent.click(screen.getByRole('button', { name: 'Usar otra cuenta' }));
    expect(rejected.controller.switchAccount).toHaveBeenCalledWith('/app');
    view.unmount();

    const unreachable = stubController({ status: 'error', epoch: 1, code: 'unavailable' });
    render(<AuthProvider controller={unreachable.controller}><RequireAuth locale="es" returnPath="/app"><p>secret</p></RequireAuth></AuthProvider>);
    expect(screen.getByRole('alert').textContent).toContain('servicio de identidad no está disponible');
    fireEvent.click(screen.getByRole('button', { name: 'Iniciar sesión de nuevo' }));
    expect(unreachable.controller.signIn).toHaveBeenCalledWith('/app');
    fireEvent.click(screen.getByRole('button', { name: 'Usar otra cuenta' }));
    expect(unreachable.controller.switchAccount).toHaveBeenCalledWith('/app');
  });

  it('renders an accessible company picker and switcher for multi-organization accounts', () => {
    const identity = { subject: 'sub-1', issuer: 'https://id.example.test/oidc', displayName: 'Ana', email: 'ana@example.test', emailVerifiedClaim: true };
    const organizations = [{ id: 'org_a', name: 'Norte SA' }, { id: 'org_b', name: 'Sur Ltda' }];
    const { controller, set } = stubController({ status: 'selecting-organization', epoch: 1, identity, organizations });
    render(
      <AuthProvider controller={controller}>
        <OrganizationSwitcher locale="es" />
        <RequireAuth locale="es" returnPath="/app"><p>protected</p></RequireAuth>
      </AuthProvider>,
    );
    expect(screen.queryByText('protected')).toBeNull();
    expect(screen.queryByLabelText('Empresa')).toBeNull();
    const heading = screen.getByRole('heading', { name: 'Elige una empresa' });
    expect(document.activeElement).toBe(heading);
    fireEvent.click(screen.getByRole('button', { name: 'Sur Ltda' }));
    expect(controller.selectOrganization).toHaveBeenCalledWith('org_b');

    act(() => set({ status: 'authenticated', epoch: 2, identity, organizations, organizationId: 'org_b' }));
    expect(screen.getByText('protected')).toBeTruthy();
    const switcher = screen.getByLabelText<HTMLSelectElement>('Empresa');
    expect(switcher.value).toBe('org_b');
    fireEvent.change(switcher, { target: { value: 'org_a' } });
    expect(controller.selectOrganization).toHaveBeenLastCalledWith('org_a');
  });
});
