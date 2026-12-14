import React, { useEffect, useRef, useState } from 'react';
import type { Metric, Operation, SemanticModel } from '../types';
import { addMetric, updateMetric } from '../operations';
import { jsonEqual } from '../jsonEqual';
import { CANONICAL_CONTRACT } from '../types';
import { formulaText, parseFormula, preflightModelOperations, scopeFromModel } from './expression';

export interface MetricFormulaDraft {
  editingName: string | null;
  name: string;
  formula: string;
  format: string;
  error: string;
}

export interface MetricFormulaFormProps {
  model: SemanticModel;
  onApplyOperations?: (ops: Operation[], message: string) => void;
  onAddMetric: (metric: Metric) => void;
  onRemoveMetric: (name: string) => void;
  draftRef?: React.MutableRefObject<MetricFormulaDraft | undefined>;
}

export const MetricFormulaForm: React.FC<MetricFormulaFormProps> = ({
  model,
  onApplyOperations,
  onAddMetric,
  onRemoveMetric,
  draftRef,
}) => {
  const init = draftRef?.current;
  const [editingName, setEditingName] = useState<string | null>(init?.editingName ?? null);
  const [name, setName] = useState(init?.name ?? '');
  const [formula, setFormula] = useState(init?.formula ?? '');
  const [format, setFormat] = useState(init?.format ?? '');
  const [error, setError] = useState(init?.error ?? '');
  const latestDraft = useRef<MetricFormulaDraft>({ editingName, error, format, formula, name });
  latestDraft.current = { editingName, error, format, formula, name };
  const submitted = useRef<{ base: SemanticModel; metric: Metric; draft: MetricFormulaDraft } | null>(null);

  useEffect(() => {
    if (draftRef) {draftRef.current = latestDraft.current;}
    return () => {
      if (draftRef) {draftRef.current = latestDraft.current;}
    };
  }, [draftRef, editingName, error, format, formula, name]);

  const editing = editingName === null ? null : model.metrics.find((m) => m.name === editingName) ?? null;

  useEffect(() => {
    if (editingName !== null && !editing) {setEditingName(null);}
  }, [editing, editingName]);

  const startEdit = (metric: Metric) => {
    const printable = formulaText(metric.expression);
    setEditingName(metric.name);
    setName(metric.name);
    setFormula(printable.editable ? printable.text : '');
    setFormat(metric.format_string ?? '');
    setError(printable.editable ? '' : `${metric.name}: expresión no compatible con el editor de fórmulas.`);
  };

  const resetForm = () => {
    submitted.current = null;
    setEditingName(null);
    setName('');
    setFormula('');
    setFormat('');
    setError('');
  };

  useEffect(() => {
    const pending = submitted.current;
    if (!pending || pending.base === model) {return;}
    const saved = model.metrics.find((metric) => metric.name === pending.metric.name);
    if (!saved || formulaText(saved.expression).text !== formulaText(pending.metric.expression).text
      || (saved.format_string ?? '') !== (pending.metric.format_string ?? '')) {return;}
    submitted.current = null;
    if (jsonEqual(latestDraft.current, pending.draft)) {
      setEditingName(null); setName(''); setFormula(''); setFormat(''); setError('');
    }
  }, [model]);

  const submit = () => {
    const trimmedName = name.trim();
    if (!editing && !trimmedName) {
      setError('Escribe un nombre de métrica.');
      return;
    }
    let expression;
    try {
      expression = parseFormula(formula, scopeFromModel(model, editing?.name));
    } catch (parseError) {
      setError(parseError instanceof Error ? parseError.message : String(parseError));
      return;
    }
    const formatString = format.trim();
    const metric: Metric = editing
      ? { ...editing, expression, format_string: formatString || undefined }
      : { name: trimmedName, expression, ...(formatString ? { format_string: formatString } : {}) };
    const ops: Operation[] = editing ? [updateMetric(metric)] : [addMetric(metric)];
    const problem = preflightModelOperations(model, ops);
    if (problem) {
      setError(problem);
      return;
    }
    if (onApplyOperations) {
      submitted.current = { base: model, draft: latestDraft.current, metric };
      onApplyOperations(ops, `${editing ? 'Actualizar' : 'Crear'} métrica ${metric.name}`);
    } else if (editing) {
      setError('Esta vista no puede actualizar métricas.');
      return;
    } else {
      submitted.current = { base: model, draft: latestDraft.current, metric };
      onAddMetric(metric);
    }
  };

  const creating = editing === null;
  return (
    <section className="dv-property-section">
      <div className="dv-section-heading"><h2>Métricas</h2><span>{model.metrics.length}</span></div>
      <div className="dv-compact-form">
        <label>
          Nombre de métrica
          <input
            aria-label="Nombre de métrica"
            onChange={(e) => setName(e.target.value)}
            placeholder="TicketPromedio"
            readOnly={!creating}
            value={name}
          />
        </label>
        <label>
          Fórmula
          <input
            aria-label="Fórmula"
            onChange={(e) => setFormula(e.target.value)}
            placeholder="IF(SUM([sales.Sales]) = 0, 0, SUM([sales.Profit]) / SUM([sales.Sales]))"
            value={formula}
          />
        </label>
        <label>
          Formato
          <input aria-label="Formato" onChange={(e) => setFormat(e.target.value)} placeholder="#,##0" value={format} />
        </label>
        <details>
          <summary>Sintaxis de fórmulas</summary>
          <ul>
            <li>Campos [tabla.campo], métricas {'{Nombre}'}, parámetros @Nombre; califica el campo cuando exista en varias tablas.</li>
            <li>Comparaciones, + − × ÷, ||, AND, OR, NOT; condicional IF(condición, valor, alternativa).</li>
            <li>Agregaciones: {[...CANONICAL_CONTRACT.semantic.expression.agg_funcs].join(', ')}.</li>
            <li>Funciones: {[...CANONICAL_CONTRACT.semantic.expression.scalar_funcs].join(', ')}.</li>
          </ul>
        </details>
        {error && <p className="dv-proposal-error" role="alert">{error}</p>}
        <button disabled={creating && !name.trim()} onClick={submit} type="button">
          {creating ? 'Crear métrica' : 'Guardar métrica'}
        </button>
        {!creating && <button onClick={resetForm} type="button">Cancelar</button>}
      </div>
      <ul className="dv-model-list">
        {model.metrics.length === 0 && <li className="dv-list-empty">No hay métricas.</li>}
        {model.metrics.map((metric) => {
          const printable = formulaText(metric.expression);
          return (
            <li key={metric.name}>
              <span>
                <strong>{metric.name}</strong>
                <small>{printable.text}{metric.format_string ? ` · ${metric.format_string}` : ''}</small>
              </span>
              <div className="dv-proposal-actions">
                <button
                  aria-label={`Editar métrica ${metric.name}`}
                  disabled={!onApplyOperations || !printable.editable}
                  onClick={() => startEdit(metric)}
                  title={printable.editable ? undefined : 'La expresión usa construcciones que el editor de fórmulas no admite'}
                  type="button"
                >
                  Editar
                </button>
                <button aria-label={`Eliminar métrica ${metric.name}`} onClick={() => onRemoveMetric(metric.name)} type="button">Eliminar</button>
              </div>
            </li>
          );
        })}
      </ul>
    </section>
  );
};

