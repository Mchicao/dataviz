import React, { useEffect, useState } from 'react';
import type { AgentProposal } from './types';
import { AGENT_MODELS, loadAgentConfig, parseSelection, THINKING_LEVELS } from './agentSettings';
import type { AgentModel, AgentSelection, ThinkingLevel } from './agentSettings';
import { customVisualOpsRequireConfirmation } from '../visuals/custom/spec';
import type { KnowledgeConnection } from './KnowledgePanel';
import { tr } from '../uiText';
import { ProposalChange } from './ProposalChange';

const KnowledgePanel = React.lazy(() => import('./KnowledgePanel'));

interface AgentPanelProps {
  knowledge?: KnowledgeConnection;
  narrow?: boolean;
  title?: string;
  models?: readonly AgentModel[];
  thinkingLevels?: readonly ThinkingLevel[];
  proposal: AgentProposal | null;
  response?: string;
  previewError?: string;
  endpoint?: string;
  busy?: boolean;
  onCancel?: () => void;
  onCollapse: () => void;
  onPlan: (prompt: string, selection?: AgentSelection) => boolean | Promise<boolean>;
  onApply: () => void;
  onReject: () => void;
  referencedVisual?: { id: string; name: string; title?: string; intent?: string } | null;
  onClearReferencedVisual?: () => void;
  prefillPrompt?: string;
  onClearPrefill?: () => void;
}

const prompts = () => [
  tr('Diseña un resumen ejecutivo', 'Design an executive summary'),
  tr('Compara categorías', 'Compare categories'),
  tr('Mejora el contraste', 'Improve the contrast'),
  tr('Ordena y simplifica el layout', 'Tidy and simplify the layout'),
];

const PREFERENCE_KEY = 'dataviz.agent.selection.v1';
const levelLabels = () => ({ high: tr('Alto · equilibrado', 'High · balanced'), low: tr('Bajo · más rápido', 'Low · faster'), max: tr('Máximo · más pausado', 'Maximum · slower') });

export const AgentPanel: React.FC<AgentPanelProps> = ({ knowledge, narrow, title = tr('Asistente', 'Assistant'), models = AGENT_MODELS, thinkingLevels = THINKING_LEVELS, proposal, response, previewError, endpoint, busy = false, onCancel, onCollapse, onPlan, onApply, onReject, referencedVisual, onClearReferencedVisual, prefillPrompt, onClearPrefill }) => {
  const [knowledgeFor, setKnowledgeFor] = useState<symbol>();
  const searching = knowledge && knowledgeFor === knowledge.contextKey;
  const tabs = React.useRef<HTMLDivElement>(null);
  const tabId = React.useId();
  const selectTab = (index: number) => {
    setKnowledgeFor(index === 1 ? knowledge?.contextKey : undefined);
    tabs.current?.querySelectorAll('button')[index]?.focus();
  };
  const [prompt, setPrompt] = useState('');
  useEffect(() => {
    if (prefillPrompt) {
      setKnowledgeFor(undefined);
      setPrompt(prefillPrompt);
      onClearPrefill?.();
    }
  }, [prefillPrompt, onClearPrefill]);

  const [selection, setSelection] = useState<AgentSelection>({ model: 'local', thinking: 'high' });
  const [configured, setConfigured] = useState(false);
  const [configError, setConfigError] = useState('');
  const [loadingConfig, setLoadingConfig] = useState(Boolean(endpoint));
  const [confirmedHighCostProposal, setConfirmedHighCostProposal] = useState<AgentProposal | null>(null);
  const requiresHighCostConfirmation = proposal
    ? customVisualOpsRequireConfirmation(proposal.visual_ops)
    : false;
  const highCostConfirmed = proposal !== null && proposal === confirmedHighCostProposal;

  useEffect(() => {
    if (!endpoint) {return;}
    const controller = new AbortController();
    setLoadingConfig(true);
    void loadAgentConfig(endpoint, controller.signal).then((config) => {
      if (controller.signal.aborted) {return;}
      setConfigured(config.configured);
      let saved: AgentSelection | null = null;
      try { saved = parseSelection(JSON.parse(localStorage.getItem(PREFERENCE_KEY) ?? 'null')); } catch {}
      const supported = saved && (saved.model === 'local' || models.some((model) => model === saved.model))
        && thinkingLevels.some((level) => level === saved.thinking);
      setSelection(saved && supported ? saved : { model: config.configured ? config.default_model : 'local', thinking: config.default_thinking });
      setConfigError(config.configured ? '' : tr('Falta configurar la clave en el servidor.', 'The key is not configured on the server.'));
    }).catch(() => {
      if (!controller.signal.aborted) {setConfigError(tr('Servicio de IA desconectado. Sólo están disponibles las reglas locales.', 'AI service disconnected. Only local rules are available.'));}
    }).finally(() => {
      if (!controller.signal.aborted) {setLoadingConfig(false);}
    });
    return () => controller.abort();
  }, [endpoint, models, thinkingLevels]);

  const choose = (next: AgentSelection) => {
    setSelection(next);
    try { localStorage.setItem(PREFERENCE_KEY, JSON.stringify(next)); } catch {}
  };

  const submit = () => {
    const value = prompt.trim();
    if (!value || busy || loadingConfig || (selection.model !== 'local' && !configured)) {return;}
    const result = onPlan(value, selection);
    if (typeof result === 'boolean') { if (result) {setPrompt('');} }
    else {void result.then((success) => { if (success) {setPrompt('');} });}
  };

  return (
    <section aria-label={tr('Asistente de diseño', 'Design assistant')} className="dv-right-pane dv-agent-pane">
      <div hidden={narrow} className="dv-pane-header dv-clickable-pane-header" onClick={onCollapse} title={tr('Minimizar panel de asistente', 'Minimize assistant panel')}>
        <span className="dv-pane-title"><span aria-hidden="true" className="dv-pane-icon">✦</span><strong>{title ?? tr('Asistente', 'Assistant')}</strong></span>
        <span className="dv-agent-status">{busy
          ? <>{tr('Consultando', 'Working')}<span aria-hidden="true" className="dv-agent-dots"><i /><i /><i /></span></>
          : loadingConfig ? tr('Conectando…', 'Connecting…') : tr('Listo', 'Ready')}</span>
        <button aria-expanded="true" aria-label={tr('Minimizar asistente', 'Minimize assistant')} data-pane-toggle="agent" className="dv-pane-collapse" title={tr('Minimizar panel', 'Minimize panel')} type="button">»</button>
      </div>
      <div aria-live="polite" className="dv-sr-only">
        {proposal ? tr(`Propuesta lista. ${proposal.summary}`, `Proposal ready. ${proposal.summary}`) : ''}
      </div>
      {knowledge && <div className="dv-agent-tabs" ref={tabs} role="tablist" aria-label={tr('Asistente', 'Assistant')}>
        {[tr('Diseño', 'Design'), tr('Conocimiento', 'Knowledge')].map((label, index) => (
          <button type="button" key={label} role="tab" id={`${tabId}-${index}`} aria-controls={`${tabId}-panel-${index}`}
            aria-selected={Number(searching) === index} tabIndex={Number(searching) === index ? 0 : -1}
            onClick={() => selectTab(index)} onKeyDown={(event) => {
              if (event.key === 'Escape' && searching) {event.preventDefault(); selectTab(0); return;}
              if (!['ArrowLeft', 'ArrowRight', 'Home', 'End'].includes(event.key)) {return;}
              event.preventDefault();
              selectTab(event.key === 'Home' ? 0 : event.key === 'End' ? 1 : 1 - index);
            }}>{label}</button>
        ))}
      </div>}
      {knowledge && <div role="tabpanel" hidden={!searching} id={`${tabId}-panel-1`} aria-labelledby={`${tabId}-1`}>
        {searching && <React.Suspense fallback={<p role="status">{tr('Cargando búsqueda…', 'Loading search…')}</p>}>
          <KnowledgePanel key={knowledge.projectId} {...knowledge} onClose={() => selectTab(0)} />
        </React.Suspense>}
      </div>}
      <div className="dv-right-pane-body dv-agent-body" hidden={searching} role={knowledge ? 'tabpanel' : undefined} id={`${tabId}-panel-0`} aria-labelledby={knowledge ? `${tabId}-0` : undefined}>
        {proposal ? (
          <div className="dv-proposal">
            <div className="dv-proposal-summary">
              <span className="dv-proposal-label">{tr('Vista previa, sin aplicar', 'Preview, not applied')}</span>
              <strong>{proposal.summary}</strong>
              <p>{proposal.rationale.join(' ')}</p>
            </div>
            <div className="dv-proposal-changes">
              {proposal.visual_changes.map((change) => (
                <ProposalChange kind={change.kind} key={`${change.kind}-${change.visual_id}`}>
                  {change.after?.title ?? change.before?.title ?? change.visual_id}
                </ProposalChange>
              ))}
              {proposal.semantic_ops.map((operation) => (
                <span className="dv-change dv-change--semantic" key={`${operation.kind}-${operation.target}-${operation.name}`}>
                  ◇ {operation.kind} {operation.target}: {operation.name}
                </span>
              ))}
            </div>
            {requiresHighCostConfirmation && (
              <div className="dv-proposal-cost" role="alert">
                <strong>{tr('Visual de alto costo', 'High-cost visual')}</strong>
                <p>{tr('La estimación supera el presupuesto de consulta o render. Revisa el detalle antes de aplicar.', 'The estimate exceeds the query or render budget. Review the detail before applying.')}</p>
                <label>
                  <input
                    checked={highCostConfirmed}
                    onChange={(event) => setConfirmedHighCostProposal(
                      event.target.checked ? proposal : null,
                    )}
                    type="checkbox"
                  />
                  {tr('Permitir este visual de alto costo', 'Allow this high-cost visual')}
                </label>
              </div>
            )}
            <div className="dv-proposal-actions">
              <button className="dv-button-secondary" onClick={onReject} type="button">{tr('Rechazar', 'Reject')}</button>
              <button className="dv-button-primary" disabled={Boolean(previewError) || (requiresHighCostConfirmation && !highCostConfirmed)} onClick={onApply} type="button">{tr('Aplicar propuesta', 'Apply proposal')}</button>
            </div>
            {previewError && <p className="dv-proposal-error" role="alert">{tr('No se puede materializar el preview:', 'The preview cannot be built:')} {previewError}</p>}
            <details>
              <summary>{tr('Seguridad y supuestos', 'Safety and assumptions')}</summary>
              <ul>{proposal.warnings.map((warning) => <li key={warning}>{warning}</li>)}</ul>
            </details>
          </div>
        ) : (
          <div className="dv-agent-compose">
            {configError && <p className="dv-agent-help">{configError}</p>}
            {response && <p className="dv-agent-response" role="status">{response}</p>}
            <div className="dv-prompt-row">
              {referencedVisual && (
                <div className="dv-agent-reference-chip">
                  <span
                    className="dv-agent-reference-label"
                    title={`${tr('Visual referenciada:', 'Referenced visual:')} ${referencedVisual.title || referencedVisual.name}${referencedVisual.intent ? ` (${referencedVisual.intent})` : ''}`}
                  >
                    🎯 <strong>{tr('Visual referenciada:', 'Referenced visual:')}</strong> {referencedVisual.title || referencedVisual.name}
                    {referencedVisual.intent ? ` (${referencedVisual.intent})` : ''}
                  </span>
                  {onClearReferencedVisual && (
                    <button
                      aria-label={tr('Quitar referencia de visual', 'Remove visual reference')}
                      className="dv-agent-reference-clear"
                      onClick={onClearReferencedVisual}
                      title={tr('Quitar referencia', 'Remove reference')}
                      type="button"
                    >
                      ✕
                    </button>
                  )}
                </div>
              )}
              <label className="dv-sr-only" htmlFor="agent-prompt">{tr('Describe el dashboard', 'Describe the dashboard')}</label>
              <textarea
                id="agent-prompt"
                maxLength={2000}
                disabled={busy}
                onChange={(event) => setPrompt(event.target.value)}
                onKeyDown={(event) => {
                  if (event.key === 'Enter' && !event.shiftKey && !event.nativeEvent.isComposing && !event.repeat) {
                    event.preventDefault();
                    submit();
                  }
                }}
                placeholder={tr('Ej.: compara categorías o cambia el título de un gráfico', 'E.g. compare categories or change a chart title')}
                rows={3}
                value={prompt}
              />
              <div className="dv-agent-input-row">
                <select aria-label={tr('Modelo del agente', 'Agent model')} className="dv-agent-chip" disabled={busy || Boolean(proposal) || loadingConfig} value={selection.model} onChange={(event) => {
                  const next = parseSelection({ ...selection, model: event.target.value });
                  if (next) {choose(next);}
                }}>
                  <option value="local">{tr('Reglas locales', 'Local rules')}</option>
                  {models.map((model) => <option key={model} value={model} disabled={!configured}>{model}</option>)}
                </select>
                <select aria-label={tr('Nivel de razonamiento', 'Reasoning level')} className="dv-agent-chip" disabled={busy || Boolean(proposal) || selection.model === 'local'} value={selection.thinking} onChange={(event) => {
                  const next = parseSelection({ ...selection, thinking: event.target.value });
                  if (next) {choose(next);}
                }}>
                  {thinkingLevels.map((level) => <option key={level} value={level}>{levelLabels()[level].split(' ')[0]}</option>)}
                </select>
                {busy ? <button aria-label={tr('Cancelar', 'Cancel')} className="dv-agent-send" onClick={onCancel} title={tr('Cancelar solicitud', 'Cancel request')} type="button">×</button>
                  : <button aria-label={tr('Enviar', 'Send')} className="dv-agent-send" disabled={!prompt.trim() || loadingConfig || (selection.model !== 'local' && !configured)} onClick={submit} type="button">↑</button>}
              </div>
              <div className="dv-prompt-suggestions" aria-label={tr('Sugerencias de instrucciones', 'Suggested instructions')}>
                {prompts().map((item) => <button disabled={busy || loadingConfig || (selection.model !== 'local' && !configured)} key={item} onClick={() => { setPrompt(item); void onPlan(item, selection); }} type="button">{item}</button>)}
              </div>
            </div>
          </div>
        )}
      </div>
    </section>
  );
};
