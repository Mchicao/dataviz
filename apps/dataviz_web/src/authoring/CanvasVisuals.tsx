import React, { useState } from 'react';
import { renderPlan } from '../visuals/base';
import type { RuntimePayload } from '../runtime/client';
import { RUNTIME_RESULTS_SCHEMA_VERSION } from '../runtime/types';
import { queryBody } from '../runtime/queryBody';
import type { QueryResults, RenderPlan, VisualSpec } from '../runtime/types';
import { previewResultsFor, renderPlanForPresentation } from './preview';
import type { LocalDataset } from './csv';
import { jsonEqual } from './jsonEqual';
import type { PresentationSnapshot, SemanticModel, VisualLayoutSpec } from './types';
import { isAnalysisKind } from './analysisRoles';
import type { RequestAnalysis } from '../visuals/advanced/analysisClient';
import type { AnalysisState } from '../visuals/advanced/analysisState';

const AnalysisVisual = React.lazy(() => import('../visuals/advanced/AnalysisVisual'));

const AnalysisPreview: React.FC<{
  analyze?: RequestAnalysis;
  data?: QueryResults;
  plan: RenderPlan;
  spec: VisualSpec;
}> = (props) => {
  const [state, setState] = useState<AnalysisState>();
  return <AnalysisVisual {...props} onChange={setState} state={state} />;
};

function analysisIdentity(spec: VisualSpec): string {
  return JSON.stringify([spec.kind, spec.query, spec.data_roles, spec.explain_by ?? null]);
}

export type CanvasRuntime =
  | { status: 'loading' }
  | { status: 'unavailable'; message: string }
  | { status: 'ready'; payload: RuntimePayload; baseline: readonly VisualLayoutSpec[]; modelChanged?: boolean };

export type RemoteVisualDataState = 'ready' | 'loading' | 'unavailable' | 'no-data' | 'pending-change';

const DATA_STATE_LABEL: Record<Exclude<RemoteVisualDataState, 'ready'>, string> = {
  loading: 'Cargando datos del servicio…',
  'no-data': 'Sin datos del servicio para este visual.',
  'pending-change': 'Sin datos hasta guardar este cambio.',
  unavailable: 'Datos del servicio no disponibles.',
};
const ANALYSIS_OFFLINE_LABEL = 'Disponible con datos del servicio. Guarda y conecta el proyecto para analizar.';

function sameDataIdentity(visual: VisualLayoutSpec, baseline: VisualLayoutSpec): boolean {
  const strip = ({ geometry: _g, title: _t, format_settings: _f, name: _n, ...rest }: VisualLayoutSpec) => rest;
  return jsonEqual(strip(visual), strip(baseline));
}

export function remoteCanvasRender(
  presentation: PresentationSnapshot,
  model: SemanticModel,
  runtime: CanvasRuntime,
): {
  plan: RenderPlan;
  results: Record<string, QueryResults>;
  states: RemoteVisualDataState[];
  analysis: { spec: VisualSpec; data?: QueryResults }[];
} {
  const local = renderPlanForPresentation(presentation, model);
  const visuals: VisualSpec[] = [];
  const results: Record<string, QueryResults> = {};
  const analysis: { spec: VisualSpec; data?: QueryResults }[] = [];
  const states = presentation.visuals.map((visual, index): RemoteVisualDataState => {
    if (runtime.status !== 'ready') {return runtime.status;}
    const baseline = runtime.baseline.find((candidate) => candidate.id === visual.id);
    if (!baseline) {return 'no-data';}
    if (runtime.modelChanged || !sameDataIdentity(visual, baseline)) {return 'pending-change';}
    const canonical = runtime.payload.plan.visuals.find((spec) => spec.name === visual.id);
    const data = runtime.payload.results.visuals[visual.id];
    const spec = local.visuals[index];
    if (canonical && isAnalysisKind(visual.kind) && canonical.kind === visual.kind) {
      const query = canonical.query ? JSON.parse(queryBody(canonical, [])) as VisualSpec['query'] : canonical.query;
      analysis[index] = { data, spec: { ...canonical, geometry: { ...spec.geometry }, query, title: spec.title } };
      return 'ready';
    }
    if (!canonical || !data) {return 'no-data';}
    visuals.push({
      ...spec,
      data_roles: { ...canonical.data_roles },
      format_string: canonical.format_string ?? spec.format_string,
    });
    results[spec.name] = data;
    return 'ready';
  });
  return { analysis, plan: { ...local, visuals }, results, states };
}

export function renderCanvasVisuals({ presentation, model, dataset, pageId, runtime, analyze }: {
  presentation: PresentationSnapshot;
  model: SemanticModel;
  dataset?: LocalDataset | null;
  pageId?: string;
  runtime?: CanvasRuntime;
  analyze?: RequestAnalysis;
}): React.ReactElement[] {
  const status = (visual: VisualLayoutSpec, state: string, label: string) => (
    <div className="dv-visual-data-state" data-data-state={state} key={`data-state-${visual.id}`}>
      {visual.format_settings.show_title && <strong>{visual.title}</strong>}
      <span>{label}</span>
    </div>
  );
  if (!runtime) {
    const renderable = { ...presentation, visuals: presentation.visuals.filter((visual) => !isAnalysisKind(visual.kind)) };
    const queue = renderPlan(
      renderPlanForPresentation(renderable, model),
      previewResultsFor(renderable.visuals, dataset, model, pageId),
    );
    return presentation.visuals.map((visual) => (
      isAnalysisKind(visual.kind) ? status(visual, 'unavailable', ANALYSIS_OFFLINE_LABEL) : queue.shift()!
    ));
  }
  const remote = remoteCanvasRender(presentation, model, runtime);
  const elements = renderPlan(remote.plan, { schema_version: RUNTIME_RESULTS_SCHEMA_VERSION, visuals: remote.results });
  const queue = [...elements];
  return remote.states.map((state, index) => {
    const analysisVisual = remote.analysis[index];
    if (state === 'ready' && analysisVisual && runtime.status === 'ready') {
      return (
        <React.Suspense fallback={<p role="status">Cargando análisis…</p>}
          key={`analysis-${analysisVisual.spec.name}-${analysisIdentity(analysisVisual.spec)}`}>
          <AnalysisPreview analyze={analyze} data={analysisVisual.data} plan={runtime.payload.plan} spec={analysisVisual.spec} />
        </React.Suspense>
      );
    }
    if (state === 'ready') {return queue.shift()!;}
    return status(presentation.visuals[index], state, DATA_STATE_LABEL[state]);
  });
}
