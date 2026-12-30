import type { Document, RemoteAuthoringState, Version } from './types';
import { snapshot, validateDocument } from './documentValidation';
import { presentationFromIR } from './presentationReader';

const REMOTE_CHECKSUM_PATTERN = /^[0-9a-f]{64}$/;

export function isRemoteChecksum(value: string): boolean {
  return REMOTE_CHECKSUM_PATTERN.test(value);
}

export function remoteHeadDocument(state: RemoteAuthoringState): Document {
  const {head} = state;
  const docId = head.presentation.doc_id;
  const headVersion: Version = {
    created_at: head.created_at,
    interaction_ir: snapshot(head.interaction),
    message: head.message ?? '',
    model: snapshot(head.semantic),
    number: head.version_number,
    parent: null,
    presentation: presentationFromIR(head.presentation),
    presentation_ir: snapshot(head.presentation),
    status:
      state.published_version !== null && state.published_version === head.version_number
        ? 'published'
        : 'draft',
  };
  const doc: Document = { doc_id: docId, versions: [headVersion] };
  validateDocument(doc);
  return doc;
}
