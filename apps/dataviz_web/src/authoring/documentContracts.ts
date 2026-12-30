import type { Document } from './types';
import { presentationToIR } from './presentationBridge';
import { restoreDocument } from './draftReader';

export { createInteractionIR, snapshot, validateDocument } from './documentValidation';

export function upgradeDocumentContracts(document: Document): Document {
  return restoreDocument(document, presentationToIR);
}
