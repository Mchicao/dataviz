import React, { useState } from 'react';
import { ImageClientContext } from '../visuals/base/imageClient';
import { renderPlan } from '../visuals/base/registry';
import { DECORATION_TYPES, importedVisualTitle, undrawnDecoration } from '../visuals/base/title';
import type { RuntimePayload } from '../runtime/client';
import { RUNTIME_RESULTS_SCHEMA_VERSION } from '../runtime/types';
import { queryBody } from '../runtime/queryBody';
import type { QueryResults, RenderPlan, VisualSpec } from '../runtime/types';
import { previewResultsFor } from './preview';
import { renderPlanForPresentation } from './presentationPlan';
import type { LocalDataset } from './csv';
import { jsonEqual } from './jsonEqual';
import type { PresentationSnapshot, SemanticModel, VisualLayoutSpec } from './types';
import { isAnalysisKind } from './analysisRoles';
import type { RequestAnalysis } from '../visuals/advanced/analysisClient';
import type { AnalysisState } from '../visuals/advanced/analysisState';
import { tr } from '../uiText';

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

type RemoteVisualDataState = 'ready' | 'decorative' | 'loading' | 'unavailable' | 'no-data' | 'pending-change';

const dataStateLabels = (): Record<Exclude<RemoteVisualDataState, 'ready'>, string> => ({
  decorative: '',
  loading: tr('Cargando datos del servicio…', 'Loading data from the service…'),
  'no-data': tr('Sin datos del servicio para este visual.', 'The service has no data for this visual.'),
  'pending-change': tr('Sin datos hasta guardar este cambio.', 'No data until this change is saved.'),
  unavailable: tr('Datos del servicio no disponibles.', 'Service data is not available.'),
});
const analysisOfflineLabel = () => tr('Disponible con datos del servicio. Guarda y conecta el proyecto para analizar.', 'Available with service data. Save and connect the project to analyze.');

function sameDataIdentity(visual: VisualLayoutSpec, baseline: VisualLayoutSpec): boolean {
  const strip = ({ geometry: _g, title: _t, format_settings: _f, name: _n, figure: _s, map_style: _m, ...rest }: VisualLayoutSpec) => rest;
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
    if (visual.kind === 'text_box' || visual.kind === 'shape') {
      visuals.push(local.visuals[index]);
      return 'ready';
    }
    if (runtime.status !== 'ready') {return runtime.status;}
    const baseline = runtime.baseline.find((candidate) => candidate.id === visual.id);
    if (!baseline) {return 'no-data';}
    if (runtime.modelChanged || !sameDataIdentity(visual, baseline)) {return 'pending-change';}
    const canonical = runtime.payload.plan.visuals.find((spec) => spec.name === visual.id);
    const data = runtime.payload.results.visuals[visual.id];
    const spec = local.visuals[index];
    if (canonical && data?.status !== 'data_unavailable' && isAnalysisKind(visual.kind) && canonical.kind === visual.kind) {
      const query = canonical.query ? JSON.parse(queryBody(canonical, [])) as VisualSpec['query'] : canonical.query;
      analysis[index] = { data, spec: { ...canonical, geometry: { ...spec.geometry }, query, title: spec.title } };
      return 'ready';
    }
    if (canonical?.kind === 'custom_visual' && !canonical.query && !canonical.custom_spec) {
      if (undrawnDecoration(canonical)) {return 'decorative';}
      visuals.push(spec);
      return 'ready';
    }
    if (!canonical || !data) {return 'no-data';}
    visuals.push({
      ...spec,
      data_roles: { ...canonical.data_roles },
      forecast: canonical.forecast,
      format_string: canonical.format_string ?? spec.format_string,
      image: canonical.image,
      labels: canonical.labels,
      parameter_domain: canonical.parameter_domain,
      role_formats: canonical.role_formats,
      role_labels: canonical.role_labels,
      connect_by: canonical.connect_by,
      horizontal: canonical.horizontal,
      role_aggregations: canonical.role_aggregations,
      second_axis: canonical.second_axis,
      selection_mode: canonical.selection_mode,
      slicer_style: canonical.slicer_style,
      stacked: canonical.stacked,
    });
    results[spec.name] = data;
    return 'ready';
  });
  return { analysis, plan: { ...local, visuals }, results, states };
}

export function renderCanvasVisuals({ presentation, model, dataset, pageId, runtime, analyze, images = {} }: {
  presentation: PresentationSnapshot;
  model: SemanticModel;
  dataset?: LocalDataset | null;
  pageId?: string;
  runtime?: CanvasRuntime;
  analyze?: RequestAnalysis;
  images?: React.ContextType<typeof ImageClientContext>;
}): React.ReactElement[] {
  const status = (visual: VisualLayoutSpec, state: string, label: string, title = visual.title) => (
    <div className="dv-visual-data-state" data-data-state={state} key={`data-state-${visual.id}`}>
      {visual.format_settings.show_title && title && !(state === 'decorative' && DECORATION_TYPES.has(title)) && <strong>{title}</strong>}
      {label && <span>{label}</span>}
    </div>
  );
  if (!runtime) {
    const renderable = { ...presentation, visuals: presentation.visuals.filter((visual) => !isAnalysisKind(visual.kind)) };
    const queue = renderPlan(
      renderPlanForPresentation(renderable, model),
      previewResultsFor(renderable.visuals, dataset, model, pageId),
    );
    return presentation.visuals.map((visual) => (
      isAnalysisKind(visual.kind) ? status(visual, 'unavailable', analysisOfflineLabel()) : queue.shift()!
    ));
  }
  const remote = remoteCanvasRender(presentation, model, runtime);
  const origin = runtime.status === 'ready' ? runtime.payload.plan.metadata?.origin : undefined;
  const elements = renderPlan(origin ? { ...remote.plan, metadata: { ...remote.plan.metadata, origin } } : remote.plan, { schema_version: RUNTIME_RESULTS_SCHEMA_VERSION, visuals: remote.results });
  const queue = [...elements];
  return remote.states.map((state, index) => {
    const analysisVisual = remote.analysis[index];
    if (state === 'ready' && analysisVisual && runtime.status === 'ready') {
      return (
        <React.Suspense fallback={<p role="status">{tr('Cargando análisis…', 'Loading analysis…')}</p>}
          key={`analysis-${analysisVisual.spec.name}-${analysisIdentity(analysisVisual.spec)}`}>
          <AnalysisPreview analyze={analyze} data={analysisVisual.data} plan={runtime.payload.plan} spec={analysisVisual.spec} />
        </React.Suspense>
      );
    }
    if (state === 'ready') {
      const element = queue.shift()!;
      return presentation.visuals[index].kind === 'image'
        ? <ImageClientContext.Provider key={element.key} value={images}>{element}</ImageClientContext.Provider> : element;
    }
    const visual = presentation.visuals[index];
    const canonical = runtime.status === 'ready' ? runtime.payload.plan.visuals.find((spec) => spec.name === visual.id) : undefined;
    const title = canonical?.title === visual.title ? canonical?.shape?.text ?? importedVisualTitle(canonical!, origin) : visual.title;
    return status(visual, state, dataStateLabels()[state], title);
  });
}
