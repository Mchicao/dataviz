import type { Document } from './types';
import { presentationFromIR } from './presentationReader';
import { createInteractionIR, snapshot, validateDocument } from './documentValidation';

type Writer = typeof import('./presentationBridge').presentationToIR;

export function restoreDocument(document: Document, writer: Writer): Document;
export function restoreDocument(document: Document, writer?: Writer): Document | 'legacy';
export function restoreDocument(document: Document, writer?: Writer): Document | 'legacy' {
  const versions: Document['versions'] = [];
  for (const version of document.versions) {
    if (!version.presentation || !Array.isArray(version.presentation.visuals)) {
      throw new Error(`version ${version.number} has no authoring presentation snapshot`);
    }
    const presentationIR = version.presentation_ir
      ?? writer?.(version.presentation, document.doc_id);
    if (presentationIR === undefined) {return 'legacy';}
    const interactionIR = version.interaction_ir ?? createInteractionIR(document.doc_id);
    versions.push({
      ...version,
      interaction_ir: snapshot(interactionIR),
      presentation: presentationFromIR(presentationIR, version.active_page_id),
      presentation_ir: snapshot(presentationIR),
    });
  }
  const upgraded = { ...document, versions };
  validateDocument(upgraded);
  return upgraded;
}

export const AUTHORING_STORAGE_KEY = 'dataviz.authoring.project.v1';

export function readDraft(storage: Storage, key: string, writer: Writer): Document | null;
export function readDraft(storage: Storage, key: string, writer?: Writer): Document | null | 'legacy';
export function readDraft(storage: Storage, key: string, writer?: Writer): Document | null | 'legacy' {
  let raw: string | null;
  try {
    raw = storage.getItem(key);
  } catch {
    return null;
  }
  if (!raw) {return null;}
  try {
    const parsed = JSON.parse(raw) as Document;
    return restoreDocument(parsed, writer);
  } catch {
    try {
      storage.setItem(`${key}.corrupt`, raw);
    } catch {return null;}
    return null;
  }
}
