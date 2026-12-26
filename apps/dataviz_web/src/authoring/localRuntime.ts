import type { RuntimePayload } from '../runtime/client';
import { RENDER_PLAN_SCHEMA_VERSION, RUNTIME_RESULTS_SCHEMA_VERSION } from '../runtime/types';
import type { LocalDataset } from './csv';
import { datasetFingerprint } from './csv';
import { visualFromIR } from './presentationBridge';
import type { previewResultsFor } from './preview';
import { renderPlanForPresentation } from './presentationPlan';
import type { sampleResultsFor } from './samplePreview';
import type { Document, Version } from './types';

export interface LocalPreviewSource {
  readonly dataset: LocalDataset;
  readonly resultsFor: typeof previewResultsFor;
}

function versionByNumber(document: Document, number?: number): Version {
  if (number === undefined) {return document.versions[document.versions.length - 1];}
  const version = document.versions.find((candidate) => candidate.number === number);
  if (!version) {throw new Error(`versión ${number} inexistente en el documento local "${document.doc_id}"`);}
  return version;
}

export function compileLocalRuntimePayload(
  document: Document,
  versionNumber?: number,
  source: LocalPreviewSource | null = null,
  samplesFor?: typeof sampleResultsFor,
): RuntimePayload {
  const version = versionByNumber(document, versionNumber);
  const usable = source
    && version.dataset_fingerprint
    && datasetFingerprint(source.dataset) === version.dataset_fingerprint
    ? source
    : null;
  const pages = version.presentation_ir.pages.filter((page) => !page.is_hidden);
  const pagePlans = pages.map((page) => {
    const visuals = page.visuals.filter((visual) => visual.is_visible !== false).map((visual) => {
      const projected = visualFromIR(visual);
      return pages.length === 1 ? projected : { ...projected, name: JSON.stringify([page.page_id, projected.name]) };
    });
    const authoredPlan = renderPlanForPresentation({
      canvas: { background_color: page.theme.background_color, height: page.height, width: page.width },
      visuals,
    }, version.model);
    return {
      results: (usable
        ? usable.resultsFor(visuals, usable.dataset, version.model, page.page_id)
        : samplesFor?.(visuals, version.model, page.page_id))?.visuals ?? {},
      visuals: authoredPlan.visuals.map((visual) => ({ ...visual, page: page.page_id })),
    };
  });
  const plan: RuntimePayload['plan'] = {
    description: 'Vista previa local del editor DataVIZ',
    metadata: {
      authoring_status: version.status,
      authoring_version: version.number,
      interaction_ir: version.interaction_ir,
      local_authoring: true,
      page_order: pages.map((page) => page.page_id),
      page_titles: Object.fromEntries(pages.map((page) => [page.page_id, page.display_name || page.name])),
      source: { artifact_name: document.doc_id },
      title: version.presentation_ir.title || version.model.name,
    },
    schema_version: RENDER_PLAN_SCHEMA_VERSION,
    visuals: pagePlans.flatMap((page) => page.visuals),
  };
  return {
    plan,
    results: {
      schema_version: RUNTIME_RESULTS_SCHEMA_VERSION,
      visuals: Object.fromEntries(pagePlans.flatMap((page) => Object.entries(page.results))),
    },
  };
}
