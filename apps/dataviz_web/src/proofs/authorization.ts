import { defineProof } from '@gdp-ts/core';
import type { Named, Proof } from '@gdp-ts/core';

import type { AgentProposal } from '../authoring/types';
import { tr } from '../uiText';

export type Authorization<ProofT> =
  | { readonly proof: ProofT; readonly error?: undefined }
  | { readonly proof?: undefined; readonly error: string };

const ProposalApproved = defineProof('ProposalApproved');
export interface ProposalApproved<P, V> extends Proof<'ProposalApproved', [P, V]> {}

const PublicationAuthorized = defineProof('PublicationAuthorized');
export interface PublicationAuthorized<V> extends Proof<'PublicationAuthorized', [V]> {}

const RollbackAuthorized = defineProof('RollbackAuthorized');
export interface RollbackAuthorized<V> extends Proof<'RollbackAuthorized', [V]> {}

export function authorizeAgentProposal<P, V>(
  proposal: Named<P, AgentProposal>,
  head: Named<V, number>,
  state: { readonly remoteMode: boolean; readonly previewError: string },
): Authorization<ProposalApproved<P, V>> {
  if (state.remoteMode) {
    return { error: tr('En este proyecto las propuestas del asistente se pueden previsualizar, pero no aplicar directamente.', 'In this project, assistant proposals can be previewed but not applied directly.') };
  }
  if (proposal.value.base_version !== head.value) {
    return { error: tr(`La propuesta fue creada sobre v${proposal.value.base_version}; el proyecto ya está en v${head.value}. Vuelve a generarla.`, `The proposal was created on v${proposal.value.base_version}; the project is now at v${head.value}. Generate it again.`) };
  }
  if (state.previewError) {
    return { error: tr(`No se puede aplicar una propuesta cuyo preview falló: ${state.previewError}`, `A proposal whose preview failed cannot be applied: ${state.previewError}`) };
  }
  return { proof: ProposalApproved.prove(proposal, head) };
}

export interface PublicationState {
  readonly mode: 'remote' | 'local';
  readonly remoteReady: boolean;
  readonly canRequestPublish: boolean;
  readonly hasPublicationHook: boolean;
  readonly hasPendingProposal: boolean;
  readonly importBusy: boolean;
  readonly datasetMissing: boolean;
}

export function authorizePublication<V>(
  targetVersion: Named<V, number>,
  state: PublicationState,
): Authorization<PublicationAuthorized<V>> {
  if (state.mode === 'remote') {
    if (!state.remoteReady) {
      return { error: tr('Espera a que el proyecto termine de cargarse para solicitar la publicación.', 'Wait until the project finishes loading before requesting publication.') };
    }
    return { proof: PublicationAuthorized.prove(targetVersion) };
  }
  if (!state.hasPublicationHook) {
    return { error: tr('La publicación autoritativa se gestiona mediante el servicio gobernado.', 'Publication is managed by the governed service.') };
  }
  if (!state.canRequestPublish) {
    return { error: tr('No tienes permiso para solicitar una publicación.', 'You do not have permission to request publication.') };
  }
  if (state.hasPendingProposal) {
    return { error: tr('Aplica o rechaza la propuesta del agente antes de solicitar publicación.', 'Apply or reject the agent proposal before requesting publication.') };
  }
  if (state.importBusy) {
    return { error: tr('Espera a que termine la importación de datos antes de solicitar publicación.', 'Wait for the data import to finish before requesting publication.') };
  }
  if (state.datasetMissing) {
    return { error: tr('Los datos importados no están disponibles; reimporta el CSV antes de solicitar publicación.', 'The imported data is not available; import the CSV again before requesting publication.') };
  }
  return { proof: PublicationAuthorized.prove(targetVersion) };
}

export interface RemotePublicationOutcome {
  readonly ok: boolean;
  readonly status: number;
  readonly body: unknown;
}

export async function requestRemotePublication<V>(
  deps: {
    readonly projectId: string;
    readonly fetchImpl: (path: string, init: { readonly method: 'POST'; readonly body: string }) => Promise<Response>;
  },
  targetVersion: Named<V, number>,
  _proof: PublicationAuthorized<V>,
): Promise<RemotePublicationOutcome> {
  const response = await deps.fetchImpl(
    `/api/projects/${encodeURIComponent(deps.projectId)}/publication-requests`,
    { method: 'POST', body: JSON.stringify({ target_version: targetVersion.value }) },
  );
  return { ok: response.ok, status: response.status, body: await response.json().catch(() => null) };
}

export function authorizeRollback<V>(
  target: Named<V, number>,
  state: {
    readonly canRevert: boolean;
    readonly remoteMode: boolean;
    readonly remoteReady: boolean;
    readonly hasRemoteHead: boolean;
    readonly importBusy: boolean;
  },
): Authorization<RollbackAuthorized<V>> {
  if (!state.canRevert) {
    return { error: tr('No tienes permiso para revertir este proyecto.', 'You do not have permission to restore this project.') };
  }
  if (state.importBusy) {
    return { error: tr('Espera a que termine la importación de datos antes de restaurar.', 'Wait for the data import to finish before restoring.') };
  }
  if (state.remoteMode) {
    if (!state.remoteReady) {
      return { error: tr('Espera a que el proyecto termine de cargarse para restaurar una versión.', 'Wait until the project finishes loading before restoring a version.') };
    }
    if (!state.hasRemoteHead) {
      return { error: tr('El proyecto remoto no tiene un head durable cargado.', 'The project has no saved version loaded.') };
    }
  }
  return { proof: RollbackAuthorized.prove(target) };
}
