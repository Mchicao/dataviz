import React from 'react';

import App from '../app';
import { compileLocalRuntimePayload } from './localRuntime';
import { AUTHORING_STORAGE_KEY } from './seed';
import { loadLocalDataset } from './datasetStorage';
import { loadDraft } from './storage';

export interface LocalViewerEntryProps {
  localVersion?: string;
  storageKey?: string;
}

function parseLocalVersion(value?: string): number | undefined {
  if (value === undefined) {return undefined;}
  const parsed = Number(value);
  if (!Number.isInteger(parsed) || parsed < 1) {throw new Error(`versión de autoría local inválida: ${value}`);}
  return parsed;
}

export default function LocalViewerEntry({ localVersion, storageKey = AUTHORING_STORAGE_KEY }: LocalViewerEntryProps): React.JSX.Element {
  const resolved = React.useMemo(() => {
    try {
      const document = loadDraft(window.localStorage, storageKey);
      if (!document) {return { payload: null, error: 'No hay un documento de autoría local disponible.' };}
      const dataset = loadLocalDataset(window.localStorage, `${storageKey}.dataset`);
      const payload = compileLocalRuntimePayload(document, parseLocalVersion(localVersion), dataset);
      return { error: '', payload };
    } catch (error) {
      return {
        payload: null,
        error: error instanceof Error ? error.message : 'La versión de autoría local no está disponible.',
      };
    }
  }, [localVersion, storageKey]);

  if (resolved.error) {return <main className="dv-runtime-error" role="alert">{resolved.error}</main>;}
  return <App initialPayload={resolved.payload} />;
}
