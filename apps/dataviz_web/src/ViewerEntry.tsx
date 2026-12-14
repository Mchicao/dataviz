import React from 'react';
import App from './app';
import type { RuntimeFetch } from './runtime/client';

const LocalViewerEntry = React.lazy(() => import('./authoring/LocalViewerEntry'));

interface ViewerEntryProps {
  endpoint?: string;
  versionId?: string;
  localVersion?: string;
  localStorageKey?: string;
  authToken?: string;
  baseUrl?: string;
  fetchImpl?: RuntimeFetch;
  persistBookmarks?: boolean;
  remoteBookmarks?: boolean;
}

export default function ViewerEntry({ localVersion, localStorageKey, ...runtime }: ViewerEntryProps): React.JSX.Element {
  if (runtime.endpoint || runtime.versionId) {return <App {...runtime} />;}
  return (
    <React.Suspense fallback={<p className="dv-runtime-loading">Loading local authored version...</p>}>
      <LocalViewerEntry localVersion={localVersion} storageKey={localStorageKey} />
    </React.Suspense>
  );
}
