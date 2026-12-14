import React, { useEffect } from 'react';
import type { PageTooltipState } from './types';
import { RUNTIME_RESULTS_SCHEMA_VERSION } from '../../runtime/types';
import type { RenderPlan, RuntimeResults } from '../../runtime/types';
import { renderPlan } from '../base/registry';

export interface PageTooltipOverlayProps {
  state: PageTooltipState;
  targetPlan?: RenderPlan;
  targetResults?: RuntimeResults;
  onClose?: () => void;
  className?: string;
}

export const PageTooltipOverlay: React.FC<PageTooltipOverlayProps> = ({
  state,
  targetPlan,
  targetResults = { schema_version: RUNTIME_RESULTS_SCHEMA_VERSION, visuals: {} },
  onClose,
  className = '',
}) => {
  useEffect(() => {
    const handleKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape' && state.isVisible && onClose) {
        onClose();
      }
    };
    window.addEventListener('keydown', handleKeyDown);
    return () => window.removeEventListener('keydown', handleKeyDown);
  }, [state.isVisible, onClose]);

  if (!state.isVisible) {
    return null;
  }

  const { position, targetPageId, sourceVisualId, dataContext } = state;

  return (
    <div
      className={`dataviz-page-tooltip-overlay ${className}`}
      role="tooltip"
      id={`tooltip_${sourceVisualId}`}
      aria-hidden={!state.isVisible}
      style={{
        left: `${position.x + 12}px`,
        pointerEvents: onClose ? 'auto' : 'none',
        position: 'fixed',
        top: `${position.y + 12}px`,
        zIndex: 9999,
      }}
    >
      <div className="dataviz-page-tooltip-header">
        <span>{`Page Tooltip: ${targetPageId}`}</span>
        {onClose && (
          <button
            type="button"
            aria-label="Cerrar vista previa de página"
            onClick={onClose}
          >
            Cerrar
          </button>
        )}
      </div>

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
        <p>{`Tooltip preview for ${sourceVisualId}`}</p>
      )}
    </div>
  );
};
