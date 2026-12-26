import { useEffect, useRef, useState } from 'react';
import type { AcceptedInvitation, WorkspaceApi } from './api';
import { errorMessage, roleName, workspaceCopy } from './copy';
import type { WorkspaceLocale } from './copy';
import './workspaces.css';

export function takeInviteToken(location: Pick<Location, 'hash' | 'pathname' | 'search'> = window.location,
  history: Pick<History, 'replaceState' | 'state'> = window.history): string | null {
  const params = new URLSearchParams(location.hash.replace(/^#/, ''));
  const token = params.get('invite');
  if (token === null) { return null; }
  params.delete('invite');
  const rest = params.toString();
  history.replaceState(history.state, '', `${location.pathname}${location.search}${rest ? `#${rest}` : ''}`);
  return /^[A-Za-z0-9_-]{32,128}$/.test(token) ? token : '';
}

interface InvitationAcceptProps {
  api: WorkspaceApi;
  locale: WorkspaceLocale;
  readToken?: () => string | null;
  continueHref?: string;
  onAccepted?: (result: AcceptedInvitation) => void;
}

type State = { status: 'missing' } | { status: 'ready' } | { status: 'accepting' } | { status: 'accepted'; result: AcceptedInvitation } | { status: 'error'; message: string };

export function InvitationAccept({ api, locale, readToken = takeInviteToken, continueHref, onAccepted }: InvitationAcceptProps) {
  const t = workspaceCopy[locale];
  const token = useRef<string | null>(null);
  const [state, setState] = useState<State>({ status: 'ready' });
  const heading = useRef<HTMLHeadingElement>(null);
  useEffect(() => {
    if (token.current === null) { token.current = readToken(); }
    if (!token.current) { setState({ status: 'missing' }); }
    heading.current?.focus();
  }, [readToken]);
  const accept = async () => {
    const value = token.current;
    if (!value) { return; }
    setState({ status: 'accepting' });
    try {
      const result = await api.acceptInvitation(value);
      token.current = null;
      setState({ result, status: 'accepted' });
      onAccepted?.(result);
    } catch (error) {
      const code = (error as { code?: string }).code;
      if (code === 'INVITATION_USED' || code === 'INVITATION_EXPIRED' || code === 'INVITATION_INVALID') { token.current = null; }
      setState({ message: errorMessage(t, error), status: 'error' });
    }
  };
  return <section className="dv-ws dv-ws-accept" aria-labelledby="dv-ws-accept-title">
    <h1 id="dv-ws-accept-title" ref={heading} tabIndex={-1}>{t.acceptTitle}</h1>
    {state.status === 'missing' && <p role="alert">{t.missingInvite}</p>}
    {(state.status === 'ready' || state.status === 'accepting') && <>
      <p>{t.acceptPrompt}</p>
      <button type="button" className="dv-ws-primary" disabled={state.status === 'accepting'} onClick={accept}>{state.status === 'accepting' ? t.accepting : t.accept}</button>
    </>}
    {state.status === 'accepted' && <>
      <p role="status">{state.result.scope === 'project' ? t.acceptedProject(roleName(t, state.result.role).toLowerCase(), state.result.project_name) : t.acceptedWorkspace(roleName(t, state.result.role).toLowerCase(), state.result.workspace_name)}</p>
      {continueHref && <a className="dv-ws-primary" href={continueHref}>{t.continue}</a>}
    </>}
    {state.status === 'error' && <div role="alert" className="dv-ws-error">
      <p>{state.message}</p>
      {token.current && <button type="button" onClick={accept}>{t.retry}</button>}
    </div>}
  </section>;
}
