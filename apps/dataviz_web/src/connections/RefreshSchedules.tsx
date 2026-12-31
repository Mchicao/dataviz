import { useEffect, useId, useRef, useState } from 'react';
import type { ConnectionsApi, PostgresProfile } from './api';
import type { ConnectionsLocale } from './copy';
import type { RefreshRun, RefreshSchedule, RefreshScheduleDraft } from './refresh';

const COPY = {
  en: { heading: 'Scheduled refresh', rules: 'A refresh saves a draft only when the data changed. Publication still requires review and approval.', reload: 'Reload schedules', loading: 'Loading refresh schedules…', empty: 'No refresh schedules.', create: 'Schedule or replace refresh', profile: 'Authorized source', interval: 'Interval (seconds)', first: 'First run (local time, optional)', policy: 'Missed intervals', coalesce: 'Run the latest missed interval', skip: 'Skip missed intervals', attempts: 'Maximum attempts', save: 'Save schedule', saved: 'Schedule saved. No data was published.', error: 'The refresh request could not be confirmed. Reload to check its state before retrying.', invalid: 'Choose an authorized source, a valid interval, and a valid first-run time.', cancel: 'Cancel schedule', history: 'Run history', noRuns: 'No recorded runs.', bounded: 'Up to 50 schedules; history shows the latest 20 runs.', enabled: 'Enabled', disabled: 'Cancelled', next: 'Next run', draft: 'Version', status: 'Status', attempt: 'Attempt', permission: 'Editing and connection-management permissions are required to change schedules.' },
  es: { heading: 'Actualización programada', rules: 'Una actualización guarda un borrador solo si cambiaron los datos. Publicar requiere revisión y aprobación.', reload: 'Recargar programas', loading: 'Cargando programas de actualización…', empty: 'No hay actualizaciones programadas.', create: 'Programar o reemplazar actualización', profile: 'Fuente autorizada', interval: 'Intervalo (segundos)', first: 'Primera ejecución (hora local, opcional)', policy: 'Intervalos perdidos', coalesce: 'Ejecutar el último intervalo perdido', skip: 'Omitir intervalos perdidos', attempts: 'Máximo de intentos', save: 'Guardar programa', saved: 'Programa guardado. No se publicaron datos.', error: 'No se pudo confirmar la solicitud. Recarga para comprobar el estado antes de reintentar.', invalid: 'Elige una fuente autorizada, un intervalo válido y una fecha inicial válida.', cancel: 'Cancelar programa', history: 'Historial de ejecuciones', noRuns: 'No hay ejecuciones registradas.', bounded: 'Hasta 50 programas; el historial muestra las últimas 20 ejecuciones.', enabled: 'Activo', disabled: 'Cancelado', next: 'Próxima ejecución', draft: 'Versión', status: 'Estado', attempt: 'Intento', permission: 'Necesitas permisos de edición y gestión de conexiones para cambiar programas.' },
};
const STATUS = {
  en: { pending: 'Pending', running: 'Running', succeeded: 'Succeeded', failed: 'Failed', cancelled: 'Cancelled', skipped: 'Skipped' },
  es: { pending: 'Pendiente', running: 'En ejecución', succeeded: 'Completada', failed: 'Fallida', cancelled: 'Cancelada', skipped: 'Omitida' },
};
const UNREADABLE = {
  en: 'The database could not be read. Check that it is available and that its login still works.',
  es: 'No se pudo leer la base de datos. Comprueba que está disponible y que su acceso sigue siendo válido.',
};
const PROFILE_CHANGED = {
  en: 'The authorized source changed. Review it and save the schedule again.',
  es: 'La fuente autorizada cambió. Revísala y vuelve a guardar el programa.',
};
const STOPPED = {
  en: 'The run was cancelled. No action is needed.',
  es: 'La ejecución se canceló. No hace falta hacer nada.',
};
const UNAUTHORIZED = {
  en: 'The person who saved the schedule no longer has permission. Someone with access must save it again.',
  es: 'La persona que guardó el programa ya no tiene permiso. Alguien con acceso debe volver a guardarlo.',
};
const REASONS: Record<ConnectionsLocale, Record<string, string>> = {
  en: {
    POSTGRES_SOURCE_READ_FAILED: UNREADABLE.en, SOURCE_READ_ERROR: UNREADABLE.en,
    POSTGRES_SCHEMA_DRIFT: 'The columns of the source changed. Ask your administrator for an updated authorized source.',
    TABULAR_REFRESH_SOURCE_INVALID: 'The source no longer fits this project. Ask your administrator to review the authorized source.',
    TABULAR_REFRESH_PROFILE_CHANGED: PROFILE_CHANGED.en,
    ACCESS_DENIED: UNAUTHORIZED.en, REFRESH_IDENTITY_REVOKED: UNAUTHORIZED.en,
    LEASE_EXPIRED: 'The run was interrupted before finishing. If it happens again, ask your administrator.',
    TABULAR_REFRESH_BUDGET: 'The source has too much data or took too long. Reduce its rows or columns.',
    TABULAR_REFRESH_NO_PROJECT_HEAD: 'The project has no version to refresh. Import its data first.',
    TABULAR_REFRESH_INTERNAL: 'The refresh failed because of a service error. If it happens again, ask your administrator.',
    INTERNAL_ERROR: 'The refresh failed because of a service error. If it happens again, ask your administrator.',
    MISSED_WINDOW_SKIPPED: 'This interval was missed and skipped, as the schedule asks. No action is needed.',
    TABULAR_REFRESH_SCHEDULE_CHANGED: 'The schedule changed or was cancelled before this run finished. No action is needed.',
    CANCELLED: STOPPED.en, TABULAR_REFRESH_CANCELLED: STOPPED.en,
  },
  es: {
    POSTGRES_SOURCE_READ_FAILED: UNREADABLE.es, SOURCE_READ_ERROR: UNREADABLE.es,
    POSTGRES_SCHEMA_DRIFT: 'Las columnas de la fuente cambiaron. Pide al administrador una fuente autorizada actualizada.',
    TABULAR_REFRESH_SOURCE_INVALID: 'La fuente ya no corresponde a este proyecto. Pide al administrador que revise la fuente autorizada.',
    TABULAR_REFRESH_PROFILE_CHANGED: PROFILE_CHANGED.es,
    ACCESS_DENIED: UNAUTHORIZED.es, REFRESH_IDENTITY_REVOKED: UNAUTHORIZED.es,
    LEASE_EXPIRED: 'La ejecución se interrumpió antes de terminar. Si se repite, consulta al administrador.',
    TABULAR_REFRESH_BUDGET: 'La fuente tiene demasiados datos o tardó demasiado. Reduce sus filas o columnas.',
    TABULAR_REFRESH_NO_PROJECT_HEAD: 'El proyecto no tiene una versión que actualizar. Importa primero sus datos.',
    TABULAR_REFRESH_INTERNAL: 'La actualización falló por un error del servicio. Si se repite, consulta al administrador.',
    INTERNAL_ERROR: 'La actualización falló por un error del servicio. Si se repite, consulta al administrador.',
    MISSED_WINDOW_SKIPPED: 'Este intervalo se perdió y se omitió, como indica el programa. No hace falta hacer nada.',
    TABULAR_REFRESH_SCHEDULE_CHANGED: 'El programa cambió o se canceló antes de terminar esta ejecución. No hace falta hacer nada.',
    CANCELLED: STOPPED.es, TABULAR_REFRESH_CANCELLED: STOPPED.es,
  },
};
const LAST_FAILURE = { en: 'The last refresh failed.', es: 'La última actualización falló.' };
const SCHEDULED_FOR = { en: 'Scheduled for', es: 'Programada para' };
const UNKNOWN: Record<ConnectionsLocale, string> = {
  en: 'The service did not explain the cause. If it happens again, ask your administrator.',
  es: 'El servicio no explicó el motivo. Si se repite, consulta al administrador.',
};
const described = (error: unknown): string => error instanceof Error && 'status' in error && typeof error.status === 'number' ? error.message : '';

export function RefreshSchedules({ api, profiles, canManage, locale }: {
  api: ConnectionsApi; profiles: PostgresProfile[]; canManage: boolean; locale: ConnectionsLocale;
}) {
  const t = COPY[locale];
  const id = useId();
  const active = useRef<AbortController | null>(null);
  const savingControllers = useRef(new Set<AbortController>());
  const savingProfiles = useRef(new Set<string>());
  const generation = useRef(0);
  const copyRef = useRef(t);
  copyRef.current = t;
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

  function abortSaves() {
    generation.current += 1;
    for (const controller of savingControllers.current) { controller.abort(); }
    savingControllers.current.clear();
    savingProfiles.current.clear();
  }
  async function request(work: (signal: AbortSignal, current: () => boolean) => Promise<void>) {
    if (active.current) { return; }
    const controller = new AbortController();
    active.current = controller;
    const signal = AbortSignal.any([controller.signal, AbortSignal.timeout(30_000)]);
    const owned = () => active.current === controller && !controller.signal.aborted;
    const current = () => owned() && !signal.aborted;
    setBusy(true); setError(''); setNotice('');
    try { await work(signal, current); }
    catch (error) { if (owned()) { setError(described(error) || copyRef.current.error); } }
    if (owned()) { if (signal.aborted) { setError(copyRef.current.error); } active.current = null; setBusy(false); }
  }
  function reload() {
    abortSaves();
    void request(async (signal, current) => {
      const items = await api.schedules(signal);
      if (current()) { setSchedules(items); setRuns(null); }
    });
  }
  useEffect(() => {
    setSchedules([]); setRuns(null); reload();
    return () => { active.current?.abort(); active.current = null; abortSaves(); };
  }, [api, canManage]);

  function save() {
    if (!canManage || active.current || savingProfiles.current.has(profile)) { return; }
    const seconds = Number(interval);
    const maxAttempts = Number(attempts);
    const due = first ? new Date(first) : undefined;
    if (!profiles.some((item) => item.id === profile) || !Number.isSafeInteger(seconds) || seconds < 60 || seconds > 604800
      || !Number.isSafeInteger(maxAttempts) || maxAttempts < 1 || maxAttempts > 5 || due && !Number.isFinite(due.getTime())) { setError(t.invalid); return; }
    const targetProfile = profile;
    const optimisticId = `optimistic:${crypto.randomUUID()}`;
    const nextDueAt = (due ?? new Date(Date.now() + seconds * 1000)).toISOString();
    const saveGeneration = generation.current;
    const previousIndex = schedules.findIndex((item) => item.profile_id === targetProfile && item.enabled);
    const previous = previousIndex === -1 ? null : schedules[previousIndex];
    const optimistic: RefreshSchedule = {
      enabled: true,
      id: optimisticId,
      interval_seconds: seconds,
      last_failure_code: previous?.last_failure_code ?? null,
      last_success_version_id: previous?.last_success_version_id ?? null,
      next_due_at: nextDueAt,
      profile_id: targetProfile,
    };
    setError('');
    setNotice('');
    setSchedules((items) => {
      const rest = previous ? items.filter((item) => item.id !== previous.id) : items;
      return [optimistic, ...rest].slice(0, 50);
    });
    if (previous) {
      setRuns((current) => (current?.scheduleId === previous.id ? null : current));
    }
    const controller = new AbortController();
    savingControllers.current.add(controller);
    savingProfiles.current.add(targetProfile);
    const signal = AbortSignal.any([controller.signal, AbortSignal.timeout(30_000)]);
    const activeSave = () => generation.current === saveGeneration && !controller.signal.aborted;
    void (async () => {
      try {
        const saved = await api.saveSchedule({
          profile_id: targetProfile,
          interval_seconds: seconds,
          missed_run_policy: policy,
          max_attempts: maxAttempts,
          ...(due ? { next_due_at: due.toISOString() } : {}),
        }, signal);
        if (!activeSave() || signal.aborted) { return; }
        setSchedules((items) => [saved, ...items.filter((item) => item.id !== optimisticId && item.id !== saved.id)].slice(0, 50));
        setRuns(null);
        setNotice(copyRef.current.saved);
      } catch (error_) {
        if (!activeSave()) { return; }
        setSchedules((items) => {
          const withoutOptimistic = items.filter((item) => item.id !== optimisticId);
          if (!previous || withoutOptimistic.some((item) => item.id === previous!.id)) { return withoutOptimistic; }
          const copy = [...withoutOptimistic];
          copy.splice(Math.min(Math.max(previousIndex, 0), copy.length), 0, previous);
          return copy.slice(0, 50);
        });
        setError(described(error_) || copyRef.current.error);
      }
      savingControllers.current.delete(controller);
      savingProfiles.current.delete(targetProfile);
    })();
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
  const reason = (code: string) => REASONS[locale][code] ?? UNKNOWN[locale];
  return <section className="dv-refresh" aria-labelledby={`${id}-title`} aria-busy={busy}>
    <div className="dv-connections-heading"><h3 id={`${id}-title`}>{t.heading}</h3><button disabled={busy} onClick={reload} type="button">{t.reload}</button></div>
    <p>{t.rules}</p>
    {busy && <p role="status">{t.loading}</p>}{error && <p role="alert">{error}</p>}{notice && <p role="status">{notice}</p>}
    {!busy && schedules.length === 0 && <p>{t.empty}</p>}
    <ul className="dv-refresh-list">{schedules.map((schedule) => {
      const pendingSave = schedule.id.startsWith('optimistic:');
      return <li key={schedule.id}>
      <strong>{profileName(schedule.profile_id)}</strong><p>{schedule.enabled ? t.enabled : t.disabled} · {schedule.interval_seconds}s · {t.next}: <time dateTime={schedule.next_due_at}>{new Date(schedule.next_due_at).toLocaleString(locale)}</time></p>
      {schedule.last_success_version_id && <p>{t.draft}: <code>{schedule.last_success_version_id}</code></p>}
      {schedule.last_failure_code && <p>{LAST_FAILURE[locale]} {reason(schedule.last_failure_code)}</p>}
      <div className="dv-refresh-actions"><button disabled={busy || pendingSave} onClick={() => history(schedule.id)} type="button">{t.history}: {profileName(schedule.profile_id)}</button>
        {canManage && schedule.enabled && <button disabled={busy || pendingSave} onClick={() => cancel(schedule.id)} type="button">{t.cancel}: {profileName(schedule.profile_id)}</button>}</div>
    </li>; })}</ul>
    {runs && <div className="dv-refresh-history"><h4>{t.history}: {profileName(schedules.find((item) => item.id === runs.scheduleId)?.profile_id ?? '')}</h4>
      {runs.items.length === 0 ? <p>{t.noRuns}</p> : <table><thead><tr><th>{SCHEDULED_FOR[locale]}</th><th>{t.status}</th><th>{t.attempt}</th><th>{t.draft}</th></tr></thead><tbody>{runs.items.map((run) => <tr key={run.id}>
        <td><time dateTime={run.scheduled_for}>{new Date(run.scheduled_for).toLocaleString(locale)}</time></td><td>{STATUS[locale][run.status]}{run.error_code && <> · {reason(run.error_code)}</>}</td><td>{run.attempt}</td><td>{run.draft_version_id ?? '—'}</td>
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
