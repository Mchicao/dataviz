import React, { useEffect, useId, useMemo, useRef, useState } from 'react';
import { useReturnFocus } from '../useReturnFocus';
import type { DataRole, WorkspaceApi } from './api';
import { errorMessage } from './copy';
import type { WorkspaceCopy } from './copy';
import { personId, personName } from './people';
import type { Person } from './people';

interface DataRolesProps {
  api: WorkspaceApi;
  projectId: string;
  workspaceId: string;
  members: Person[];
  t: WorkspaceCopy;
}

function RoleMembers({ item, people, t, busy, suggestions, onChange }: {
  item: DataRole; people: Person[]; t: WorkspaceCopy; busy: boolean; suggestions: string;
  onChange: (change: { role: string; add?: string[]; remove?: string[] }) => Promise<boolean>;
}) {
  const [person, setPerson] = useState('');
  const [unknown, setUnknown] = useState('');
  const inputId = useId();
  const [row, returnFocus] = useReturnFocus<HTMLTableRowElement>();
  const add = async (event: React.FormEvent) => {
    event.preventDefault();
    const typed = person.trim();
    if (!typed) { return; }
    const id = personId(people, typed);
    setUnknown(id === null ? typed : '');
    if (id === null) { returnFocus('input'); return; }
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
        <span className="dv-ws-id" title={id}>{personName(people, id)}</span>
        <button type="button" data-member={id} disabled={busy} aria-label={t.removeFromRole(personName(people, id), item.role)} onClick={() => { void remove(id); }}>{t.remove}</button>
      </div>)}
    </td>
    <td className="dv-ws-actions">
      <form className="dv-ws-row" onSubmit={add}>
        <label className="dv-ws-visually-hidden" htmlFor={inputId}>{t.roleUser(item.role)}</label>
        <input id={inputId} aria-invalid={unknown !== ''} aria-describedby={unknown ? `${inputId}-unknown` : undefined} list={suggestions} value={person} maxLength={200} spellCheck={false} autoComplete="off" onChange={(event) => setPerson(event.target.value)} />
        <button type="submit" disabled={busy || !person.trim()}>{t.addToRole}</button>
      </form>
      {unknown && <p role="alert" id={`${inputId}-unknown`} className="dv-ws-error">{t.unknownEmail(unknown)}</p>}
    </td>
  </tr>;
}

export function DataRoles({ api, projectId, workspaceId, members, t }: DataRolesProps) {
  const [roles, setRoles] = useState<DataRole[]>([]);
  const [colleagues, setColleagues] = useState<Person[]>([]);
  const people = useMemo(() => [...new Map([...colleagues, ...members].map((person) => [person.principal_id, person])).values()], [colleagues, members]);
  const declared = roles.length > 0;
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

  useEffect(() => {
    const current = new AbortController();
    if (declared) { api.listMembers({ workspaceId }, null, current.signal).then((page) => {
      if (!current.signal.aborted) { setColleagues(page.items); }
    }).catch(() => null); }
    return () => current.abort();
  }, [api, declared, workspaceId]);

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
      <datalist id={suggestions}>{people.map((person) => <option key={person.principal_id} value={personName(people, person.principal_id)} />)}</datalist>
      <div className="dv-ws-table"><table>
        <thead><tr><th scope="col">{t.inviteRole}</th><th scope="col">{t.members}</th><th scope="col">{t.actions}</th></tr></thead>
        <tbody>{roles.map((item) => <RoleMembers key={item.role} item={item} people={people} t={t} busy={busy} suggestions={suggestions} onChange={change} />)}</tbody>
      </table></div>
    </>}
  </>;
}
