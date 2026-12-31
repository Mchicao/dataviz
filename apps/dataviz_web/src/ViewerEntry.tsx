import React from 'react';
import App from './app';
import type { RuntimeFetch } from './runtime/client';
import { LOADING_TEXT } from './language';
import { ViewerSkeleton } from './skeleton/ViewerSkeleton';
import { uiLang } from './uiText';
import './report/shell.css';

const LocalViewerEntry = React.lazy(() => import('./authoring/LocalViewerEntry'));

interface ViewerEntryProps {
  locale?: 'en' | 'es';
  endpoint?: string;
  versionId?: string;
  localVersion?: string;
  localStorageKey?: string;
  authToken?: string;
  baseUrl?: string;
  fetchImpl?: RuntimeFetch;
  persistBookmarks?: boolean;
  remoteBookmarks?: boolean;
  reportName?: string;
}

export default function ViewerEntry({ localVersion, localStorageKey, ...runtime }: ViewerEntryProps): React.JSX.Element {
  if (runtime.endpoint || runtime.versionId) {return <App {...runtime} shell />;}
  return (
    <React.Suspense fallback={<ViewerSkeleton label={LOADING_TEXT[uiLang()]} shell />}>
      <LocalViewerEntry localVersion={localVersion} storageKey={localStorageKey} />
    </React.Suspense>
  );
}
