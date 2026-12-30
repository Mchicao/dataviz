import { INTERACTION_IR_SCHEMA_VERSION } from '../interactions/types';
import type { InteractionIR } from '../interactions/types';
import type { Document } from './types';
import { jsonEqual } from './jsonEqual';
import { validateModelReferences } from './semanticValidation';
import { presentationFromIR } from './presentationReader';

export function createInteractionIR(docId: string): InteractionIR {
  return {
    doc_id: docId,
    global_filters: [],
    metadata: {},
    pages: [],
    schema_version: INTERACTION_IR_SCHEMA_VERSION,
  };
}

function validateInteractionIR(ir: InteractionIR, docId: string): void {
  if (ir.schema_version !== INTERACTION_IR_SCHEMA_VERSION) {
    throw new Error(`Incompatible InteractionIR schema_version: ${ir.schema_version}`);
  }
  if ((ir.doc_id ?? '') !== docId) {
    throw new Error(`InteractionIR doc_id must equal document doc_id "${docId}"`);
  }
  const pageIds = (ir.pages ?? []).map((page) => page.page_id);
  if (new Set(pageIds).size !== pageIds.length) {throw new Error('duplicate InteractionIR page_id');}
  const filterIds = (ir.global_filters ?? []).map((filter) => filter.filter_id);
  if (new Set(filterIds).size !== filterIds.length) {throw new Error('duplicate InteractionIR global filter_id');}
}

export function snapshot<T>(value: T): T {
  return JSON.parse(JSON.stringify(value)) as T;
}

export function validateDocument(doc: Document): void {
  if (!doc.doc_id || typeof doc.doc_id !== 'string') {
    throw new Error('doc_id is required');
  }
  if (!doc.versions || doc.versions.length === 0) {
    throw new Error('Document must have at least one version');
  }
  const numbers = doc.versions.map((v) => v.number);
  const sorted = [...numbers].sort((a, b) => a - b);
  if (
    JSON.stringify(numbers) !== JSON.stringify(sorted) ||
    new Set(numbers).size !== numbers.length
  ) {
    throw new Error('versions must be unique and strictly increasing by number');
  }
  const publishedCount = doc.versions.filter((v) => v.status === 'published').length;
  if (publishedCount > 1) {
    throw new Error('at most one published version is allowed');
  }
  for (const version of doc.versions) {
    if (version.dataset_fingerprint !== undefined
      && typeof version.dataset_fingerprint !== 'string') {
      throw new Error(`version ${version.number} has an invalid dataset_fingerprint`);
    }
    assertUnique(version.presentation.visuals.map((visual) => visual.id), 'visual id', version.number);
    assertUnique(version.presentation.visuals.map((visual) => visual.name), 'visual name', version.number);
    if (!version.presentation_ir) {throw new Error(`version ${version.number} is missing PresentationIR`);}
    if (version.presentation_ir.doc_id !== doc.doc_id) {
      throw new Error(`version ${version.number} PresentationIR doc_id does not match document`);
    }
    const pageId = version.active_page_id ?? version.presentation_ir.pages[0]?.page_id;
    const projected = presentationFromIR(version.presentation_ir, pageId);
    if (!jsonEqual(projected, version.presentation)) {
      throw new Error(`version ${version.number} presentation cache diverges from canonical PresentationIR`);
    }
    if (!version.interaction_ir) {throw new Error(`version ${version.number} is missing InteractionIR`);}
    validateInteractionIR(version.interaction_ir, doc.doc_id);
    const semanticSections = [
      ['entity', version.model.entities],
      ['relationship', version.model.relationships],
      ['metric', version.model.metrics],
      ['parameter', version.model.parameters],
      ['filter', version.model.filters],
      ['rls_intent', version.model.rls_intents],
    ] as const;
    for (const [label, items] of semanticSections) {
      assertUnique(items.map((item) => item.name), `${label} name`, version.number);
    }
    validateModelReferences(version.model);
  }
}

function assertUnique(values: string[], label: string, version: number): void {
  if (new Set(values).size !== values.length) {
    throw new Error(`duplicate ${label} in version ${version}`);
  }
}
