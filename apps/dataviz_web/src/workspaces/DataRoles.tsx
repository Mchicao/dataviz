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

interface PendingRoleOp {
  readonly id: number;
  readonly kind: 'add' | 'remove';
  readonly principalId: string;
  readonly role: string;
}

function applyPendingOps(base: readonly DataRole[], ops: readonly PendingRoleOp[]): DataRole[] {
  if (ops.length === 0) { return [...base]; }
  const next = base.map((item) => ({ ...item, members: [...item.members] }));
  for (const op of ops) {
    const target = next.find((item) => item.role === op.role);
    if (!target) { continue; }
    if (op.kind === 'add') {
      if (!target.members.includes(op.principalId)) { target.members.push(op.principalId); }
    } else {
      const index = target.members.indexOf(op.principalId);
      if (index !== -1) { target.members.splice(index, 1); }
    }
  }
  return next;
}

function RoleMembers({ item, people, t, suggestions, onChange }: {
  item: DataRole; people: Person[]; t: WorkspaceCopy; suggestions: string;
  onChange: (change: { role: string; add?: string[]; remove?: string[] }) => void;
}) {
  const [person, setPerson] = useState('');
  const [unknown, setUnknown] = useState('');
  const inputId = useId();
  const [row, returnFocus] = useReturnFocus<HTMLTableRowElement>();
  const add = (event: React.FormEvent) => {
    event.preventDefault();
    const typed = person.trim();
    if (!typed) { return; }
    const id = personId(people, typed);
    setUnknown(id === null ? typed : '');
    if (id === null) { returnFocus('input'); return; }
    setPerson('');
    onChange({ add: [id], role: item.role });
    returnFocus('input');
  };
  const remove = (id: string) => {
    onChange({ remove: [id], role: item.role });
    returnFocus('input');
  };
  return <tr ref={row}>
    <th scope="row">{item.role}</th>
    <td data-label={t.members}>
      {item.members.length === 0 && <span className="dv-ws-muted">{t.noRoleMembers}</span>}
      {item.members.map((id) => <div className="dv-ws-row dv-ws-between" key={id}>
        <span className="dv-ws-id" title={id}>{personName(people, id)}</span>
        <button type="button" data-member={id} aria-label={t.removeFromRole(personName(people, id), item.role)} onClick={() => { remove(id); }}>{t.remove}</button>
      </div>)}
    </td>
    <td className="dv-ws-actions">
      <form className="dv-ws-row" onSubmit={add}>
        <label className="dv-ws-visually-hidden" htmlFor={inputId}>{t.roleUser(item.role)}</label>
        <input id={inputId} aria-invalid={unknown !== ''} aria-describedby={unknown ? `${inputId}-unknown` : undefined} list={suggestions} value={person} maxLength={200} spellCheck={false} autoComplete="off" onChange={(event) => setPerson(event.target.value)} />
        <button type="submit" disabled={!person.trim()}>{t.addToRole}</button>
      </form>
      {unknown && <p role="alert" id={`${inputId}-unknown`} className="dv-ws-error">{t.unknownEmail(unknown)}</p>}
    </td>
  </tr>;
}

const MAX_COLLEAGUE_PAGES = 50;

export function DataRoles({ api, projectId, workspaceId, members, t }: DataRolesProps) {
  const [confirmedRoles, setConfirmedRoles] = useState<DataRole[]>([]);
  const confirmed = useRef<DataRole[]>([]);
  const [pendingOps, setPendingOps] = useState<PendingRoleOp[]>([]);
  const roles = useMemo(() => applyPendingOps(confirmedRoles, pendingOps), [confirmedRoles, pendingOps]);
  const [colleagues, setColleagues] = useState<Person[]>([]);
  const [colleaguesIncomplete, setColleaguesIncomplete] = useState(false);
  const people = useMemo(() => [...new Map([...colleagues, ...members].map((person) => [person.principal_id, person])).values()], [colleagues, members]);
  const declared = confirmedRoles.length > 0;
  const [error, setError] = useState<unknown>(null);
  const [notice, setNotice] = useState('');
  const operation = useRef<AbortController | null>(null);
  const pendingQueue = useRef<{ generation: number; input: { role: string; add?: string[]; remove?: string[] }; op: PendingRoleOp }[]>([]);
  const generation = useRef(0);
  const nextOpId = useRef(1);
  const copyRef = useRef(t);
  copyRef.current = t;
  const suggestions = useId();

  useEffect(() => {
    const current = new AbortController();
    generation.current += 1;
    operation.current?.abort();
    operation.current = null;
    pendingQueue.current = [];
    confirmed.current = [];
    setConfirmedRoles([]);
    setPendingOps([]);
    api.listDataRoles(projectId, current.signal).then((items) => {
      if (!current.signal.aborted) {
        confirmed.current = items;
        setConfirmedRoles(items);
      }
    }).catch((error_: { status?: number }) => {
      if (!current.signal.aborted && error_.status !== 403 && error_.status !== 404) { setError(error_); }
    });
    return () => {
      generation.current += 1;
      current.abort();
      operation.current?.abort();
      operation.current = null;
      pendingQueue.current = [];
    };
  }, [api, projectId]);

  useEffect(() => {
    if (!declared) {
      setColleagues([]);
      setColleaguesIncomplete(false);
      return;
    }
    const current = new AbortController();
    setColleaguesIncomplete(false);
    void (async () => {
      const collected = new Map<string, Person>();
      const seenCursors = new Set<string>();
      let cursor: string | null = null;
      let pages = 0;
      let incomplete = false;
      try {
        while (!current.signal.aborted) {
          const page = await api.listMembers({ workspaceId }, cursor, current.signal);
          if (current.signal.aborted) { return; }
          for (const item of page.items) {
            collected.set(item.principal_id, item);
          }
          setColleagues([...collected.values()]);
          pages += 1;
          const next = page.next_cursor;
          if (!next) { break; }
          if (seenCursors.has(next) || pages >= MAX_COLLEAGUE_PAGES) {
            incomplete = true;
            break;
          }
          seenCursors.add(next);
          cursor = next;
        }
      } catch {
        if (current.signal.aborted) { return; }
        incomplete = true;
      }
      if (!current.signal.aborted) {
        setColleaguesIncomplete(incomplete);
      }
    })();
    return () => current.abort();
  }, [api, declared, workspaceId]);

  const drainQueue = () => {
    if (operation.current) { return; }
    const next = pendingQueue.current.shift();
    if (!next) { return; }
    if (generation.current !== next.generation) {
      drainQueue();
      return;
    }
    const current = new AbortController();
    operation.current = current;
    void (async () => {
      try {
        const expected = confirmed.current.find((item) => item.role === next.input.role)?.members ?? [];
        const items = await api.changeDataRole(projectId, { ...next.input, expected_members: expected }, current.signal);
        if (current.signal.aborted || generation.current !== next.generation) { return; }
        confirmed.current = items;
        setConfirmedRoles(items);
        setPendingOps((ops) => ops.filter((item) => item.id !== next.op.id));
        setNotice(copyRef.current.dataRoleSaved(next.input.role));
      } catch (error_) {
        if (current.signal.aborted || generation.current !== next.generation) { return; }
        setPendingOps((ops) => ops.filter((item) => item.id !== next.op.id));
        setError(error_);
      }
      if (operation.current === current) { operation.current = null; }
      if (generation.current === next.generation) { drainQueue(); }
    })();
  };

  const change = (input: { role: string; add?: string[]; remove?: string[] }) => {
    const principalId = input.add?.[0] ?? input.remove?.[0];
    if (!principalId) { return; }
    const op: PendingRoleOp = {
      id: nextOpId.current++,
      kind: input.add ? 'add' : 'remove',
      principalId,
      role: input.role,
    };
    const opGeneration = generation.current;
    setError(null);
    setNotice('');
    setPendingOps((current) => [...current, op]);
    pendingQueue.current.push({ generation: opGeneration, input, op });
    drainQueue();
  };

  if (roles.length === 0 && error === null) { return null; }
  return <>
    <h3>{t.dataRoles}</h3>
    {error !== null && <p role="alert" className="dv-ws-error">{errorMessage(t, error)}</p>}
    {notice && <p role="status">{notice}</p>}
    {roles.length > 0 && <>
      <p className="dv-ws-muted">{t.dataRolesHelp}</p>
      {colleaguesIncomplete && <p role="status" className="dv-ws-muted" data-testid="data-roles-colleagues-incomplete">
        {t.colleaguesIncomplete}
      </p>}
      <datalist id={suggestions}>{people.map((person) => <option key={person.principal_id} value={personName(people, person.principal_id)} />)}</datalist>
      <div className="dv-ws-table"><table>
        <thead><tr><th scope="col">{t.inviteRole}</th><th scope="col">{t.members}</th><th scope="col">{t.actions}</th></tr></thead>
        <tbody>{roles.map((item) => <RoleMembers key={item.role} item={item} people={people} t={t} suggestions={suggestions} onChange={change} />)}</tbody>
      </table></div>
    </>}
  </>;
}
