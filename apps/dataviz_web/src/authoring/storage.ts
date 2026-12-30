import type { Document } from './types';
import { validateDocument } from './documentValidation';
import { presentationToIR } from './presentationBridge';
import { readDraft } from './draftReader';

export { AUTHORING_STORAGE_KEY } from './draftReader';

export function loadDraft(storage: Storage, key: string): Document | null {
  return readDraft(storage, key, presentationToIR);
}

export function saveDraft(storage: Storage, key: string, document: Document): void {
  validateDocument(document);
  storage.setItem(key, JSON.stringify(document));
}
