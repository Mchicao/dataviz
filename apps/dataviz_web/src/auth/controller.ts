import type * as OidcModule from 'oidc-client-ts';
import type { INavigator, User, UserManager } from 'oidc-client-ts';
import { AuthenticationRequiredError, createAuthorizedFetch } from './authorizedFetch';
import { checkIdTokenClaims } from './claims';
import type { AuthClaimFailure } from './claims';
import { isTrustedTransport } from './config';
import type { AuthConfig, AuthDisabledReason, OidcAuthConfig } from './config';
import { sanitizeReturnPath } from './returnPath';

export type AuthErrorCode =
  | AuthClaimFailure
  | 'cancelled'
  | 'state_mismatch'
  | 'nonce_mismatch'
  | 'invalid_callback'
  | 'provider_metadata_invalid'
  | 'provider_error'
  | 'timeout'
  | 'network'
  | 'unavailable';

interface ProviderIdentity {
  readonly subject: string;
  readonly issuer: string;
  readonly displayName: string | null;
  readonly email: string | null;
  readonly emailVerifiedClaim: boolean;
}

export type SignedOutReason = 'initial' | 'user' | 'expired' | 'rejected';

export type AuthSnapshot =
  | { readonly status: 'disabled'; readonly epoch: number; readonly reason: AuthDisabledReason; readonly problems: readonly string[] }
  | { readonly status: 'local-demo'; readonly epoch: number }
  | { readonly status: 'signed-out'; readonly epoch: number; readonly reason: SignedOutReason; readonly pending?: true }
  | { readonly status: 'working'; readonly epoch: number; readonly action: 'redirecting' | 'completing' }
  | { readonly status: 'authenticated'; readonly epoch: number; readonly identity: ProviderIdentity }
  | { readonly status: 'error'; readonly epoch: number; readonly code: AuthErrorCode };

export type AuthSessionEvent =
  | { readonly type: 'signed-in'; readonly epoch: number }
  | { readonly type: 'signed-out'; readonly epoch: number; readonly reason: 'user' | 'expired' | 'rejected' | 'replaced' };

export type AuthCallbackResult =
  | { readonly ok: true; readonly returnPath: string }
  | { readonly ok: false; readonly code: AuthErrorCode; readonly returnPath?: string };

export interface AuthController {
  readonly config: AuthConfig;
  readonly getSnapshot: () => AuthSnapshot;
  readonly subscribe: (listener: () => void) => () => void;
  readonly onSessionChange: (listener: (event: AuthSessionEvent) => void) => () => void;
  readonly signIn: (returnPath?: string) => Promise<void>;
  readonly restoreSession: (returnPath?: string) => Promise<void>;
  readonly completeSignIn: (callbackUrl: string) => Promise<AuthCallbackResult>;
  readonly signOut: () => Promise<void>;
  readonly getAccessToken: () => Promise<string | null | undefined>;
  readonly fetch: typeof fetch;
  readonly dispose: () => void;
}

type OidcSdk = typeof OidcModule;

export interface AuthControllerOptions {
  readonly stateStorage?: Storage;
  readonly redirectNavigator?: INavigator;
  readonly baseFetch?: typeof fetch;
  readonly now?: () => number;
  readonly loadSdk?: () => Promise<OidcSdk>;
}

const bestEffort = (): null => null;

const EXPIRY_SKEW_SECONDS = 30;
const RESTORE_KEY = 'dataviz.auth.restore';
const FILTERED_PROTOCOL_CLAIMS = ['nbf', 'jti', 'auth_time', 'nonce', 'acr', 'amr', 'at_hash'];

class AuthFlowError extends Error {
  override readonly name = 'AuthFlowError';
  readonly code: AuthErrorCode;
  constructor(code: AuthErrorCode) {
    super(code);
    this.code = code;
  }
}

function mapError(error: unknown, fallback: AuthErrorCode): AuthErrorCode {
  if (error instanceof AuthFlowError) {return error.code;}
  if (!(error instanceof Error)) {return fallback;}
  if (error.name === 'ErrorResponse') {
    return (error as Error & { error?: string | null }).error === 'access_denied' ? 'cancelled' : 'provider_error';
  }
  if (error.name === 'ErrorTimeout') {return 'timeout';}
  if (error instanceof TypeError) {return 'network';}
  const message = error.message.toLowerCase();
  if (message.includes('nonce')) {return 'nonce_mismatch';}
  if (message.includes('state')) {return 'state_mismatch';}
  return fallback;
}

function randomNonce(): string {
  const bytes = crypto.getRandomValues(new Uint8Array(32));
  return Array.from(bytes, (byte) => byte.toString(16).padStart(2, '0')).join('');
}

function initialSnapshot(config: AuthConfig): AuthSnapshot {
  if (config.kind === 'disabled') {return { status: 'disabled', epoch: 0, reason: config.reason, problems: config.problems };}
  if (config.kind === 'local-demo') {return { status: 'local-demo', epoch: 0 };}
  return { status: 'signed-out', epoch: 0, reason: 'initial' };
}

function text(value: unknown): string | null {
  return typeof value === 'string' && value.trim() ? value.trim() : null;
}

function identityOf(user: User): ProviderIdentity {
  const profile = user.profile as unknown as Record<string, unknown>;
  return {
    subject: profile.sub as string,
    issuer: profile.iss as string,
    displayName: text(profile.name) ?? text(profile.preferred_username) ?? text(profile.username),
    email: text(profile.email),
    emailVerifiedClaim: profile.email_verified === true,
  };
}

async function validateMetadata(manager: UserManager, config: OidcAuthConfig): Promise<void> {
  let metadata: Awaited<ReturnType<UserManager['metadataService']['getMetadata']>>;
  try { metadata = await manager.metadataService.getMetadata(); } catch (error) { throw new AuthFlowError(mapError(error, 'unavailable')); }
  const authorityOrigin = new URL(config.authority).origin;
  const sameProvider = (value: unknown, required: boolean): boolean => {
    if (value === undefined && !required) {return true;}
    if (typeof value !== 'string') {return false;}
    try {
      const url = new URL(value);
      return isTrustedTransport(url) && url.origin === authorityOrigin;
    } catch { return false; }
  };
  if (metadata.issuer !== config.issuer
    || !sameProvider(metadata.authorization_endpoint, true)
    || !sameProvider(metadata.token_endpoint, true)
    || !sameProvider(metadata.end_session_endpoint, false)
    || !sameProvider(metadata.revocation_endpoint, false)) {
    throw new AuthFlowError('provider_metadata_invalid');
  }
}

export function createAuthController(config: AuthConfig, options: AuthControllerOptions = {}): AuthController {
  let snapshot = initialSnapshot(config);
  const listeners = new Set<() => void>();
  const sessionListeners = new Set<(event: AuthSessionEvent) => void>();
  const cleanups: (() => void)[] = [];
  const pendingCallbacks = new Map<string, Promise<AuthCallbackResult>>();
  let managerPromise: Promise<UserManager> | undefined;
  let refreshing: Promise<string | undefined> | undefined;
  let ending: Promise<void> | undefined;
  let disposed = false;
  const now = options.now ?? Date.now;

  const setSnapshot = (next: AuthSnapshot) => {
    snapshot = next;
    for (const listener of listeners) {listener();}
  };
  const emit = (event: AuthSessionEvent) => {
    for (const listener of sessionListeners) {
      try { listener(event); } catch {}
    }
  };

  const oidc = config.kind === 'oidc' ? config : undefined;
  const stateStorage = (): Storage => options.stateStorage ?? globalThis.sessionStorage;
  const markRestorable = (restorable: boolean) => {
    try {
      if (restorable) {stateStorage().setItem(RESTORE_KEY, '1');}
      else {stateStorage().removeItem(RESTORE_KEY);}
    } catch {}
  };
  const isRestorable = (): boolean => {
    try { return stateStorage().getItem(RESTORE_KEY) === '1'; } catch { return false; }
  };

  const onPageShow = (event: PageTransitionEvent) => {
    if (event.persisted && snapshot.status === 'working' && snapshot.action === 'redirecting') {
      setSnapshot({ status: 'signed-out', epoch: snapshot.epoch, reason: 'initial' });
    }
  };
  if (oidc && typeof window !== 'undefined') {
    window.addEventListener('pageshow', onPageShow);
    cleanups.push(() => window.removeEventListener('pageshow', onPageShow));
  }

  const manager = (): Promise<UserManager> => {
    if (!oidc) {return Promise.reject(new AuthFlowError('unavailable'));}
    managerPromise ??= (async () => {
      const sdk = await (options.loadSdk ?? (() => import('oidc-client-ts')))();
      const created = new sdk.UserManager({
        authority: oidc.authority,
        client_id: oidc.clientId,
        redirect_uri: `${oidc.appOrigin}${oidc.callbackPath}`,
        post_logout_redirect_uri: `${oidc.appOrigin}${oidc.signedOutPath}`,
        response_type: 'code',
        response_mode: 'query',
        scope: oidc.scopes.join(' '),
        resource: oidc.resource,
        ...(oidc.prompt ? { prompt: oidc.prompt } : {}),
        stateStore: new sdk.WebStorageStateStore({ store: stateStorage(), prefix: 'dataviz.oidc.' }),
        userStore: new sdk.WebStorageStateStore({ store: new sdk.InMemoryWebStorage() }),
        staleStateAgeInSeconds: 600,
        requestTimeoutInSeconds: 10,
        automaticSilentRenew: false,
        monitorSession: false,
        loadUserInfo: false,
        revokeTokensOnSignout: false,
        filterProtocolClaims: FILTERED_PROTOCOL_CLAIMS,
      }, options.redirectNavigator);
      cleanups.push(created.events.addAccessTokenExpired(() => { void onAccessTokenExpired(); }));
      if (disposed) {void created.events.unload();}
      return created;
    })();
    managerPromise.catch(() => { managerPromise = undefined; });
    return managerPromise;
  };

  const claimFailure = (user: User, checkExpiry: boolean): AuthErrorCode | null => {
    if (!oidc || typeof user.access_token !== 'string' || !user.access_token || user.token_type?.toLowerCase() !== 'bearer') {
      return 'invalid_token_response';
    }
    return checkIdTokenClaims(user.profile as unknown as Record<string, unknown>, {
      issuer: oidc.issuer,
      clientId: oidc.clientId,
      nowSeconds: checkExpiry ? Math.floor(now() / 1000) : null,
      clockSkewSeconds: EXPIRY_SKEW_SECONDS,
    });
  };

  const cleanSession = async (reason: 'user' | 'expired' | 'rejected', pending: readonly unknown[]) => {
    await Promise.allSettled(pending);
    const current = await manager().catch(() => null);
    if (!current) {return;}
    const idTokenHint = reason === 'user' ? (await current.getUser().catch(() => null))?.id_token : undefined;
    if (reason === 'user') {await current.revokeTokens(['refresh_token']).catch(bestEffort);}
    await current.removeUser().catch(bestEffort);
    if (reason === 'user') {
      await current.signoutRedirect(idTokenHint ? { id_token_hint: idTokenHint } : {}).catch(bestEffort);
    }
  };

  const endSession = (reason: 'user' | 'expired' | 'rejected'): Promise<void> => {
    if (ending) {return ending;}
    if (snapshot.status !== 'authenticated') {return Promise.resolve();}
    if (reason !== 'expired') {markRestorable(false);}
    const epoch = snapshot.epoch + 1;
    const pending = [refreshing, ...pendingCallbacks.values()];
    ending = cleanSession(reason, pending).finally(() => {
      ending = undefined;
      setSnapshot({ status: 'signed-out', epoch, reason });
    });
    setSnapshot({ status: 'signed-out', epoch, reason, pending: true });
    emit({ type: 'signed-out', epoch, reason });
    return ending;
  };

  async function onAccessTokenExpired() {
    if (snapshot.status !== 'authenticated') {return;}
    const epoch = snapshot.epoch;
    const current = await manager().catch(() => null);
    const user = await current?.getUser().catch(() => null);
    if (snapshot.epoch === epoch && !user?.refresh_token) {await endSession('expired');}
  }

  const refresh = (): Promise<string | undefined> => {
    refreshing ??= (async () => {
      const epoch = snapshot.epoch;
      try {
        const current = await manager();
        const user = await current.getUser();
        if (snapshot.epoch !== epoch || disposed) {return;}
        if (!user?.refresh_token) {throw new AuthFlowError('token_expired');}
        const next = await current.signinSilent({ resource: oidc?.resource });
        if (!next) {throw new AuthFlowError('token_expired');}
        const failure = claimFailure(next, false);
        if (failure) {throw new AuthFlowError(failure);}
        return snapshot.epoch === epoch && !disposed ? next.access_token : undefined;
      } catch {
        if (snapshot.epoch === epoch && !disposed) {void endSession('expired');}
        return;
      } finally {
        refreshing = undefined;
      }
    })();
    return refreshing;
  };

  const getAccessToken = async (): Promise<string | null | undefined> => {
    if (config.kind === 'local-demo') {return null;}
    if (!oidc || disposed || snapshot.status !== 'authenticated') {return undefined;}
    const epoch = snapshot.epoch;
    const user = await (await manager()).getUser();
    if (!user || snapshot.epoch !== epoch || disposed) {return undefined;}
    const remaining = user.expires_in;
    if (remaining === undefined || remaining > EXPIRY_SKEW_SECONDS) {return user.access_token;}
    return pendingCallbacks.size ? undefined : refresh();
  };

  const returnPolicy = oidc && {
    appOrigin: oidc.appOrigin,
    prefixes: oidc.returnPathPrefixes,
    fallback: oidc.defaultReturnPath,
  };

  const runCallback = async (href: string): Promise<AuthCallbackResult> => {
    const previous = snapshot.status === 'authenticated' ? snapshot : undefined;
    const owner = snapshot.epoch;
    const owned = () => !disposed && !ending && snapshot.epoch === owner;
    if (!previous) {setSnapshot({ status: 'working', epoch: snapshot.epoch, action: 'completing' });}
    let exchanged = false;
    try {
      const current = await manager();
      await refreshing;
      if (!owned()) {return { ok: false, code: 'cancelled' };}
      await validateMetadata(current, oidc as OidcAuthConfig);
      if (!owned()) {return { ok: false, code: 'cancelled' };}
      const user = await current.signinRedirectCallback(href);
      if (!owned()) {return { ok: false, code: 'cancelled' };}
      exchanged = true;
      const failure = claimFailure(user, true);
      if (failure) {throw new AuthFlowError(failure);}
      const identity = identityOf(user);
      let epoch = snapshot.epoch + 1;
      if (previous && previous.identity.subject !== identity.subject) {
        emit({ type: 'signed-out', epoch, reason: 'replaced' });
        epoch += 1;
      }
      setSnapshot({ status: 'authenticated', epoch, identity });
      emit({ type: 'signed-in', epoch });
      markRestorable(true);
      const state = user.state as { returnPath?: unknown } | undefined;
      return { ok: true, returnPath: sanitizeReturnPath(state?.returnPath, returnPolicy as NonNullable<typeof returnPolicy>) };
    } catch (error) {
      if (!owned()) {return { ok: false, code: 'cancelled' };}
      const restoring = error instanceof Error && error.name === 'ErrorResponse'
        ? (error as Error & { state?: { restoring?: unknown; returnPath?: unknown } }).state : undefined;
      if (restoring?.restoring === true && !previous) {
        setSnapshot({ status: 'signed-out', epoch: snapshot.epoch, reason: 'expired' });
        return { ok: false, code: 'cancelled', returnPath: sanitizeReturnPath(restoring.returnPath, returnPolicy as NonNullable<typeof returnPolicy>) };
      }
      const code = mapError(error, 'provider_error');
      if (exchanged) {
        if (previous) {
          emit({ type: 'signed-out', epoch: snapshot.epoch + 1, reason: 'rejected' });
        }
        const current = await manager().catch(() => null);
        await current?.removeUser().catch(bestEffort);
        if (owned()) {setSnapshot({ status: 'error', epoch: owner + (previous ? 1 : 0), code });}
      } else if (!previous) {
        setSnapshot({ status: 'error', epoch: snapshot.epoch, code });
      }
      return { ok: false, code };
    }
  };

  const completeSignIn = (callbackUrl: string): Promise<AuthCallbackResult> => {
    if (ending || disposed) {return Promise.resolve({ ok: false, code: 'cancelled' });}
    if (!oidc) {return Promise.resolve({ ok: false, code: 'invalid_callback' });}
    let url: URL | undefined;
    try { url = new URL(callbackUrl); } catch { url = undefined; }
    const state = url?.searchParams.get('state');
    const valid = url && url.origin === oidc.appOrigin && url.pathname === oidc.callbackPath && state
      && (url.searchParams.has('code') || url.searchParams.has('error'));
    if (!valid || !url || !state) {
      if (snapshot.status !== 'authenticated') {setSnapshot({ status: 'error', epoch: snapshot.epoch, code: 'invalid_callback' });}
      return Promise.resolve({ ok: false, code: 'invalid_callback' });
    }
    const pending = pendingCallbacks.get(state);
    if (pending) {return pending;}
    if (pendingCallbacks.size) {return Promise.resolve({ ok: false, code: 'cancelled' });}
    const run = runCallback(url.href).finally(() => pendingCallbacks.delete(state));
    pendingCallbacks.set(state, run);
    return run;
  };

  const redirect = async (returnPath: string | undefined, restoring: boolean) => {
    if (!oidc || !returnPolicy || ending || disposed || snapshot.status === 'working' || snapshot.status === 'authenticated') {return;}
    const target = sanitizeReturnPath(returnPath, returnPolicy);
    setSnapshot({ status: 'working', epoch: snapshot.epoch, action: 'redirecting' });
    try {
      const current = await manager();
      await validateMetadata(current, oidc);
      await current.signinRedirect({
        nonce: randomNonce(),
        state: { returnPath: target, ...(restoring ? { restoring } : {}) },
        ...(restoring ? { prompt: 'none' } : {}),
        extraTokenParams: { resource: oidc.resource },
        redirectMethod: 'assign',
      });
    } catch (error) {
      setSnapshot(restoring
        ? { status: 'signed-out', epoch: snapshot.epoch, reason: 'expired' }
        : { status: 'error', epoch: snapshot.epoch, code: mapError(error, 'unavailable') });
    }
  };

  const signIn = (returnPath?: string) => redirect(returnPath, false);

  const restoreSession = async (returnPath?: string) => {
    if (snapshot.status !== 'signed-out' || snapshot.reason !== 'initial' || oidc?.prompt === 'login' || !isRestorable()) {return;}
    markRestorable(false);
    await redirect(returnPath, true);
  };

  const signOut = () => endSession('user');

  const authorizedFetch: typeof fetch = config.kind === 'disabled'
    ? () => Promise.reject(new AuthenticationRequiredError())
    : createAuthorizedFetch({
      appOrigin: config.appOrigin,
      allowedOrigins: config.kind === 'oidc' ? config.apiOrigins : [config.appOrigin],
      getAccessToken,
      onUnauthorized: (token) => {
        void (async () => {
          const user = await (await manager()).getUser().catch(() => null);
          if (user?.access_token === token) {await endSession('rejected');}
        })().catch(bestEffort);
      },
      baseFetch: options.baseFetch,
    });

  return {
    config,
    getSnapshot: () => snapshot,
    subscribe: (listener) => { listeners.add(listener); return () => { listeners.delete(listener); }; },
    onSessionChange: (listener) => { sessionListeners.add(listener); return () => { sessionListeners.delete(listener); }; },
    signIn,
    restoreSession,
    completeSignIn,
    signOut,
    getAccessToken,
    fetch: authorizedFetch,
    dispose: () => {
      disposed = true;
      for (const cleanup of cleanups.splice(0)) {cleanup();}
      listeners.clear();
      sessionListeners.clear();
      void managerPromise?.then((current) => current.events.unload()).catch(bestEffort);
    },
  };
}

export type WorkspaceIdentity =
  | ({ readonly kind: 'oidc'; readonly sessionEpoch: number } & ProviderIdentity)
  | { readonly kind: 'local-demo'; readonly sessionEpoch: number };

export function workspaceIdentity(snapshot: AuthSnapshot): WorkspaceIdentity | null {
  if (snapshot.status === 'authenticated') {return { kind: 'oidc', sessionEpoch: snapshot.epoch, ...snapshot.identity };}
  if (snapshot.status === 'local-demo') {return { kind: 'local-demo', sessionEpoch: snapshot.epoch };}
  return null;
}
