import { createContext, useContext, useEffect, useId, useRef, useState, useSyncExternalStore } from 'react';
import type { ReactNode } from 'react';
import type { AuthController, AuthErrorCode, AuthSnapshot } from './controller';
import { authCopy } from './copy';
import type { AuthLocale } from './copy';
import '../skeleton/base.css';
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

function isAlertSnapshot(snapshot: AuthSnapshot): boolean {
  return snapshot.status === 'error'
    || (snapshot.status === 'authenticated' && snapshot.accessProblem !== undefined)
    || (snapshot.status === 'signed-out' && (snapshot.reason === 'rejected' || snapshot.reason === 'replaced'));
}

function shouldFocusHeading(snapshot: AuthSnapshot): boolean {
  return isAlertSnapshot(snapshot) || snapshot.status === 'selecting-organization';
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
  if (snapshot.status === 'authenticated' && snapshot.accessProblem) {return copy.accessProblems[snapshot.accessProblem].message;}
  if (snapshot.status === 'selecting-organization') {return snapshot.pending ? copy.switchingCompany : copy.chooseCompanyMessage;}
  return null;
}

function panelKey(snapshot: AuthSnapshot): string {
  if (snapshot.status === 'authenticated' && snapshot.accessProblem) {return `access:${snapshot.accessProblem}`;}
  if (snapshot.status === 'selecting-organization') {return 'selecting-organization';}
  if (snapshot.status === 'error') {return `error:${snapshot.code}`;}
  if (snapshot.status === 'signed-out') {return `signed-out:${snapshot.reason}`;}
  return snapshot.status;
}

export function SignInPanel({ locale = 'en', returnPath, invitationHref }: { locale?: AuthLocale; returnPath?: string; invitationHref?: string }) {
  const { controller, snapshot } = useAuth();
  const copy = authCopy(locale);
  const headingRef = useRef<HTMLHeadingElement>(null);
  const stateKey = panelKey(snapshot);
  const alertState = isAlertSnapshot(snapshot);
  const focusHeading = shouldFocusHeading(snapshot);
  const lastFocused = useRef<string | null>(null);

  useEffect(() => {
    if (focusHeading && lastFocused.current !== stateKey) {
      lastFocused.current = stateKey;
      headingRef.current?.focus();
    } else if (!focusHeading) {
      lastFocused.current = null;
    }
  }, [focusHeading, stateKey]);

  if (snapshot.status === 'authenticated' && !snapshot.accessProblem) {return null;}

  if (snapshot.status === 'selecting-organization') {
    const busy = snapshot.pending === true;
    const identity = snapshot.identity.email ?? snapshot.identity.displayName;
    return (
      <section className="dv-auth" aria-busy={busy} aria-labelledby="dv-auth-heading">
        <h1 id="dv-auth-heading" ref={headingRef} tabIndex={-1}>{copy.chooseCompany}</h1>
        {identity ? <p className="dv-auth-account">{identity}</p> : null}
        <p role="status" className="dv-auth-status">{busy ? copy.switchingCompany : copy.chooseCompanyMessage}</p>
        <ul className="dv-auth-org-list">
          {snapshot.organizations.map((org) => (
            <li key={org.id}>
              <button
                type="button"
                className="dv-auth-provider"
                disabled={busy}
                onClick={() => { void controller.selectOrganization(org.id); }}
              >
                {org.name}
              </button>
            </li>
          ))}
        </ul>
        <div className="dv-auth-actions">
          <button type="button" disabled={busy} onClick={() => { void controller.switchAccount(returnPath); }}>{copy.useAnotherAccount}</button>
          <button type="button" disabled={busy} onClick={() => { void controller.signOut(); }}>{copy.signOut}</button>
        </div>
      </section>
    );
  }

  if (snapshot.status === 'authenticated' && snapshot.accessProblem) {
    const problem = snapshot.accessProblem;
    const problemCopy = copy.accessProblems[problem];
    const identity = snapshot.identity.email ?? snapshot.identity.displayName;
    return (
      <section className="dv-auth" aria-labelledby="dv-auth-heading">
        <h1 id="dv-auth-heading" ref={headingRef} tabIndex={-1}>{problemCopy.heading}</h1>
        {identity ? <p className="dv-auth-account">{identity}</p> : null}
        <p role="alert" className="dv-auth-alert">{problemCopy.message}</p>
        <div className="dv-auth-actions">
          <button type="button" className="dv-auth-primary" onClick={() => { controller.retryAccess(returnPath); }}>{copy.tryAgain}</button>
          {problem === 'no_role' && invitationHref ? (
            <a className="dv-auth-link-button" href={invitationHref}>{copy.acceptInvitation}</a>
          ) : null}
          <button type="button" onClick={() => { void controller.switchAccount(returnPath); }}>{copy.useAnotherAccount}</button>
          <button type="button" onClick={() => { void controller.signOut(); }}>{copy.signOut}</button>
        </div>
      </section>
    );
  }

  const canSignIn = snapshot.status === 'signed-out' || snapshot.status === 'error';
  const busy = snapshot.status === 'working' || (snapshot.status === 'signed-out' && snapshot.pending === true);
  const directOptions = controller.config.kind === 'oidc' ? controller.config.directSignIn : [];
  const showSwitchAccount = controller.config.kind === 'oidc'
    && (snapshot.status === 'error' || (snapshot.status === 'signed-out' && (snapshot.reason === 'rejected' || snapshot.reason === 'replaced')));
  const primarySignIn = () => {
    if (returnPath === undefined) {void controller.signIn();}
    else {void controller.signIn(returnPath);}
  };

  return (
    <section className="dv-auth" aria-busy={busy} aria-labelledby="dv-auth-heading">
      <h1 id="dv-auth-heading" ref={headingRef} tabIndex={-1}>{copy.heading}</h1>
      <p role={alertState ? 'alert' : 'status'} className={alertState ? 'dv-auth-alert' : 'dv-auth-status'}>
        {statusMessage(snapshot, locale)}
      </p>
      {canSignIn || busy ? (
        directOptions.length > 0 ? (
          <div className="dv-auth-providers">
            {directOptions.map((option) => (
              <button
                key={option.provider}
                type="button"
                className="dv-auth-provider"
                disabled={busy}
                onClick={() => { void controller.signIn(returnPath, { directSignIn: option.provider }); }}
              >
                {copy.directSignIn[option.provider]}
              </button>
            ))}
            <div className="dv-auth-divider" aria-hidden="true"><span>{copy.or}</span></div>
            <button type="button" className="dv-auth-primary" disabled={busy} onClick={primarySignIn}>
              {copy.companyAccount}
            </button>
            {showSwitchAccount ? (
              <button type="button" disabled={busy} onClick={() => { void controller.switchAccount(returnPath); }}>
                {copy.useAnotherAccount}
              </button>
            ) : null}
          </div>
        ) : (
          <div className="dv-auth-actions">
            <button type="button" className="dv-auth-primary" disabled={busy} onClick={primarySignIn}>
              {snapshot.status === 'error' ? copy.retry : copy.signIn}
            </button>
            {showSwitchAccount ? (
              <button type="button" disabled={busy} onClick={() => { void controller.switchAccount(returnPath); }}>
                {copy.useAnotherAccount}
              </button>
            ) : null}
          </div>
        )
      ) : null}
    </section>
  );
}

export function RequireAuth({ children, locale = 'en', returnPath, invitationHref }: {
  children: ReactNode; locale?: AuthLocale; returnPath?: string; invitationHref?: string;
}) {
  const { controller, snapshot } = useAuth();
  const canRestore = snapshot.status === 'signed-out' && snapshot.reason === 'initial';
  useEffect(() => {
    if (canRestore) {void controller.restoreSession(returnPath);}
  }, [canRestore, controller, returnPath]);
  if ((snapshot.status === 'authenticated' && !snapshot.accessProblem) || snapshot.status === 'local-demo') {return <>{children}</>;}
  return <SignInPanel locale={locale} returnPath={returnPath} invitationHref={invitationHref} />;
}

export function OrganizationSwitcher({ locale = 'en' }: { locale?: AuthLocale }) {
  const { controller, snapshot } = useAuth();
  const selectId = useId();
  if (snapshot.status !== 'authenticated' || !snapshot.organizations || snapshot.organizations.length <= 1 || !snapshot.organizationId) {
    return null;
  }
  const copy = authCopy(locale);
  return (
    <label className="dv-auth-org-switcher" htmlFor={selectId}>
      <span>{copy.companyLabel}</span>
      <select
        id={selectId}
        value={snapshot.organizationId}
        onChange={(event) => { void controller.selectOrganization(event.target.value); }}
      >
        {snapshot.organizations.map((org) => (
          <option key={org.id} value={org.id}>{org.name}</option>
        ))}
      </select>
    </label>
  );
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
  const headingRef = useRef<HTMLHeadingElement>(null);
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

  const activeError = failure ? (snapshot.status === 'error' ? snapshot.code : failure) : null;
  useEffect(() => {
    if (activeError) {headingRef.current?.focus();}
  }, [activeError]);

  if (!activeError) {
    return (
      <section className="dv-auth" aria-busy="true" data-skeleton="auth-card">
        <p role="status" className="dv-auth-status">{copy.completing}</p>
        <div aria-hidden="true" className="dv-skel-stack" style={{ marginTop: 12 }}>
          <span className="dv-skel dv-skel-heading dv-skel-w-md" />
          <span className="dv-skel dv-skel--soft dv-skel-text dv-skel-w-xl" />
          <span className="dv-skel" style={{ height: 44 }} />
        </div>
      </section>
    );
  }
  const busy = snapshot.status === 'working' || (snapshot.status === 'signed-out' && snapshot.pending === true);
  return (
    <section className="dv-auth" aria-busy={busy} aria-labelledby="dv-auth-heading">
      <h1 id="dv-auth-heading" ref={headingRef} tabIndex={-1}>{copy.heading}</h1>
      <p role="alert" className="dv-auth-alert">{copy.errors[activeError]}</p>
      <div className="dv-auth-actions">
        {controller.config.kind === 'oidc' && snapshot.status !== 'authenticated' ? (
          <button type="button" className="dv-auth-primary" disabled={busy} onClick={() => { void controller.signIn(); }}>{copy.retry}</button>
        ) : null}
        <a className="dv-auth-link" href={homePath}>{copy.home}</a>
      </div>
    </section>
  );
}
