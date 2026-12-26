import React, { useEffect, useRef, useState } from 'react';
import type { Metric, Operation, SemanticModel } from '../types';
import { addMetric, updateMetric } from '../operations';
import { jsonEqual } from '../jsonEqual';
import { CANONICAL_CONTRACT } from '../types';
import { formulaText, parseFormula, preflightModelOperations, scopeFromModel } from './expression';
import { tr } from '../../uiText';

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
    setError(printable.editable ? '' : tr(`${metric.name}: expresión no compatible con el editor de fórmulas.`, `${metric.name}: expression not supported by the formula editor.`));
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
      setError(tr('Escribe un nombre de métrica.', 'Enter a metric name.'));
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
      onApplyOperations(ops, tr(`${editing ? 'Actualizar' : 'Crear'} métrica ${metric.name}`, `${editing ? 'Update' : 'Create'} metric ${metric.name}`));
    } else if (editing) {
      setError(tr('Esta vista no puede actualizar métricas.', 'This view cannot update metrics.'));
      return;
    } else {
      submitted.current = { base: model, draft: latestDraft.current, metric };
      onAddMetric(metric);
    }
  };

  const creating = editing === null;
  return (
    <section className="dv-property-section">
      <div className="dv-section-heading"><h2>{tr('Métricas', 'Metrics')}</h2><span>{model.metrics.length}</span></div>
      <div className="dv-compact-form">
        <label>
          {tr('Nombre de métrica', 'Metric name')}
          <input
            aria-label={tr('Nombre de métrica', 'Metric name')}
            onChange={(e) => setName(e.target.value)}
            placeholder={tr('TicketPromedio', 'AverageTicket')}
            readOnly={!creating}
            value={name}
          />
        </label>
        <label>
          {tr('Fórmula', 'Formula')}
          <input
            aria-label={tr('Fórmula', 'Formula')}
            onChange={(e) => setFormula(e.target.value)}
            placeholder="IF(SUM([sales.Sales]) = 0, 0, SUM([sales.Profit]) / SUM([sales.Sales]))"
            value={formula}
          />
        </label>
        <label>
          {tr('Formato', 'Format')}
          <input aria-label={tr('Formato', 'Format')} onChange={(e) => setFormat(e.target.value)} placeholder="#,##0" value={format} />
        </label>
        <details>
          <summary>{tr('Sintaxis de fórmulas', 'Formula syntax')}</summary>
          <ul>
            <li>{tr('Campos [tabla.campo], métricas', 'Fields [table.field], metrics')} {tr('{Nombre}', '{Name}')}{tr(', parámetros @Nombre; califica el campo cuando exista en varias tablas.', ', parameters @Name; qualify the field when it exists in several tables.')}</li>
            <li>{tr('Comparaciones, + − × ÷, ||, AND, OR, NOT; condicional IF(condición, valor, alternativa).', 'Comparisons, + − × ÷, ||, AND, OR, NOT; conditional IF(condition, value, alternative).')}</li>
            <li>{tr('Agregaciones:', 'Aggregations:')} {[...CANONICAL_CONTRACT.semantic.expression.agg_funcs].join(', ')}.</li>
            <li>{tr('Funciones:', 'Functions:')} {[...CANONICAL_CONTRACT.semantic.expression.scalar_funcs].join(', ')}.</li>
          </ul>
        </details>
        {error && <p className="dv-proposal-error" role="alert">{error}</p>}
        <button disabled={creating && !name.trim()} onClick={submit} type="button">
          {creating ? tr('Crear métrica', 'Create metric') : tr('Guardar métrica', 'Save metric')}
        </button>
        {!creating && <button onClick={resetForm} type="button">{tr('Cancelar', 'Cancel')}</button>}
      </div>
      <ul className="dv-model-list">
        {model.metrics.length === 0 && <li className="dv-list-empty">{tr('No hay métricas.', 'No metrics.')}</li>}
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
                  aria-label={tr(`Editar métrica ${metric.name}`, `Edit metric ${metric.name}`)}
                  disabled={!onApplyOperations || !printable.editable}
                  onClick={() => startEdit(metric)}
                  title={printable.editable ? undefined : tr('La expresión usa construcciones que el editor de fórmulas no admite', 'The expression uses constructs the formula editor does not support')}
                  type="button"
                >
                  {tr('Editar', 'Edit')}
                </button>
                <button aria-label={tr(`Eliminar métrica ${metric.name}`, `Delete metric ${metric.name}`)} onClick={() => onRemoveMetric(metric.name)} type="button">{tr('Eliminar', 'Delete')}</button>
              </div>
            </li>
          );
        })}
      </ul>
    </section>
  );
};

