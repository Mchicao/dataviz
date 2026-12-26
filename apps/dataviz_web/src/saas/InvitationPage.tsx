import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { SignInPanel, useAuth } from '../auth/AuthProvider';
import { InvitationAccept, takeInviteToken } from '../workspaces/InvitationAccept';
import type { AuthController } from '../auth/controller';
import { workspaceApi } from './workspaceApi';

const INVITE_TOKEN = /^[A-Za-z0-9_-]{32,128}$/;

export function pastedInviteToken(input: string, origin: string): string | null {
  let value = input.trim();
  try {
    const url = new URL(value);
    value = url.origin === origin && url.pathname === '/app/invitations/accept' ? new URLSearchParams(url.hash.slice(1)).get('invite') ?? '' : '';
  } catch {}
  return INVITE_TOKEN.test(value) ? value : null;
}

export function InvitationPage({ controller, apiBase, locale }: { controller: AuthController; apiBase: string; locale: 'en' | 'es' }) {
  const api = useMemo(() => workspaceApi(controller, apiBase), [controller, apiBase]);
  const { snapshot } = useAuth();
  const initial = useRef<string | null | undefined>(undefined);
  const [token, setToken] = useState<string | null>(null);
  const [draft, setDraft] = useState('');
  const [invalid, setInvalid] = useState(false);
  const input = useRef<HTMLInputElement>(null);
  useEffect(() => {
    if (initial.current === undefined) { initial.current = takeInviteToken(); }
    setToken(initial.current || null);
    setInvalid(initial.current === '');
  }, []);
  const readToken = useCallback(() => token, [token]);
  const es = locale === 'es';
  if (snapshot.status === 'disabled' || snapshot.status === 'local-demo') {
    return <SignInPanel locale={locale} />;
  }
  if (snapshot.status !== 'authenticated') {
    return <><SignInPanel locale={locale} returnPath="/app/invitations/accept" />
      <p className="dv-saas-note">{es ? 'Después de iniciar sesión, vuelve a pegar aquí el enlace de invitación. No se guarda durante la redirección.' : 'After signing in, paste the invitation link here again. It is not stored across the redirect.'}</p></>;
  }
  if (token) {
    return <>
      <InvitationAccept api={api} locale={locale} readToken={readToken} continueHref="/app" />
      <div className="dv-ws"><button type="button" onClick={() => { initial.current = null; setToken(null); setInvalid(false); }}>
        {es ? 'Usar otra invitación' : 'Use a different invitation'}</button></div>
    </>;
  }
  return <section className="dv-ws" aria-labelledby="saas-invitation-title"><h1 id="saas-invitation-title">{es ? 'Aceptar invitación' : 'Accept invitation'}</h1>
    <form onSubmit={(event) => {
      event.preventDefault();
      const value = pastedInviteToken(draft, location.origin);
      if (!value) { setInvalid(true); input.current?.focus(); return; }
      setDraft(''); setInvalid(false); setToken(value);
    }}>
      <label htmlFor="saas-invitation">{es ? 'Enlace o código de invitación' : 'Invitation link or code'}</label>
      <input id="saas-invitation" ref={input} value={draft} onChange={(event) => setDraft(event.target.value)} autoComplete="off" spellCheck={false} maxLength={2048}
        aria-invalid={invalid} aria-describedby={invalid ? 'saas-invitation-error' : undefined} />
      <button type="submit" disabled={!draft.trim()}>{es ? 'Revisar invitación' : 'Review invitation'}</button>
      {invalid && <p id="saas-invitation-error" role="alert">{es ? 'La invitación no es válida. Pega el enlace completo que recibiste.' : 'The invitation is not valid. Paste the full link you received.'}</p>}
    </form>
  </section>;
}
