import { useEffect, useId, useRef, useState } from 'react';
import type { ConnectionsApi, PostgresProfile } from './api';
import type { ConnectionsLocale } from './copy';
import type { RefreshRun, RefreshSchedule, RefreshScheduleDraft } from './refresh';

const COPY = {
  en: { heading: 'Scheduled refresh', rules: 'Refreshes save drafts. Publication still requires review and approval.', reload: 'Reload schedules', loading: 'Loading refresh schedules…', empty: 'No refresh schedules.', create: 'Schedule or replace refresh', profile: 'Authorized source', interval: 'Interval (seconds)', first: 'First run (local time, optional)', policy: 'Missed intervals', coalesce: 'Run the latest missed interval', skip: 'Skip missed intervals', attempts: 'Maximum attempts', save: 'Save schedule', saved: 'Schedule saved. No data was published.', error: 'The refresh request could not be confirmed. Reload to check its state before retrying.', invalid: 'Choose an authorized source, a valid interval, and a valid first-run time.', cancel: 'Cancel schedule', history: 'Run history', noRuns: 'No recorded runs.', bounded: 'Up to 50 schedules; history shows the latest 20 runs.', enabled: 'Enabled', disabled: 'Cancelled', next: 'Next run', draft: 'Draft', status: 'Status', attempt: 'Attempt', permission: 'Editing and connection-management permissions are required to change schedules.' },
  es: { heading: 'Actualización programada', rules: 'Las actualizaciones guardan borradores. Publicar requiere revisión y aprobación.', reload: 'Recargar programas', loading: 'Cargando programas de actualización…', empty: 'No hay actualizaciones programadas.', create: 'Programar o reemplazar actualización', profile: 'Fuente autorizada', interval: 'Intervalo (segundos)', first: 'Primera ejecución (hora local, opcional)', policy: 'Intervalos perdidos', coalesce: 'Ejecutar el último intervalo perdido', skip: 'Omitir intervalos perdidos', attempts: 'Máximo de intentos', save: 'Guardar programa', saved: 'Programa guardado. No se publicaron datos.', error: 'No se pudo confirmar la solicitud. Recarga para comprobar el estado antes de reintentar.', invalid: 'Elige una fuente autorizada, un intervalo válido y una fecha inicial válida.', cancel: 'Cancelar programa', history: 'Historial de ejecuciones', noRuns: 'No hay ejecuciones registradas.', bounded: 'Hasta 50 programas; el historial muestra las últimas 20 ejecuciones.', enabled: 'Activo', disabled: 'Cancelado', next: 'Próxima ejecución', draft: 'Borrador', status: 'Estado', attempt: 'Intento', permission: 'Necesitas permisos de edición y gestión de conexiones para cambiar programas.' },
};
const STATUS = {
  en: { pending: 'Pending', running: 'Running', succeeded: 'Succeeded', failed: 'Failed', cancelled: 'Cancelled', skipped: 'Skipped' },
  es: { pending: 'Pendiente', running: 'En ejecución', succeeded: 'Completada', failed: 'Fallida', cancelled: 'Cancelada', skipped: 'Omitida' },
};
const SCHEDULED_FOR = { en: 'Scheduled for', es: 'Programada para' };

export function RefreshSchedules({ api, profiles, canManage, locale }: {
  api: ConnectionsApi; profiles: PostgresProfile[]; canManage: boolean; locale: ConnectionsLocale;
}) {
  const t = COPY[locale];
  const id = useId();
  const active = useRef<AbortController | null>(null);
  const [schedules, setSchedules] = useState<RefreshSchedule[]>([]);
  const [runs, setRuns] = useState<{ scheduleId: string; items: RefreshRun[] } | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const [notice, setNotice] = useState('');
  const [profile, setProfile] = useState(profiles[0]?.id ?? '');
  const [interval, setInterval] = useState('3600');
  const [first, setFirst] = useState('');
  const [policy, setPolicy] = useState<RefreshScheduleDraft['missed_run_policy']>('coalesce');
  const [attempts, setAttempts] = useState('3');

  async function request(work: (signal: AbortSignal, current: () => boolean) => Promise<void>) {
    if (active.current) { return; }
    const controller = new AbortController();
    active.current = controller;
    const signal = AbortSignal.any([controller.signal, AbortSignal.timeout(30_000)]);
    const owned = () => active.current === controller && !controller.signal.aborted;
    const current = () => owned() && !signal.aborted;
    setBusy(true); setError(''); setNotice('');
    try { await work(signal, current); }
    catch { if (owned()) { setError(t.error); } }
    if (owned()) { if (signal.aborted) { setError(t.error); } active.current = null; setBusy(false); }
  }
  function reload() {
    void request(async (signal, current) => {
      const items = await api.schedules(signal);
      if (current()) { setSchedules(items); setRuns(null); }
    });
  }
  useEffect(() => {
    setSchedules([]); setRuns(null); reload();
    return () => { active.current?.abort(); active.current = null; };
  }, [api, canManage]);

  function save() {
    if (!canManage || active.current) { return; }
    const seconds = Number(interval);
    const maxAttempts = Number(attempts);
    const due = first ? new Date(first) : undefined;
    if (!profiles.some((item) => item.id === profile) || !Number.isSafeInteger(seconds) || seconds < 60 || seconds > 604800
      || !Number.isSafeInteger(maxAttempts) || maxAttempts < 1 || maxAttempts > 5 || due && !Number.isFinite(due.getTime())) { setError(t.invalid); return; }
    void request(async (signal, current) => {
      const saved = await api.saveSchedule({ profile_id: profile, interval_seconds: seconds,
        missed_run_policy: policy, max_attempts: maxAttempts, ...(due ? { next_due_at: due.toISOString() } : {}) }, signal);
      if (current()) { setSchedules((items) => [saved, ...items.filter((item) => item.id !== saved.id)].slice(0, 50)); setRuns(null); setNotice(t.saved); }
    });
  }
  function cancel(scheduleId: string) {
    if (!canManage) { return; }
    void request(async (signal, current) => {
      const saved = await api.cancelSchedule(scheduleId, signal);
      if (current()) { setSchedules((items) => items.map((item) => item.id === saved.id ? saved : item)); setRuns(null); }
    });
  }
  function history(scheduleId: string) {
    setRuns(null);
    void request(async (signal, current) => {
      const items = await api.refreshRuns(scheduleId, signal);
      if (current()) { setRuns({ scheduleId, items }); }
    });
  }
  const profileName = (profileId: string) => profiles.find((item) => item.id === profileId)?.name ?? profileId;
  return <section className="dv-refresh" aria-labelledby={`${id}-title`} aria-busy={busy}>
    <div className="dv-connections-heading"><h3 id={`${id}-title`}>{t.heading}</h3><button disabled={busy} onClick={reload} type="button">{t.reload}</button></div>
    <p>{t.rules}</p>
    {busy && <p role="status">{t.loading}</p>}{error && <p role="alert">{error}</p>}{notice && <p role="status">{notice}</p>}
    {!busy && schedules.length === 0 && <p>{t.empty}</p>}
    <ul className="dv-refresh-list">{schedules.map((schedule) => <li key={schedule.id}>
      <strong>{profileName(schedule.profile_id)}</strong><p>{schedule.enabled ? t.enabled : t.disabled} · {schedule.interval_seconds}s · {t.next}: <time dateTime={schedule.next_due_at}>{new Date(schedule.next_due_at).toLocaleString(locale)}</time></p>
      {schedule.last_success_version_id && <p>{t.draft}: <code>{schedule.last_success_version_id}</code></p>}
      {schedule.last_failure_code && <p>{t.status}: <code>{schedule.last_failure_code}</code></p>}
      <div className="dv-refresh-actions"><button disabled={busy} onClick={() => history(schedule.id)} type="button">{t.history}: {profileName(schedule.profile_id)}</button>
        {canManage && schedule.enabled && <button disabled={busy} onClick={() => cancel(schedule.id)} type="button">{t.cancel}: {profileName(schedule.profile_id)}</button>}</div>
    </li>)}</ul>
    {runs && <div className="dv-refresh-history"><h4>{t.history}: {profileName(schedules.find((item) => item.id === runs.scheduleId)?.profile_id ?? '')}</h4>
      {runs.items.length === 0 ? <p>{t.noRuns}</p> : <table><thead><tr><th>{SCHEDULED_FOR[locale]}</th><th>{t.status}</th><th>{t.attempt}</th><th>{t.draft}</th></tr></thead><tbody>{runs.items.map((run) => <tr key={run.id}>
        <td><time dateTime={run.scheduled_for}>{new Date(run.scheduled_for).toLocaleString(locale)}</time></td><td>{STATUS[locale][run.status]}{run.error_code && <> · <code>{run.error_code}</code></>}</td><td>{run.attempt}</td><td>{run.draft_version_id ?? '—'}</td>
      </tr>)}</tbody></table>}
    </div>}
    <p>{t.bounded}</p>
    {canManage && profiles.length > 0 ? <details><summary>{t.create}</summary><form onSubmit={(event) => { event.preventDefault(); save(); }}><fieldset disabled={busy}>
      <label htmlFor={`${id}-profile`}>{t.profile}</label><select id={`${id}-profile`} value={profile} onChange={(event) => setProfile(event.target.value)}>{profiles.map((item) => <option key={item.id} value={item.id}>{item.name}</option>)}</select>
      <label htmlFor={`${id}-interval`}>{t.interval}</label><input id={`${id}-interval`} type="number" min={60} max={604800} step={1} required value={interval} onChange={(event) => setInterval(event.target.value)} />
      <label htmlFor={`${id}-first`}>{t.first}</label><input id={`${id}-first`} type="datetime-local" value={first} onChange={(event) => setFirst(event.target.value)} />
      <label htmlFor={`${id}-policy`}>{t.policy}</label><select id={`${id}-policy`} value={policy} onChange={(event) => setPolicy(event.target.value === 'skip' ? 'skip' : 'coalesce')}><option value="coalesce">{t.coalesce}</option><option value="skip">{t.skip}</option></select>
      <label htmlFor={`${id}-attempts`}>{t.attempts}</label><input id={`${id}-attempts`} type="number" min={1} max={5} step={1} required value={attempts} onChange={(event) => setAttempts(event.target.value)} />
      <button type="submit">{t.save}</button>
    </fieldset></form></details> : !canManage && <p>{t.permission}</p>}
  </section>;
}
