import type * as OidcModule from 'oidc-client-ts';
import type { INavigator, User, UserManager } from 'oidc-client-ts';
import { AuthenticationRequiredError, createAuthorizedFetch } from './authorizedFetch';
import { checkIdTokenClaims, readOrganizationsFromClaims } from './claims';
import type { AuthClaimFailure, OrganizationInfo } from './claims';
import { isTrustedTransport } from './config';
import type { AuthConfig, AuthDisabledReason, DirectSignInProvider, OidcAuthConfig } from './config';
import { sanitizeReturnPath } from './returnPath';
import type { AuthAccessProblem } from './serverErrors';

export type { AuthAccessProblem } from './serverErrors';
export type { OrganizationInfo } from './claims';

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

export type SignedOutReason = 'initial' | 'user' | 'expired' | 'rejected' | 'replaced';

export type AuthSnapshot =
  | { readonly status: 'disabled'; readonly epoch: number; readonly reason: AuthDisabledReason; readonly problems: readonly string[] }
  | { readonly status: 'local-demo'; readonly epoch: number }
  | { readonly status: 'signed-out'; readonly epoch: number; readonly reason: SignedOutReason; readonly pending?: true }
  | { readonly status: 'working'; readonly epoch: number; readonly action: 'redirecting' | 'completing' }
  | {
      readonly status: 'selecting-organization';
      readonly epoch: number;
      readonly identity: ProviderIdentity;
      readonly organizations: readonly OrganizationInfo[];
      readonly pending?: true;
    }
  | {
      readonly status: 'authenticated';
      readonly epoch: number;
      readonly identity: ProviderIdentity;
      readonly organizations?: readonly OrganizationInfo[];
      readonly organizationId?: string | null;
      readonly accessProblem?: AuthAccessProblem;
    }
  | { readonly status: 'error'; readonly epoch: number; readonly code: AuthErrorCode };

export type AuthSessionEvent =
  | { readonly type: 'signed-in'; readonly epoch: number }
  | { readonly type: 'signed-out'; readonly epoch: number; readonly reason: 'user' | 'expired' | 'rejected' | 'replaced' };

export type AuthCallbackResult =
  | { readonly ok: true; readonly returnPath: string }
  | { readonly ok: false; readonly code: AuthErrorCode; readonly returnPath?: string };

export interface SignInOptions {
  readonly directSignIn?: DirectSignInProvider;
  readonly prompt?: 'login';
}

export interface AuthController {
  readonly config: AuthConfig;
  readonly getSnapshot: () => AuthSnapshot;
  readonly subscribe: (listener: () => void) => () => void;
  readonly onSessionChange: (listener: (event: AuthSessionEvent) => void) => () => void;
  readonly signIn: (returnPath?: string, options?: SignInOptions) => Promise<void>;
  readonly switchAccount: (returnPath?: string) => Promise<void>;
  readonly selectOrganization: (organizationId: string) => Promise<void>;
  readonly retryAccess: (returnPath?: string) => void;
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

type SyncMessage =
  | { readonly type: 'signed-out'; readonly source: string }
  | { readonly type: 'signed-in'; readonly source: string; readonly subjectHash: string };

const bestEffort = (): null => null;

const EXPIRY_SKEW_SECONDS = 30;
const RESTORE_KEY = 'dataviz.auth.restore';
const ORG_KEY = 'dataviz.auth.org';
const SIGNOUT_MARKER_KEY = 'dataviz.auth.signout';
const FILTERED_PROTOCOL_CLAIMS = ['nbf', 'jti', 'auth_time', 'nonce', 'acr', 'amr', 'at_hash'];
const SERVER_ERROR_STATUS = /\(5\d\d\)/;

class AuthFlowError extends Error {
  override readonly name = 'AuthFlowError';
  readonly code: AuthErrorCode;
  constructor(code: AuthErrorCode) {
    super(code);
    this.code = code;
  }
}

function isUnreachableError(code: AuthErrorCode): boolean {
  return code === 'network' || code === 'timeout' || code === 'unavailable';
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
  if (SERVER_ERROR_STATUS.test(error.message) || message.includes('invalid response content-type')) {return 'unavailable';}
  return fallback;
}

function randomNonce(): string {
  const bytes = crypto.getRandomValues(new Uint8Array(32));
  return Array.from(bytes, (byte) => byte.toString(16).padStart(2, '0')).join('');
}

async function hashSubject(issuer: string, subject: string): Promise<string | null> {
  try {
    const digest = await crypto.subtle.digest('SHA-256', new TextEncoder().encode(`${issuer}\0${subject}`));
    return Array.from(new Uint8Array(digest), (byte) => byte.toString(16).padStart(2, '0')).join('');
  } catch {
    return null;
  }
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
  const instanceId = randomNonce();
  let managerPromise: Promise<UserManager> | undefined;
  let refreshing: Promise<string | undefined> | undefined;
  let switchingOrg: Promise<void> | undefined;
  let switching = false;
  let ending: Promise<void> | undefined;
  let signoutRedirecting = false;
  let redirectId = 0;
  let activeOrganizationId: string | null = null;
  let sessionOrganizations: readonly OrganizationInfo[] = [];
  let subjectHash: string | null = null;
  let signOutMarkerAtSignIn: string | null = null;
  let channel: BroadcastChannel | undefined;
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
  const hasSession = () => snapshot.status === 'authenticated' || snapshot.status === 'selecting-organization';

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
  const readStoredOrg = (): string | null => {
    try { return stateStorage().getItem(ORG_KEY); } catch { return null; }
  };
  const writeStoredOrg = (organizationId: string | null) => {
    if (!oidc?.organizations) {return;}
    try {
      if (organizationId) {stateStorage().setItem(ORG_KEY, organizationId);}
      else {stateStorage().removeItem(ORG_KEY);}
    } catch {}
  };

  const readSignOutMarker = (): string | null => {
    if (typeof window === 'undefined') {return null;}
    try { return window.localStorage.getItem(SIGNOUT_MARKER_KEY); } catch { return null; }
  };
  const writeSignOutMarker = (marker: string) => {
    if (typeof window === 'undefined') {return;}
    try { window.localStorage.setItem(SIGNOUT_MARKER_KEY, marker); } catch {}
  };
  const postSync = (message: SyncMessage) => {
    if (!channel) {return;}
    try { Reflect.apply(BroadcastChannel.prototype.postMessage, channel, [message]); } catch { return; }
  };
  const notifyRemoteSignOut = () => {
    writeSignOutMarker(randomNonce());
    postSync({ type: 'signed-out', source: instanceId });
  };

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

  const clearOrgMemory = (clearStorage: boolean) => {
    activeOrganizationId = null;
    sessionOrganizations = [];
    if (clearStorage) {writeStoredOrg(null);}
  };

  const endSessionLocally = (reason: 'user' | 'replaced') => {
    if (disposed || ending || !hasSession()) {return;}
    redirectId += 1;
    markRestorable(false);
    clearOrgMemory(true);
    subjectHash = null;
    signOutMarkerAtSignIn = null;
    const epoch = snapshot.epoch + 1;
    setSnapshot({ status: 'signed-out', epoch, reason });
    emit({ type: 'signed-out', epoch, reason });
    void manager().then((current) => current.removeUser()).catch(bestEffort);
  };

  const onPageShow = (event: PageTransitionEvent) => {
    if (!event.persisted || disposed) {return;}
    if (snapshot.status === 'working' && snapshot.action === 'redirecting') {
      redirectId += 1;
      setSnapshot({ status: 'signed-out', epoch: snapshot.epoch, reason: 'initial' });
      return;
    }
    if (signoutRedirecting) {
      ending = undefined;
      signoutRedirecting = false;
      redirectId += 1;
      setSnapshot({ status: 'signed-out', epoch: snapshot.epoch, reason: 'user' });
      return;
    }
    if (hasSession() && readSignOutMarker() !== signOutMarkerAtSignIn) {
      endSessionLocally('user');
    }
  };

  const onStorage = (event: StorageEvent) => {
    if (disposed || event.key !== SIGNOUT_MARKER_KEY || event.newValue === null) {return;}
    if (hasSession() && event.newValue !== signOutMarkerAtSignIn) {
      endSessionLocally('user');
    }
  };

  if (oidc && typeof window !== 'undefined') {
    window.addEventListener('pageshow', onPageShow);
    cleanups.push(() => window.removeEventListener('pageshow', onPageShow));
    window.addEventListener('storage', onStorage);
    cleanups.push(() => window.removeEventListener('storage', onStorage));
    if (typeof BroadcastChannel !== 'undefined') {
      try {
        channel = new BroadcastChannel(`dataviz.auth:${oidc.appOrigin}:${oidc.authority}:${oidc.clientId}`);
        const onMessage = (event: MessageEvent<unknown>) => {
          if (disposed || typeof event.data !== 'object' || event.data === null) {return;}
          const data = event.data as Partial<SyncMessage>;
          if (data.source === instanceId) {return;}
          if (data.type === 'signed-out') {
            endSessionLocally('user');
          } else if (data.type === 'signed-in' && typeof data.subjectHash === 'string' && subjectHash && data.subjectHash !== subjectHash) {
            endSessionLocally('replaced');
          }
        };
        channel.addEventListener('message', onMessage);
        const active = channel;
        cleanups.push(() => {
          active.removeEventListener('message', onMessage);
          active.close();
          if (channel === active) {channel = undefined;}
        });
      } catch {
        channel = undefined;
      }
    }
  }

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

  const exchangeToken = async (current: UserManager, organizationId: string | null): Promise<User> => {
    if (!oidc) {throw new AuthFlowError('unavailable');}
    const user = await current.getUser();
    if (!user?.refresh_token) {throw new AuthFlowError('token_expired');}
    await validateMetadata(current, oidc);
    const next = await current.signinSilent({
      resource: oidc.resource,
      ...(organizationId ? { extraTokenParams: { organization_id: organizationId, scope: undefined } } : {}),
    });
    if (!next) {throw new AuthFlowError('token_expired');}
    const failure = claimFailure(next, false);
    if (failure) {throw new AuthFlowError(failure);}
    return next;
  };

  const cleanSession = async (reason: 'user' | 'expired' | 'rejected', pending: readonly unknown[]) => {
    await Promise.allSettled(pending);
    const current = await manager().catch(() => null);
    if (!current) {return;}
    const idTokenHint = reason === 'user' ? (await current.getUser().catch(() => null))?.id_token : undefined;
    if (reason === 'user') {await current.revokeTokens(['refresh_token']).catch(bestEffort);}
    await current.removeUser().catch(bestEffort);
    if (reason === 'user' && !disposed) {
      signoutRedirecting = true;
      await current.signoutRedirect(idTokenHint ? { id_token_hint: idTokenHint } : {}).catch(bestEffort);
    }
  };

  const endSession = (reason: 'user' | 'expired' | 'rejected', finalError?: AuthErrorCode): Promise<void> => {
    if (ending) {return ending;}
    if (!hasSession()) {return Promise.resolve();}
    redirectId += 1;
    if (reason !== 'expired') {markRestorable(false);}
    clearOrgMemory(reason !== 'expired');
    if (reason === 'user') {notifyRemoteSignOut();}
    subjectHash = null;
    signOutMarkerAtSignIn = null;
    const epoch = snapshot.epoch + 1;
    const pending = [refreshing, switchingOrg, ...pendingCallbacks.values()];
    const run = cleanSession(reason, pending).finally(() => {
      if (ending !== run) {return;}
      ending = undefined;
      signoutRedirecting = false;
      if (disposed) {return;}
      if (finalError) {setSnapshot({ status: 'error', epoch, code: finalError });}
      else {setSnapshot({ status: 'signed-out', epoch, reason });}
    });
    ending = run;
    setSnapshot({ status: 'signed-out', epoch, reason, pending: true });
    emit({ type: 'signed-out', epoch, reason });
    return run;
  };

  async function onAccessTokenExpired() {
    if (snapshot.status !== 'authenticated') {return;}
    if (oidc?.organizations && !activeOrganizationId) {return;}
    const epoch = snapshot.epoch;
    const current = await manager().catch(() => null);
    const user = await current?.getUser().catch(() => null);
    if (snapshot.epoch === epoch && !user?.refresh_token) {await endSession('expired');}
  }

  const refresh = (): Promise<string | undefined> => {
    refreshing ??= (async () => {
      const epoch = snapshot.epoch;
      const orgId = oidc?.organizations ? activeOrganizationId : null;
      try {
        if (oidc?.organizations && !orgId) {throw new AuthFlowError('token_expired');}
        const current = await manager();
        if (snapshot.epoch !== epoch || disposed) {return;}
        const next = await exchangeToken(current, orgId);
        return snapshot.epoch === epoch && !disposed ? next.access_token : undefined;
      } catch (error) {
        if (snapshot.epoch === epoch && !disposed) {
          const code = mapError(error, 'token_expired');
          void endSession('expired', isUnreachableError(code) ? code : undefined);
        }
        return;
      } finally {
        refreshing = undefined;
      }
    })();
    return refreshing;
  };

  const getAccessToken = async (): Promise<string | null | undefined> => {
    if (config.kind === 'local-demo') {return null;}
    if (!oidc || disposed || snapshot.status !== 'authenticated' || switching) {return undefined;}
    if (oidc.organizations && !activeOrganizationId) {return undefined;}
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
    redirectId += 1;
    if (!previous) {setSnapshot({ status: 'working', epoch: snapshot.epoch, action: 'completing' });}
    let exchanged = false;
    try {
      const current = await manager();
      await refreshing;
      await switchingOrg;
      if (!owned()) {return { ok: false, code: 'cancelled' };}
      await validateMetadata(current, oidc as OidcAuthConfig);
      if (!owned()) {return { ok: false, code: 'cancelled' };}
      const user = await current.signinRedirectCallback(href);
      if (!owned()) {return { ok: false, code: 'cancelled' };}
      exchanged = true;
      const failure = claimFailure(user, true);
      if (failure) {throw new AuthFlowError(failure);}
      const identity = identityOf(user);
      const nextHash = await hashSubject(identity.issuer, identity.subject);
      if (!owned()) {return { ok: false, code: 'cancelled' };}
      const state = user.state as { returnPath?: unknown; restoring?: unknown } | undefined;
      const returnPath = sanitizeReturnPath(state?.returnPath, returnPolicy as NonNullable<typeof returnPolicy>);

      if (oidc?.organizations) {
        const organizations = readOrganizationsFromClaims(user.profile as unknown as Record<string, unknown>);
        const storedOrg = state?.restoring === true ? readStoredOrg() : null;
        const matchedStored = storedOrg && organizations.some((org) => org.id === storedOrg) ? storedOrg : null;
        const chosenOrgId = organizations.length === 1 ? organizations[0].id : matchedStored;
        if (!chosenOrgId) {writeStoredOrg(null);}
        if (chosenOrgId) {
          await exchangeToken(current, chosenOrgId);
          if (!owned()) {return { ok: false, code: 'cancelled' };}
        }
        let epoch = snapshot.epoch + 1;
        if (previous && previous.identity.subject !== identity.subject) {
          emit({ type: 'signed-out', epoch, reason: 'replaced' });
          epoch += 1;
        }
        subjectHash = nextHash;
        signOutMarkerAtSignIn = readSignOutMarker();
        sessionOrganizations = organizations;
        activeOrganizationId = chosenOrgId;
        markRestorable(true);
        if (nextHash) {postSync({ type: 'signed-in', source: instanceId, subjectHash: nextHash });}
        if (organizations.length === 0) {
          setSnapshot({ status: 'authenticated', epoch, identity, organizations: [], organizationId: null, accessProblem: 'no_company' });
          return { ok: true, returnPath };
        }
        if (!chosenOrgId) {
          setSnapshot({ status: 'selecting-organization', epoch, identity, organizations });
          return { ok: true, returnPath };
        }
        writeStoredOrg(chosenOrgId);
        setSnapshot({ status: 'authenticated', epoch, identity, organizations, organizationId: chosenOrgId });
        emit({ type: 'signed-in', epoch });
        return { ok: true, returnPath };
      }

      let epoch = snapshot.epoch + 1;
      if (previous && previous.identity.subject !== identity.subject) {
        emit({ type: 'signed-out', epoch, reason: 'replaced' });
        epoch += 1;
      }
      subjectHash = nextHash;
      signOutMarkerAtSignIn = readSignOutMarker();
      setSnapshot({ status: 'authenticated', epoch, identity });
      emit({ type: 'signed-in', epoch });
      markRestorable(true);
      if (nextHash) {postSync({ type: 'signed-in', source: instanceId, subjectHash: nextHash });}
      return { ok: true, returnPath };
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
        clearOrgMemory(true);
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

  const selectOrganization = (organizationId: string): Promise<void> => {
    if (!oidc?.organizations || disposed || ending || switching) {return Promise.resolve();}
    if (snapshot.status !== 'authenticated' && snapshot.status !== 'selecting-organization') {return Promise.resolve();}
    const target = sessionOrganizations.find((org) => org.id === organizationId);
    if (!target) {return Promise.resolve();}
    if (snapshot.status === 'authenticated' && snapshot.organizationId === organizationId && !snapshot.accessProblem) {
      return Promise.resolve();
    }
    const { identity } = snapshot;
    const organizations = sessionOrganizations;
    const wasAuthenticated = snapshot.status === 'authenticated';
    const clearedEpoch = wasAuthenticated ? snapshot.epoch + 1 : snapshot.epoch;
    switching = true;
    activeOrganizationId = null;
    writeStoredOrg(null);
    setSnapshot({ status: 'selecting-organization', epoch: clearedEpoch, identity, organizations, pending: true });
    if (wasAuthenticated) {
      emit({ type: 'signed-out', epoch: clearedEpoch, reason: 'replaced' });
    }
    const run: Promise<void> = (async () => {
      try {
        await refreshing;
        if (disposed || ending || snapshot.epoch !== clearedEpoch) {return;}
        const current = await manager();
        if (disposed || ending || snapshot.epoch !== clearedEpoch) {return;}
        await exchangeToken(current, organizationId);
        if (disposed || ending || snapshot.epoch !== clearedEpoch) {return;}
        activeOrganizationId = organizationId;
        writeStoredOrg(organizationId);
        switching = false;
        const nextEpoch = clearedEpoch + 1;
        setSnapshot({ status: 'authenticated', epoch: nextEpoch, identity, organizations, organizationId });
        emit({ type: 'signed-in', epoch: nextEpoch });
      } catch (error) {
        if (disposed || ending || snapshot.epoch !== clearedEpoch) {return;}
        const code = mapError(error, 'token_expired');
        const nextEpoch = clearedEpoch + 1;
        markRestorable(false);
        clearOrgMemory(true);
        subjectHash = null;
        signOutMarkerAtSignIn = null;
        const current = await manager().catch(() => null);
        await current?.removeUser().catch(bestEffort);
        if (disposed || ending || snapshot.epoch !== clearedEpoch) {return;}
        switching = false;
        if (!wasAuthenticated) {
          emit({ type: 'signed-out', epoch: nextEpoch, reason: 'expired' });
        }
        if (isUnreachableError(code)) {
          setSnapshot({ status: 'error', epoch: nextEpoch, code });
        } else {
          setSnapshot({ status: 'signed-out', epoch: nextEpoch, reason: 'expired' });
        }
      } finally {
        switching = false;
      }
    })().finally(() => {
      if (switchingOrg === run) {switchingOrg = undefined;}
    });
    switchingOrg = run;
    return run;
  };

  const redirect = async (returnPath: string | undefined, restoring: boolean, signInOptions?: SignInOptions) => {
    if (!oidc || !returnPolicy || ending || disposed || snapshot.status === 'working' || hasSession()) {return;}
    let extraQueryParams: Record<string, string> | undefined;
    if (signInOptions?.directSignIn) {
      const matched = oidc.directSignIn.find((item) => item.provider === signInOptions.directSignIn);
      if (!matched) {return;}
      extraQueryParams = { direct_sign_in: matched.param };
    }
    const target = sanitizeReturnPath(returnPath, returnPolicy);
    const attempt = ++redirectId;
    const active = () => !disposed && !ending && redirectId === attempt;
    setSnapshot({ status: 'working', epoch: snapshot.epoch, action: 'redirecting' });
    try {
      const current = await manager();
      if (!active()) {return;}
      await validateMetadata(current, oidc);
      if (!active()) {return;}
      const prompt = restoring ? 'none' : signInOptions?.prompt;
      await current.signinRedirect({
        nonce: randomNonce(),
        state: { returnPath: target, ...(restoring ? { restoring } : {}) },
        ...(prompt ? { prompt } : {}),
        ...(extraQueryParams ? { extraQueryParams } : {}),
        extraTokenParams: { resource: oidc.resource },
        redirectMethod: 'assign',
      });
    } catch (error) {
      if (!active()) {return;}
      setSnapshot({ status: 'error', epoch: snapshot.epoch, code: mapError(error, 'unavailable') });
    }
  };

  const signIn = (returnPath?: string, signInOptions?: SignInOptions) => redirect(returnPath, false, signInOptions);

  const switchAccount = async (returnPath?: string) => {
    if (!oidc || !returnPolicy || ending || disposed || snapshot.status === 'working') {return;}
    if (hasSession()) {
      redirectId += 1;
      markRestorable(false);
      clearOrgMemory(true);
      subjectHash = null;
      signOutMarkerAtSignIn = null;
      const epoch = snapshot.epoch + 1;
      setSnapshot({ status: 'signed-out', epoch, reason: 'user' });
      emit({ type: 'signed-out', epoch, reason: 'user' });
      await manager().then((current) => current.removeUser()).catch(bestEffort);
      if (disposed || ending) {return;}
    }
    await redirect(returnPath, false, { prompt: 'login' });
  };

  const retryAccess = (returnPath?: string) => {
    if (disposed || ending || snapshot.status !== 'authenticated' || !snapshot.accessProblem) {return;}
    if (oidc?.organizations && !activeOrganizationId) {
      void (async () => {
        redirectId += 1;
        markRestorable(false);
        clearOrgMemory(true);
        subjectHash = null;
        signOutMarkerAtSignIn = null;
        const epoch = snapshot.epoch + 1;
        setSnapshot({ status: 'signed-out', epoch, reason: 'initial' });
        emit({ type: 'signed-out', epoch, reason: 'user' });
        await manager().then((current) => current.removeUser()).catch(bestEffort);
        if (!disposed && !ending) {await redirect(returnPath, false);}
      })();
      return;
    }
    const { epoch, identity, organizations, organizationId } = snapshot;
    setSnapshot({
      status: 'authenticated',
      epoch,
      identity,
      ...(organizations === undefined ? {} : { organizations }),
      ...(organizationId === undefined ? {} : { organizationId }),
    });
  };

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
      onUnauthorized: async (token) => {
        const user = await (await manager()).getUser().catch(() => null);
        if (user?.access_token === token) {void endSession('rejected');}
      },
      onAccessProblem: async (token, problem) => {
        const user = await (await manager()).getUser().catch(() => null);
        if (user?.access_token === token && !disposed && !ending && snapshot.status === 'authenticated' && snapshot.accessProblem !== problem) {
          setSnapshot({ ...snapshot, accessProblem: problem });
        }
      },
      onAuthorizedSuccess: async (token) => {
        if (disposed || ending || snapshot.status !== 'authenticated' || snapshot.accessProblem === undefined) {return;}
        const user = await (await manager()).getUser().catch(() => null);
        if (user?.access_token === token && !disposed && !ending && snapshot.status === 'authenticated' && snapshot.accessProblem !== undefined) {
          const { epoch, identity, organizations, organizationId } = snapshot;
          setSnapshot({
            status: 'authenticated',
            epoch,
            identity,
            ...(organizations === undefined ? {} : { organizations }),
            ...(organizationId === undefined ? {} : { organizationId }),
          });
        }
      },
      baseFetch: options.baseFetch,
    });

  return {
    config,
    getSnapshot: () => snapshot,
    subscribe: (listener) => { listeners.add(listener); return () => { listeners.delete(listener); }; },
    onSessionChange: (listener) => { sessionListeners.add(listener); return () => { sessionListeners.delete(listener); }; },
    signIn,
    switchAccount,
    selectOrganization,
    retryAccess,
    restoreSession,
    completeSignIn,
    signOut,
    getAccessToken,
    fetch: authorizedFetch,
    dispose: () => {
      disposed = true;
      redirectId += 1;
      for (const cleanup of cleanups.splice(0)) {cleanup();}
      listeners.clear();
      sessionListeners.clear();
      void managerPromise?.then((current) => current.events.unload()).catch(bestEffort);
    },
  };
}
