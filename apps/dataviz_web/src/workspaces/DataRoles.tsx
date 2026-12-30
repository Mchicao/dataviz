import React, { useEffect, useId, useRef, useState } from 'react';
import { useReturnFocus } from '../useReturnFocus';
import type { DataRole, WorkspaceApi } from './api';
import { errorMessage } from './copy';
import type { WorkspaceCopy } from './copy';

interface DataRolesProps {
  api: WorkspaceApi;
  projectId: string;
  people: string[];
  t: WorkspaceCopy;
}

function RoleMembers({ item, t, busy, suggestions, onChange }: {
  item: DataRole; t: WorkspaceCopy; busy: boolean; suggestions: string;
  onChange: (change: { role: string; add?: string[]; remove?: string[] }) => Promise<boolean>;
}) {
  const [person, setPerson] = useState('');
  const inputId = useId();
  const [row, returnFocus] = useReturnFocus<HTMLTableRowElement>();
  const add = async (event: React.FormEvent) => {
    event.preventDefault();
    const id = person.trim();
    if (!id) { return; }
    if (await onChange({ add: [id], role: item.role })) { setPerson(''); }
    returnFocus('input');
  };
  const remove = async (id: string) => {
    const removed = await onChange({ remove: [id], role: item.role });
    returnFocus(removed ? 'input' : `button[data-member="${CSS.escape(id)}"]`);
  };
  return <tr ref={row}>
    <th scope="row">{item.role}</th>
    <td data-label={t.members}>
      {item.members.length === 0 && <span className="dv-ws-muted">{t.noRoleMembers}</span>}
      {item.members.map((id) => <div className="dv-ws-row dv-ws-between" key={id}>
        <span className="dv-ws-id">{id}</span>
        <button type="button" data-member={id} disabled={busy} aria-label={t.removeFromRole(id, item.role)} onClick={() => { void remove(id); }}>{t.remove}</button>
      </div>)}
    </td>
    <td className="dv-ws-actions">
      <form className="dv-ws-row" onSubmit={add}>
        <label className="dv-ws-visually-hidden" htmlFor={inputId}>{t.roleUser(item.role)}</label>
        <input id={inputId} list={suggestions} value={person} maxLength={200} spellCheck={false} autoComplete="off" onChange={(event) => setPerson(event.target.value)} />
        <button type="submit" disabled={busy || !person.trim()}>{t.addToRole}</button>
      </form>
    </td>
  </tr>;
}

export function DataRoles({ api, projectId, people, t }: DataRolesProps) {
  const [roles, setRoles] = useState<DataRole[]>([]);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<unknown>(null);
  const [notice, setNotice] = useState('');
  const operation = useRef<AbortController | null>(null);
  const suggestions = useId();

  useEffect(() => {
    const current = new AbortController();
    api.listDataRoles(projectId, current.signal).then((items) => {
      if (!current.signal.aborted) { setRoles(items); }
    }).catch((error_: { status?: number }) => {
      if (!current.signal.aborted && error_.status !== 403 && error_.status !== 404) { setError(error_); }
    });
    return () => { current.abort(); operation.current?.abort(); };
  }, [api, projectId]);

  const change = async (input: { role: string; add?: string[]; remove?: string[] }) => {
    if (operation.current) { return false; }
    const current = new AbortController();
    operation.current = current;
    setBusy(true);
    setError(null);
    setNotice('');
    let done = false;
    try {
      const items = await api.changeDataRole(projectId, input, current.signal);
      if (!current.signal.aborted) {
        setRoles(items);
        setNotice(t.dataRoleSaved(input.role));
        done = true;
      }
    } catch (error_) {
      if (!current.signal.aborted) { setError(error_); }
    }
    if (operation.current === current) {
      operation.current = null;
      if (!current.signal.aborted) { setBusy(false); }
    }
    return done;
  };

  if (roles.length === 0 && error === null) { return null; }
  return <>
    <h3>{t.dataRoles}</h3>
    {error !== null && <p role="alert" className="dv-ws-error">{errorMessage(t, error)}</p>}
    {notice && <p role="status">{notice}</p>}
    {roles.length > 0 && <>
      <p className="dv-ws-muted">{t.dataRolesHelp}</p>
      <datalist id={suggestions}>{people.map((id) => <option key={id} value={id} />)}</datalist>
      <div className="dv-ws-table"><table>
        <thead><tr><th scope="col">{t.inviteRole}</th><th scope="col">{t.members}</th><th scope="col">{t.actions}</th></tr></thead>
        <tbody>{roles.map((item) => <RoleMembers key={item.role} item={item} t={t} busy={busy} suggestions={suggestions} onChange={change} />)}</tbody>
      </table></div>
    </>}
  </>;
}
