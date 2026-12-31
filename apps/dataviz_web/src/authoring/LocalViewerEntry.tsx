import React from 'react';

import App from '../app';
import renderer from '../report/renderer';
import type { LocalPreviewSource } from './localRuntime';
import type { sampleResultsFor } from './samplePreview';
import { loadLocalDataset } from './datasetStorage';
import { AUTHORING_STORAGE_KEY, readDraft } from './draftReader';
import { LOADING_TEXT } from '../language';
import { ViewerSkeleton } from '../skeleton/ViewerSkeleton';
import { tr, uiLang } from '../uiText';

interface Evaluators { compile: typeof import('./localRuntime').compileLocalRuntimePayload; resultsFor?: LocalPreviewSource['resultsFor']; samplesFor: typeof sampleResultsFor }

const loadLegacyWriter = () => import('./presentationBridge');

const loadEvaluators = async (hasDataset: boolean): Promise<Evaluators> => {
  const [runtime, samples, preview] = await Promise.all([import('./localRuntime'), import('./samplePreview'), hasDataset ? import('./preview') : undefined]);
  return { compile: runtime.compileLocalRuntimePayload, resultsFor: preview?.previewResultsFor, samplesFor: samples.sampleResultsFor };
};

export interface LocalViewerEntryProps {
  localVersion?: string;
  storageKey?: string;
}

function parseLocalVersion(value?: string): number | undefined {
  if (value === undefined) {return undefined;}
  const parsed = Number(value);
  if (!Number.isInteger(parsed) || parsed < 1) {throw new Error(tr(`versión de autoría local inválida: ${value}`, `invalid local authoring version: ${value}`));}
  return parsed;
}

export default function LocalViewerEntry({ localVersion, storageKey = AUTHORING_STORAGE_KEY }: LocalViewerEntryProps): React.JSX.Element {
  const dataset = React.useMemo(() => loadLocalDataset(window.localStorage, `${storageKey}.dataset`), [storageKey]);
  const [writer, setWriter] = React.useState<typeof import('./presentationBridge').presentationToIR>();
  const draft = React.useMemo(() => readDraft(window.localStorage, storageKey, writer), [storageKey, writer]);
  const legacy = draft === 'legacy';
  const [evaluators, setEvaluators] = React.useState<Evaluators | null>(null);
  const [evaluatorError, setEvaluatorError] = React.useState(false);
  React.useEffect(() => {
    let current = true;
    if (legacy) {
      void loadLegacyWriter()
        .then((bridge) => {if (current) {setWriter(() => bridge.presentationToIR);}})
        .catch(() => {if (current) {setEvaluatorError(true);}});
    }
    return () => {current = false;};
  }, [legacy]);
  React.useEffect(() => {
    let current = true;
    void loadEvaluators(dataset !== null)
      .then((loaded) => {if (current) {setEvaluators(loaded);}})
      .catch(() => {if (current) {setEvaluatorError(true);}});
    return () => {current = false;};
  }, [dataset]);
  const resolved = React.useMemo(() => {
    if (evaluatorError) {return { payload: null, error: tr('No se pudieron calcular los datos locales. Recarga la página.', 'The local data could not be calculated. Reload the page.') };}
    try {
      if (draft === 'legacy') {return null;}
      const document = draft;
      if (!document) {return { payload: null, error: tr('No hay un documento de autoría local disponible.', 'No local authoring document is available.') };}
      const number = parseLocalVersion(localVersion);
      if (!evaluators) {return null;}
      const { resultsFor, samplesFor } = evaluators;
      const payload = evaluators.compile(document, number, dataset && resultsFor ? { dataset, resultsFor } : null, samplesFor);
      return { error: '', payload };
    } catch (error) {
      return {
        payload: null,
        error: error instanceof Error ? error.message : tr('La versión de autoría local no está disponible.', 'The local authoring version is not available.'),
      };
    }
  }, [dataset, draft, evaluatorError, evaluators, localVersion]);

  if (!resolved) {return <ViewerSkeleton label={LOADING_TEXT[uiLang()]} shell />;}
  if (resolved.error) {return <main className="dv-runtime-error" role="alert">{resolved.error}</main>;}
  return <App initialPayload={resolved.payload} renderer={renderer} shell />;
}
