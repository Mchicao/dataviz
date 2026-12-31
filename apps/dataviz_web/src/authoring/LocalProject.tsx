import { useState } from 'react';
import { createAuthoringDocument } from './seed';
import { AUTHORING_STORAGE_KEY, formatLocalLoadError, loadLocalProject } from './storage';
import { VisualAuthoringEditor } from './VisualAuthoringEditor';
import type { LocalPersistenceBootstrap } from './VisualAuthoringEditor';
import type { AuthoringEntryProps } from './AuthoringEntry';

type LocalProjectProps = Omit<AuthoringEntryProps, 'remote' | 'projectId' | 'endpoint' | 'authToken'>;

export default function LocalProject({ storageKey = AUTHORING_STORAGE_KEY, initialDocument, initialDataset, ...props }: LocalProjectProps) {
  const [loaded] = useState(() => {
    if (initialDocument) {
      return {
        dataset: initialDataset ?? null,
        document: initialDocument,
        localState: undefined as LocalPersistenceBootstrap | undefined,
      };
    }
    if (!storageKey || typeof window === 'undefined') {
      return {
        dataset: initialDataset ?? null,
        document: createAuthoringDocument(),
        localState: { blockedByLoadError: false, datasetError: '', loadError: '', token: { kind: 'empty' } } as LocalPersistenceBootstrap,
      };
    }
    const result = loadLocalProject(window.localStorage, storageKey);
    if (result.status === 'ok') {
      return {
        dataset: initialDataset === undefined ? result.dataset : initialDataset,
        document: result.document,
        localState: {
          blockedByLoadError: Boolean(result.datasetError),
          datasetError: result.datasetError ?? '',
          loadError: '',
          token: result.token,
        } as LocalPersistenceBootstrap,
      };
    }
    if (result.status === 'empty') {
      return {
        dataset: initialDataset ?? null,
        document: createAuthoringDocument(),
        localState: {
          blockedByLoadError: false,
          datasetError: '',
          loadError: '',
          token: result.token,
        } as LocalPersistenceBootstrap,
      };
    }
    return {
      dataset: initialDataset ?? null,
      document: createAuthoringDocument(),
      localState: {
        blockedByLoadError: true,
        datasetError: '',
        loadError: formatLocalLoadError(result),
        token: undefined,
      } as LocalPersistenceBootstrap,
    };
  });

  return (
    <VisualAuthoringEditor
      {...props}
      agentEndpoint="/api/assistant"
      initialDataset={loaded.dataset}
      initialDocument={loaded.document}
      initialLocalState={loaded.localState}
      storageKey={storageKey}
    />
  );
}
