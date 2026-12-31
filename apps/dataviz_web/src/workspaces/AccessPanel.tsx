import React, { useCallback, useEffect, useId, useLayoutEffect, useMemo, useRef, useState } from 'react';
import { usePanelFocus } from '../usePanelFocus';
import { useReturnFocus } from '../useReturnFocus';
import { DataRoles } from './DataRoles';
import type { InvitableRole, Invitation, IssuedInvitation, Member, MemberTarget, WorkspaceApi, WorkspaceRole } from './api';
import { errorMessage, formatDate, roleName, workspaceCopy } from './copy';
import type { WorkspaceCopy, WorkspaceLocale } from './copy';
import { personName } from './people';
import { WorkspaceTableSkeleton } from '../skeleton/WorkspaceSkeletons';

interface AccessPanelProps {
  api: WorkspaceApi;
  locale: WorkspaceLocale;
  target: MemberTarget;
  title: string;
  onClose: () => void;
}

type Load = { status: 'loading' } | { status: 'error'; error: unknown } | { status: 'ready' };
const ROLES: WorkspaceRole[] = ['viewer', 'editor', 'owner'];
const EXPIRY_DAYS = [1, 3, 7];

function MemberRow({ member, name, t, busy, onSave, onRemove }: {
  member: Member; name: string; t: WorkspaceCopy; busy: boolean;
  onSave: (member: Member, role: WorkspaceRole) => void; onRemove: (member: Member) => void;
}) {
  const [role, setRole] = useState<WorkspaceRole | ''>(member.role ?? '');
  const [confirming, setConfirming] = useState(false);
  const [row, returnFocus] = useReturnFocus<HTMLTableRowElement>();
  const selectId = useId();
  const confirm = (next: boolean) => { setConfirming(next); returnFocus(`[data-focus="${next ? 'cancel' : 'remove'}"]`); };
  return <tr ref={row}>
    <th scope="row"><span className="dv-ws-id" title={member.principal_id}>{name}</span> {member.is_self && <span>{t.you}</span>}
      {member.permissions.length > 0 && <div className="dv-ws-muted">{t.directPermissions(member.permissions.join(', '))}</div>}</th>
    <td data-label={t.inviteRole}>
      <label className="dv-ws-visually-hidden" htmlFor={selectId}>{t.roleLabel(name)}</label>
      <select id={selectId} value={role} disabled={busy} onChange={(event) => setRole(event.target.value as WorkspaceRole)}>
        {member.role === null && <option value="" disabled>{t.role.none}</option>}
        {ROLES.map((item) => <option key={item} value={item}>{t.role[item]}</option>)}
      </select>
    </td>
    <td className="dv-ws-actions">
      {role !== '' && role !== member.role && <button type="button" disabled={busy} onClick={() => onSave(member, role)}>{busy ? t.saving : t.save}</button>}
      {confirming
        ? <><button type="button" className="dv-ws-danger" disabled={busy} onClick={() => onRemove(member)} aria-label={t.confirmRemove(name)}>{t.remove}</button>
          <button type="button" data-focus="cancel" aria-describedby={`${selectId}-confirm`} disabled={busy} onClick={() => confirm(false)}>{t.cancel}</button></>
        : <button type="button" data-focus="remove" disabled={busy} onClick={() => confirm(true)}>{t.remove}</button>}
      {confirming && <p className="dv-ws-muted" role="note" id={`${selectId}-confirm`}>{t.confirmRemove(name)}</p>}
    </td>
  </tr>;
}

function IssuedLink({ issued, t }: { issued: IssuedInvitation; t: WorkspaceCopy }) {
  const [copyState, setCopyState] = useState<'idle' | 'copied' | 'failed'>('idle');
  const value = issued.accept_url ?? `${location.origin}/app/invitations/accept#invite=${encodeURIComponent(issued.token)}`;
  const inputId = useId();
  const copy = async () => {
    try { await navigator.clipboard.writeText(value); setCopyState('copied'); }
    catch { setCopyState('failed'); }
  };
  const status = issued.delivery.status;
  return <div className="dv-ws-issued">
    <label htmlFor={inputId}>{t.linkReady}</label>
    <div className="dv-ws-row">
      <input id={inputId} readOnly value={value} onFocus={(event) => event.currentTarget.select()} spellCheck={false} autoComplete="off" />
      <button type="button" onClick={copy}>{t.copy}</button>
    </div>
    <p role="status">{copyState === 'copied' ? t.copied : copyState === 'failed' ? t.copyFailed : status === 'sent' ? t.delivered : status === 'failed' ? t.deliveryFailed : t.notDelivered}</p>
  </div>;
}

export function accessTargetKey(target: MemberTarget): string {
  return JSON.stringify([target.workspaceId, target.projectId ?? null]);
}

export function AccessPanel(props: AccessPanelProps) {
  return <AccessPanelSession key={accessTargetKey(props.target)} {...props} />;
}

function AccessPanelSession({ api, locale, target: requested, title, onClose }: AccessPanelProps) {
  const t = workspaceCopy[locale];
  const { workspaceId, projectId } = requested;
  const target = useMemo<MemberTarget>(() => (projectId === undefined ? { workspaceId } : { projectId, workspaceId }), [workspaceId, projectId]);
  const panel = usePanelFocus<HTMLElement>(true, 'h2');
  const [membersLoad, setMembersLoad] = useState<Load>({ status: 'loading' });
  const [invitationsLoad, setInvitationsLoad] = useState<Load>({ status: 'loading' });
  const [members, setMembers] = useState<Member[]>([]);
  const [cursor, setCursor] = useState<string | null>(null);
  const [invitations, setInvitations] = useState<Invitation[]>([]);
  const [busy, setBusy] = useState(false);
  const [notice, setNotice] = useState<{ text: string; error: boolean } | null>(null);
  const [issued, setIssued] = useState<IssuedInvitation | null>(null);
  const [inviteRole, setInviteRole] = useState<InvitableRole>('viewer');
  const [expiryDays, setExpiryDays] = useState(3);
  const [label, setLabel] = useState('');
  const [pin, setPin] = useState('');
  const membersController = useRef<AbortController | null>(null);
  const invitationsController = useRef<AbortController | null>(null);
  const operation = useRef<AbortController | null>(null);
  const ids = { role: useId(), expiry: useId(), label: useId(), pin: useId() };

  const reloadMembers = useCallback(async () => {
    membersController.current?.abort();
    const current = new AbortController();
    membersController.current = current;
    setMembersLoad({ status: 'loading' });
    try {
      const page = await api.listMembers(target, null, current.signal);
      if (current.signal.aborted) { return; }
      setMembers(page.items);
      setCursor(page.next_cursor);
      setMembersLoad({ status: 'ready' });
    } catch (error) {
      if (!current.signal.aborted) { setMembersLoad({ error, status: 'error' }); }
    }
  }, [api, target]);

  const reloadInvitations = useCallback(async () => {
    invitationsController.current?.abort();
    const current = new AbortController();
    invitationsController.current = current;
    setInvitationsLoad({ status: 'loading' });
    try {
      const pending = await api.listInvitations(target, current.signal);
      if (current.signal.aborted) { return; }
      setInvitations(pending);
      setInvitationsLoad({ status: 'ready' });
    } catch (error) {
      if (!current.signal.aborted) { setInvitationsLoad({ error, status: 'error' }); }
    }
  }, [api, target]);

  const reload = useCallback(async () => {
    await Promise.all([reloadMembers(), reloadInvitations()]);
  }, [reloadMembers, reloadInvitations]);

  useLayoutEffect(() => () => operation.current?.abort(), []);

  useEffect(() => {
    void reloadMembers();
    void reloadInvitations();
    return () => {
      membersController.current?.abort();
      invitationsController.current?.abort();
    };
  }, [reloadMembers, reloadInvitations]);

  const run = async (action: (signal: AbortSignal) => Promise<string>, reloadOnConflict = true) => {
    if (operation.current) {return;}
    const current = new AbortController();
    operation.current = current;
    setBusy(true);
    setNotice(null);
    try {
      const message = await action(current.signal);
      if (!current.signal.aborted) {setNotice({ error: false, text: message });}
    } catch (error) {
      if (current.signal.aborted) {return;}
      setNotice({ error: true, text: errorMessage(t, error) });
      const code = (error as { code?: string } | null)?.code;
      if (reloadOnConflict && (code === 'MEMBERSHIP_CONFLICT' || code === 'MEMBER_NOT_FOUND')) {await reload();}
    }
    if (operation.current === current) {
      operation.current = null;
      if (!current.signal.aborted) {setBusy(false);}
    }
  };

  const saveRole = (member: Member, role: WorkspaceRole) => run(async (signal) => {
    await api.setRole(target, { expectedRole: member.role, principalId: member.principal_id, role }, signal);
    signal.throwIfAborted();
    setMembers((items) => items.map((item) => item.principal_id === member.principal_id ? { ...item, role } : item));
    return t.roleSaved(personName(members, member.principal_id));
  });

  const remove = (member: Member) => run(async (signal) => {
    const name = personName(members, member.principal_id);
    const change = await api.removeMember(target, { expectedRole: member.role, principalId: member.principal_id }, signal);
    signal.throwIfAborted();
    setMembers((items) => items.filter((item) => item.principal_id !== member.principal_id));
    return change.retains_workspace_access ? t.removedKeepsWorkspace(name) : t.removed(name);
  });

  const loadMore = () => run(async (signal) => {
    const page = await api.listMembers(target, cursor, signal);
    signal.throwIfAborted();
    setMembers((items) => [...items, ...page.items]);
    setCursor(page.next_cursor);
    return '';
  }, false);

  const createInvite = (event: React.FormEvent) => {
    event.preventDefault();
    void run(async (signal) => {
      const result = await api.createInvitation(target, { inviteePrincipalId: pin, label, role: inviteRole, ttlHours: expiryDays * 24 }, signal);
      signal.throwIfAborted();
      setIssued(result);
      setInvitations((items) => [result.invitation, ...items]);
      setLabel('');
      setPin('');
      return '';
    }, false);
  };

  const revoke = (invitation: Invitation) => run(async (signal) => {
    await api.revokeInvitation(target, invitation.id, signal);
    signal.throwIfAborted();
    setInvitations((items) => items.filter((item) => item.id !== invitation.id));
    if (issued?.invitation.id === invitation.id) { setIssued(null); }
    return t.revoked;
  }, false);

  return <section className="dv-ws-panel" role="dialog" ref={panel} aria-labelledby={`${ids.role}-title`} onKeyDown={(event) => {
    if (event.key === 'Escape' && !event.defaultPrevented && !event.nativeEvent.isComposing) {
      event.stopPropagation();
      onClose();
    }
  }}>
    <header className="dv-ws-row dv-ws-between">
      <h2 id={`${ids.role}-title`} tabIndex={-1}>{title}</h2>
      <button type="button" onClick={onClose}>{t.close}</button>
    </header>
    {notice?.text && <p role={notice.error ? 'alert' : 'status'} className={notice.error ? 'dv-ws-error' : undefined}>{notice.text}</p>}
    {membersLoad.status === 'loading' && (
      <WorkspaceTableSkeleton columns={[t.member, t.inviteRole, t.actions]} label={t.loading} rows={3} />
    )}
    {membersLoad.status === 'error' && (
      <div role="alert" className="dv-ws-error"><p>{errorMessage(t, membersLoad.error)}</p><button type="button" onClick={() => { void reloadMembers(); }}>{t.retry}</button></div>
    )}
    {membersLoad.status === 'ready' && <>
      <div className="dv-ws-table">
        <table>
          <caption>{t.members}</caption>
          <thead><tr><th scope="col">{t.member}</th><th scope="col">{t.inviteRole}</th><th scope="col">{t.actions}</th></tr></thead>
          <tbody>{members.map((member) => <MemberRow key={`${member.role}:${member.principal_id}`} member={member} name={personName(members, member.principal_id)} t={t} busy={busy} onSave={saveRole} onRemove={remove} />)}</tbody>
        </table>
      </div>
      {cursor && <button type="button" disabled={busy} onClick={loadMore}>{t.loadMore}</button>}
      {projectId !== undefined && <DataRoles api={api} projectId={projectId} workspaceId={workspaceId} t={t} members={members} />}
    </>}

    <h3>{t.pending}</h3>
    {invitationsLoad.status === 'loading' && (
      <WorkspaceTableSkeleton columns={[t.invitedFor, t.inviteRole, t.expires, t.actions]} rows={2} />
    )}
    {invitationsLoad.status === 'error' && (
      <div role="alert" className="dv-ws-error"><p>{errorMessage(t, invitationsLoad.error)}</p><button type="button" onClick={() => { void reloadInvitations(); }}>{t.retry}</button></div>
    )}
    {invitationsLoad.status === 'ready' && (
      invitations.length === 0 ? <p className="dv-ws-muted">{t.noPending}</p> : <div className="dv-ws-table"><table>
        <thead><tr><th scope="col">{t.invitedFor}</th><th scope="col">{t.inviteRole}</th><th scope="col">{t.expires}</th><th scope="col">{t.actions}</th></tr></thead>
        <tbody>{invitations.map((item) => <tr key={item.id}>
          <th scope="row">{item.label ?? item.invitee_principal_id ?? t.anyone}{item.label && item.invitee_principal_id && <div className="dv-ws-muted dv-ws-id">{item.invitee_principal_id}</div>}</th>
          <td data-label={t.inviteRole}>{roleName(t, item.role)}</td>
          <td data-label={t.expires}><time dateTime={item.expires_at}>{formatDate(locale, item.expires_at)}</time></td>
          <td className="dv-ws-actions"><button type="button" disabled={busy} onClick={() => revoke(item)}>{t.revoke}</button></td>
        </tr>)}</tbody>
      </table></div>
    )}

    <form className="dv-ws-form" onSubmit={createInvite}>
      <h3>{t.invite}</h3>
      <div className="dv-ws-fields">
        <div><label htmlFor={ids.role}>{t.inviteRole}</label>
          <select id={ids.role} value={inviteRole} onChange={(event) => setInviteRole(event.target.value as InvitableRole)}>
            <option value="viewer">{t.role.viewer}</option><option value="editor">{t.role.editor}</option>
          </select></div>
        <div><label htmlFor={ids.expiry}>{t.inviteExpiry}</label>
          <select id={ids.expiry} value={expiryDays} onChange={(event) => setExpiryDays(Number(event.target.value))}>
            {EXPIRY_DAYS.map((days) => <option key={days} value={days}>{t.days(days)}</option>)}
          </select></div>
        <div><label htmlFor={ids.label}>{t.inviteLabel}</label>
          <input id={ids.label} value={label} maxLength={120} onChange={(event) => setLabel(event.target.value)} /></div>
        <div><label htmlFor={ids.pin}>{t.invitePin}</label>
          <input id={ids.pin} value={pin} maxLength={200} spellCheck={false} autoComplete="off" onChange={(event) => setPin(event.target.value)} /></div>
      </div>
      <button type="submit" disabled={busy}>{t.createLink}</button>
    </form>
    {issued && <IssuedLink key={issued.invitation.id} issued={issued} t={t} />}
  </section>;
}
