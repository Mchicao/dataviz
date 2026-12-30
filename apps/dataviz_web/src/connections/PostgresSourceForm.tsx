import { useEffect, useId, useRef, useState } from 'react';
import type { RemoteDurableVersion } from '../authoring/types';
import type { ConnectionsApi, ConnectionState } from './api';
import { connectionCopy } from './copy';
import type { ConnectionsLocale } from './copy';

interface Props {
  api: ConnectionsApi;
  state: ConnectionState;
  canImport: boolean;
  locale: ConnectionsLocale;
  onImported: (version: RemoteDurableVersion) => void | Promise<void>;
  onBaseReloaded: (state: ConnectionState, message: string) => void;
}

export function PostgresSourceForm({ api, state, canImport, locale, onImported, onBaseReloaded }: Props) {
  const copy = connectionCopy(locale);
  const id = useId();
  const profiles = state.postgres_profiles ?? [];
  const [profileId, setProfileId] = useState(profiles[0]?.id ?? '');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const [saved, setSaved] = useState<RemoteDurableVersion | null>(null);
  const [needsReload, setNeedsReload] = useState(false);
  const attempt = useRef<{ key: string; base: Pick<ConnectionState, 'base_version' | 'base_checksum'>; mode: 'import' | 'refresh' } | null>(null);
  const active = useRef<AbortController | null>(null);
  useEffect(() => () => {
    active.current?.abort();
    active.current = null;
  }, [api]);
  const profile = profiles.find((item) => item.id === profileId);
  const imported = state.sources.some((source) => source.id === profile?.source_id);

  async function submit() {
    if (!profile || !canImport || active.current || needsReload) { return; }
    const controller = new AbortController();
    active.current = controller;
    setBusy(true); setError('');
    try {
      let version = saved;
      if (!version) {
        if (!attempt.current) {
          attempt.current = { key: crypto.randomUUID(), base: { base_version: state.base_version, base_checksum: state.base_checksum },
            mode: imported ? 'refresh' : 'import' };
        }
        const result = await api.postgres(profile.id, attempt.current.mode, attempt.current.base, attempt.current.key, controller.signal);
        if (controller.signal.aborted) { return; }
        version = result.version;
        setSaved(version);
      }
      try { await onImported(version); }
      catch { if (!controller.signal.aborted) { setError(copy.reloadFailed); } }
    } catch (error_) {
      if (controller.signal.aborted) {return;}
      if (error_ instanceof Error && 'code' in error_ && error_.code === 'TABULAR_CONFLICT') {
        attempt.current = null;
        setNeedsReload(true);
        try {
          const canonical = await api.discover(controller.signal);
          if (controller.signal.aborted) {return;}
          onBaseReloaded(canonical, error_.message);
          setNeedsReload(false);
        } catch {
          if (!controller.signal.aborted) {setError(copy.tabularReloadFailed);}
        }
      } else {
        const status = (error_ as { status?: number }).status;
        const retryable = status === undefined || status === 408 || status === 429 || status >= 500;
        setError(`${error_ instanceof Error ? error_.message : copy.importFailed}${retryable ? ` ${copy.postgresRetry}` : ''}`);
      }
    }
    if (active.current === controller) {
      active.current = null;
      if (!controller.signal.aborted) {setBusy(false);}
    }
  }

  return <section aria-label={copy.postgresHeading} aria-busy={busy}>
    <h4>{copy.postgresHeading}</h4>
    {state.postgres_status === 'configured' ? profiles.length === 0 ? <p>{copy.postgresEmpty}</p> : <>
      <label htmlFor={id}>{copy.postgresProfile}</label>
      <select id={id} value={profileId} disabled={busy || saved !== null} onChange={(event) => {
        setProfileId(event.target.value); attempt.current = null; setError(''); setSaved(null);
      }}>{profiles.map((item) => <option key={item.id} value={item.id}>{item.name}</option>)}</select>
      <p>{copy.postgresRules}</p>
      {busy && <p role="status">{copy.postgresImporting}</p>}
      {error && <p role="alert">{error}</p>}
      {saved && <p role="status">{copy.saved(saved.version_number)}</p>}
      <button type="button" className="dv-button-primary" disabled={busy || !canImport || !profile || needsReload} onClick={submit}>
        {saved ? copy.reload : imported ? copy.postgresRefresh : copy.postgresImport}
      </button>
      {!canImport && <p>{copy.noPermission}</p>}
    </> : <p>{copy.postgresUnconfigured}</p>}
  </section>;
}
