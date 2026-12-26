import { presentationFromIR } from './presentationBridge';
import { validateCanonicalPresentationIR } from './types';
import type { AgentMessage, AgentProposal, Document, VisualOperation } from './types';
import { getHeadVersion } from './versioning';
import { addVisual, previewVisualOperations, removeVisual, updateVisual } from './visualOperations';
import { jsonEqual } from './jsonEqual';
import type { AgentSelection } from './agentSettings';
import { compareRemoteCostReport, customVisualOpsCostWarnings } from '../visuals/custom/costWarnings';
import { tr } from '../uiText';

const isRecord = (value: unknown): value is Record<string, unknown> => (
  typeof value === 'object' && value !== null && !Array.isArray(value)
);

export async function requestAgentProposal(
  endpoint: string,
  document: Document,
  prompt: string,
  selection: AgentSelection,
  pageId: string,
  selectedId: string | null,
  signal: AbortSignal,
  history: readonly AgentMessage[] = [],
): Promise<AgentProposal> {
  const head = getHeadVersion(document);
  const before = presentationFromIR(head.presentation_ir, pageId);
  const response = await fetch(`${endpoint}/proposals`, {
    body: JSON.stringify({
      prompt,
      history: history.slice(-20),
      model: selection.model,
      thinking: selection.thinking,
      base_version: head.number,
      page_id: pageId,
      selected_visual_id: selectedId,
      semantic_model: head.model,
      presentation: head.presentation_ir,
    }),
    headers: { 'Content-Type': 'application/json' },
    method: 'POST',
    signal,
  });
  const body: unknown = await response.json().catch(() => null);
  if (!response.ok) {
    throw new Error(isRecord(body) && typeof body.error === 'string'
      ? body.error : tr(`El servicio de IA no completó la solicitud (HTTP ${response.status}).`, `The AI service did not complete the request (HTTP ${response.status}).`));
  }
  if (!isRecord(body) || typeof body.reply !== 'string' || typeof body.proposal_id !== 'string'
    || body.base_version !== head.number || body.model !== selection.model || body.thinking !== selection.thinking) {
    throw new Error(tr('La respuesta de IA no corresponde a la solicitud. No se aplicó ningún cambio.', 'The AI response does not match the request. No change was applied.'));
  }
  const ir = validateCanonicalPresentationIR(body.presentation);
  if (ir.doc_id !== head.presentation_ir.doc_id || !ir.pages.some((page) => page.page_id === pageId)) {
    throw new Error(tr('La propuesta no corresponde al dashboard actual.', 'The proposal does not match the current dashboard.'));
  }
  const after = presentationFromIR(ir, pageId);
  const visualOps: VisualOperation[] = [];
  for (const visual of before.visuals) {
    const updated = after.visuals.find((candidate) => candidate.id === visual.id);
    if (!updated) {visualOps.push(removeVisual(visual.id));}
    else if (!jsonEqual(visual, updated)) {visualOps.push(updateVisual(updated));}
  }
  for (const visual of after.visuals) {
    if (!before.visuals.some((candidate) => candidate.id === visual.id)) {visualOps.push(addVisual(visual));}
  }
  const warnings = [tr('La IA recibe la estructura del dashboard, sin filas de datos.', 'The AI receives the dashboard structure, without data rows.'), tr('Aplicar guarda un borrador; no publica.', 'Applying saves a draft; it does not publish.')];
  const customWarnings = customVisualOpsCostWarnings(visualOps);
  if (customWarnings.length > 0) {
    warnings.push(...customWarnings);
    const mismatch = compareRemoteCostReport(body.cost_report, visualOps);
    if (mismatch) {warnings.push(mismatch);}
  }
  return {
    base_version: head.number,
    prompt,
    proposal_id: body.proposal_id,
    rationale: [tr(`Propuesta de ${selection.model} · razonamiento ${selection.thinking}.`, `Proposal from ${selection.model} · ${selection.thinking} reasoning.`)],
    semantic_ops: [],
    summary: body.reply,
    visual_changes: previewVisualOperations(before, visualOps),
    visual_ops: visualOps,
    warnings,
  };
}
