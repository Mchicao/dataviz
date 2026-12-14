import { describe, expect, it } from 'vitest';
import { name } from '@gdp-ts/core';

import {
  authorizeAgentProposal,
  authorizePublication,
  authorizeRollback,
  requestRemotePublication,
} from '../src/proofs/authorization';
import type { AgentProposal } from '../src/authoring/types';

const proposal = (baseVersion: number): AgentProposal => ({
  proposal_id: 'prop-1',
  prompt: 'agrega un título',
  summary: 'titulo del lienzo',
  rationale: [],
  warnings: [],
  base_version: baseVersion,
  semantic_ops: [],
  visual_ops: [],
  visual_changes: [],
});

describe('proofs de autorización (GDP)', () => {
  it('aprueba una propuesta cuyo base_version coincide con el head', () => {
    const result = name(proposal(3), 3, (p, head) =>
      authorizeAgentProposal(p, head, { previewError: '', remoteMode: false }));
    expect(result.proof?.kind).toBe('ProposalApproved');
    expect(result.error).toBeUndefined();
  });

  it('rechaza una propuesta generada sobre otra versión (identidad de valor)', () => {
    const result = name(proposal(2), 3, (p, head) =>
      authorizeAgentProposal(p, head, { previewError: '', remoteMode: false }));
    expect(result.proof).toBeUndefined();
    expect(result.error).toContain('v2');
  });

  it('rechaza publicación local sin permiso y autoriza con permiso', () => {
    const state = {
      canRequestPublish: false,
      datasetMissing: false,
      hasPendingProposal: false,
      hasPublicationHook: true,
      importBusy: false,
      mode: 'local' as const,
      remoteReady: false,
    };
    expect(name(4, (v) => authorizePublication(v, state)).error).toContain('permiso');
    const granted = name(4, (v) => authorizePublication(v, { ...state, canRequestPublish: true }));
    expect(granted.proof?.kind).toBe('PublicationAuthorized');
  });

  it('rechaza rollback remoto sin head durable', () => {
    const result = name(2, (v) => authorizeRollback(v, {
      canRevert: true,
      hasRemoteHead: false,
      importBusy: false,
      remoteMode: true,
      remoteReady: true,
    }));
    expect(result.error).toContain('head durable');
  });

  it('requestRemotePublication envía la versión exacta del proof al servicio', async () => {
    const calls: { path: string; init: { method: string; body: string } }[] = [];
    const fetchImpl = async (path: string, init: { method: 'POST'; body: string }) => {
      calls.push({ path, init });
      return new Response('{"id":"cand-12345678","target_version":7}', { status: 201 });
    };
    const outcome = await name(7, (target) => {
      const authorized = authorizePublication(target, {
        canRequestPublish: true,
        datasetMissing: false,
        hasPendingProposal: false,
        hasPublicationHook: true,
        importBusy: false,
        mode: 'remote',
        remoteReady: true,
      });
      if (!authorized.proof) {throw new Error(authorized.error);}
      return requestRemotePublication({ fetchImpl, projectId: 'proj 9' }, target, authorized.proof);
    });
    expect(outcome.ok).toBe(true);
    expect(outcome.status).toBe(201);
    expect(calls[0]?.path).toBe('/api/projects/proj%209/publication-requests');
    expect(calls[0]?.init.body).toBe('{"target_version":7}');
  });
});
