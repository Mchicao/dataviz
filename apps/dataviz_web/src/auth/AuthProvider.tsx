import { createContext, useContext, useEffect, useMemo, useRef, useState, useSyncExternalStore } from 'react';
import type { ReactNode } from 'react';
import { workspaceIdentity } from './controller';
import type { AuthController, AuthErrorCode, AuthSnapshot, WorkspaceIdentity } from './controller';
import { authCopy } from './copy';
import type { AuthLocale } from './copy';
import './auth.css';

const AuthContext = createContext<AuthController | null>(null);

export function AuthProvider({ controller, children }: { controller: AuthController; children: ReactNode }) {
  return <AuthContext.Provider value={controller}>{children}</AuthContext.Provider>;
}

export function useAuth(): { controller: AuthController; snapshot: AuthSnapshot } {
  const controller = useContext(AuthContext);
  if (!controller) {throw new Error('useAuth requires an AuthProvider');}
  const snapshot = useSyncExternalStore(controller.subscribe, controller.getSnapshot, controller.getSnapshot);
  return { controller, snapshot };
}

export function useWorkspaceIdentity(): WorkspaceIdentity | null {
  const { snapshot } = useAuth();
  return useMemo(() => workspaceIdentity(snapshot), [snapshot]);
}

function statusMessage(snapshot: AuthSnapshot, locale: AuthLocale): string | null {
  const copy = authCopy(locale);
  if (snapshot.status === 'disabled') {
    if (snapshot.reason === 'unconfigured') {return copy.unconfigured;}
    return snapshot.reason === 'disabled' ? copy.disabled : copy.invalidConfig;
  }
  if (snapshot.status === 'local-demo') {return copy.localDemo;}
  if (snapshot.status === 'signed-out') {return copy.signedOut[snapshot.reason];}
  if (snapshot.status === 'working') {return snapshot.action === 'redirecting' ? copy.redirecting : copy.completing;}
  if (snapshot.status === 'error') {return copy.errors[snapshot.code];}
  return null;
}

export function SignInPanel({ locale = 'en', returnPath }: { locale?: AuthLocale; returnPath?: string }) {
  const { controller, snapshot } = useAuth();
  const copy = authCopy(locale);
  if (snapshot.status === 'authenticated') {return null;}
  const canSignIn = snapshot.status === 'signed-out' || snapshot.status === 'error';
  const busy = snapshot.status === 'working' || (snapshot.status === 'signed-out' && snapshot.pending === true);
  return (
    <section className="dv-auth" aria-busy={busy}>
      <h1>{copy.heading}</h1>
      <p role={snapshot.status === 'error' ? 'alert' : 'status'}>{statusMessage(snapshot, locale)}</p>
      {canSignIn || busy ? (
        <button type="button" disabled={busy} onClick={() => { void controller.signIn(returnPath); }}>
          {snapshot.status === 'error' ? copy.retry : copy.signIn}
        </button>
      ) : null}
    </section>
  );
}

export function RequireAuth({ children, locale = 'en', returnPath }: { children: ReactNode; locale?: AuthLocale; returnPath?: string }) {
  const { controller, snapshot } = useAuth();
  const canRestore = snapshot.status === 'signed-out' && snapshot.reason === 'initial';
  useEffect(() => {
    if (canRestore) {void controller.restoreSession(returnPath);}
  }, [canRestore, controller, returnPath]);
  if (snapshot.status === 'authenticated' || snapshot.status === 'local-demo') {return <>{children}</>;}
  return <SignInPanel locale={locale} returnPath={returnPath} />;
}

export function SignOutButton({ locale = 'en' }: { locale?: AuthLocale }) {
  const { controller, snapshot } = useAuth();
  if (snapshot.status !== 'authenticated') {return null;}
  const { displayName, email } = snapshot.identity;
  const identity = displayName ?? email;
  return <>{identity && <span className="dv-auth-identity" title={email ?? identity}>{identity}</span>}
    <button type="button" className="dv-auth-signout" onClick={() => { void controller.signOut(); }}>{authCopy(locale).signOut}</button></>;
}

interface AuthCallbackPageProps {
  readonly locale?: AuthLocale;
  readonly onComplete: (returnPath: string) => void;
  readonly callbackUrl?: string;
  readonly replaceUrl?: (path: string) => void;
  readonly homePath?: string;
}

function replaceHistory(path: string) {
  window.history.replaceState(null, '', path);
}

export function AuthCallbackPage({ locale = 'en', onComplete, callbackUrl, replaceUrl = replaceHistory, homePath = '/' }: AuthCallbackPageProps) {
  const { controller, snapshot } = useAuth();
  const [href] = useState(() => callbackUrl ?? window.location.href);
  const [failure, setFailure] = useState<AuthErrorCode | null>(null);
  const copy = authCopy(locale);
  const handlers = useRef({ onComplete, replaceUrl, homePath });
  handlers.current = { onComplete, replaceUrl, homePath };

  useEffect(() => {
    let active = true;
    const pending = controller.completeSignIn(href);
    const { replaceUrl: replace, homePath: home } = handlers.current;
    replace(controller.config.kind === 'oidc' ? controller.config.callbackPath : home);
    void pending.then((result) => {
      if (!active) {return;}
      if (result.returnPath !== undefined) {handlers.current.onComplete(result.returnPath);}
      else if (!result.ok) {setFailure(result.code);}
    });
    return () => { active = false; };
  }, [controller, href]);

  if (!failure) {
    return <section className="dv-auth" aria-busy="true"><p role="status">{copy.completing}</p></section>;
  }
  return (
    <section className="dv-auth">
      <h1>{copy.heading}</h1>
      <p role="alert">{copy.errors[failure]}</p>
      <div className="dv-auth-actions">
        {controller.config.kind === 'oidc' && snapshot.status !== 'authenticated' ? (
          <button type="button" disabled={snapshot.status === 'signed-out' && snapshot.pending === true} onClick={() => { void controller.signIn(); }}>{copy.retry}</button>
        ) : null}
        <a href={homePath}>{copy.home}</a>
      </div>
    </section>
  );
}
