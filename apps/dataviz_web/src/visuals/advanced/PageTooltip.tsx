import React, { useEffect } from 'react';
import './pageTooltip.css';
import type { PageTooltipState } from './types';
import { RUNTIME_RESULTS_SCHEMA_VERSION } from '../../runtime/types';
import type { RenderPlan, RuntimeResults, VisualSpec } from '../../runtime/types';
import { renderPlan } from '../base/registry';
import { usePanelFocus } from '../../usePanelFocus';
import { tr } from '../../uiText';

export interface PageTooltipOverlayProps {
  state: PageTooltipState;
  sourceSpec?: VisualSpec;
  fields?: readonly string[];
  targetPlan?: RenderPlan;
  targetResults?: RuntimeResults;
  onClose?: () => void;
  className?: string;
}

function summarizeVisualContext(
  spec: VisualSpec,
  results: Record<string, unknown> | undefined,
  fields?: readonly string[],
): Record<string, unknown> | undefined {
  if (!results) {return undefined;}
  const context: Record<string, unknown> = {};
  const allowedFields = fields && fields.length > 0 ? new Set(fields) : null;
  for (const [key, rawVal] of Object.entries(results)) {
    const cleanKey = key.replace(/^(field|measure|entity):/, '');
    if (/^__inline_\d+$/.test(cleanKey)) {continue;}
    if (allowedFields && !allowedFields.has(cleanKey) && !allowedFields.has(key)) {continue;}
    const val = Array.isArray(rawVal) ? rawVal[0] : rawVal;
    if (typeof val === 'string' || typeof val === 'number' || typeof val === 'boolean') {
      context[cleanKey] = val;
    }
  }
  if (Object.keys(context).length === 0 && spec.title) {
    context.Visual = spec.title;
  }
  return Object.keys(context).length > 0 ? context : undefined;
}

export const PageTooltipOverlay: React.FC<PageTooltipOverlayProps> = ({
  state,
  sourceSpec,
  fields,
  targetPlan,
  targetResults = { schema_version: RUNTIME_RESULTS_SCHEMA_VERSION, visuals: {} },
  onClose,
  className = '',
}) => {
  const panel = usePanelFocus<HTMLDivElement>(state.isVisible && Boolean(onClose));
  useEffect(() => {
    const handleKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape' && !e.defaultPrevented && !e.isComposing && state.isVisible && onClose) {
        onClose();
      }
    };
    window.addEventListener('keydown', handleKeyDown);
    return () => window.removeEventListener('keydown', handleKeyDown);
  }, [state.isVisible, onClose]);

  if (!state.isVisible) {
    return null;
  }

  const { position, targetPageId, sourceVisualId } = state;
  const dataContext = state.dataContext
    ?? (sourceSpec && summarizeVisualContext(sourceSpec, targetResults.visuals[sourceSpec.name], fields));
  const preview = tr('Vista previa', 'Preview');

  return (
    <div
      className={`dataviz-page-tooltip-overlay ${className}`}
      role={onClose ? 'dialog' : undefined}
      ref={panel}
      tabIndex={onClose ? -1 : undefined}
      aria-label={onClose ? `${preview}: ${targetPageId}` : undefined}
      aria-hidden={!state.isVisible}
      style={{
        left: `clamp(8px, ${position.x + 12}px, 100vw - 452px)`,
        pointerEvents: onClose ? 'auto' : 'none',
        position: 'fixed',
        top: `clamp(8px, ${position.y + 12}px, 25dvh)`,
        zIndex: 9999,
      }}
    >
      {onClose && (
        <button
          className="dataviz-page-tooltip-close"
          type="button"
          aria-label={tr('Cerrar vista previa', 'Close preview')}
          onClick={onClose}
        >
          {tr('Cerrar', 'Close')}
        </button>
      )}
      <div role="tooltip" id={`tooltip_${sourceVisualId}`}>
        <div className="dataviz-page-tooltip-header">{`${preview}: ${targetPageId}`}</div>
        {targetPlan ? (
          <div className="dataviz-page-tooltip-content">
            {renderPlan(targetPlan, targetResults).map((el, index) => (
              <div key={targetPlan.visuals[index]?.name ?? index}>{el}</div>
            ))}
          </div>
        ) : dataContext ? (
          <div className="dataviz-page-tooltip-context">
            <ul>
              {Object.entries(dataContext).map(([k, v]) => (
                <li key={k}>
                  <span>{`${k}:`}</span>
                  <strong>{String(v)}</strong>
                </li>
              ))}
            </ul>
          </div>
        ) : (
          <p>{`${preview}: ${sourceVisualId}`}</p>
        )}
      </div>
    </div>
  );
};
