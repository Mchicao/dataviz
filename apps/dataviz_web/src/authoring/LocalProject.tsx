import { useState } from 'react';
import { loadLocalDataset } from './datasetStorage';
import { AUTHORING_STORAGE_KEY, createAuthoringDocument } from './seed';
import { loadDraft } from './storage';
import { VisualAuthoringEditor } from './VisualAuthoringEditor';
import type { AuthoringEntryProps } from './AuthoringEntry';

type LocalProjectProps = Omit<AuthoringEntryProps, 'remote' | 'projectId' | 'endpoint' | 'authToken'>;

export default function LocalProject({ storageKey = AUTHORING_STORAGE_KEY, initialDocument, initialDataset, ...props }: LocalProjectProps) {
  const [document] = useState(() => {
    if (initialDocument) {return initialDocument;}
    try {
      return (storageKey ? loadDraft(window.localStorage, storageKey) : null) ?? createAuthoringDocument();
    } catch {
      return createAuthoringDocument();
    }
  });
  const [dataset] = useState(() => {
    if (initialDataset !== undefined) {return initialDataset;}
    try {
      return storageKey ? loadLocalDataset(window.localStorage, `${storageKey}.dataset`) : null;
    } catch {
      return null;
    }
  });

  return <VisualAuthoringEditor {...props} agentEndpoint="/api/assistant" initialDocument={document} initialDataset={dataset} storageKey={storageKey} />;
}
