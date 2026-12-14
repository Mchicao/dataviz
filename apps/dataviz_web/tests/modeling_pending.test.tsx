import React from 'react';
import { cleanup, fireEvent, render, screen } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { CalculatedColumnForm } from '../src/authoring/modeling/CalculatedColumnForm';
import { MetricFormulaForm } from '../src/authoring/modeling/MetricFormulaForm';
import { materialize } from '../src/authoring/operations';
import { parseLocalCsv, semanticModelForDataset } from '../src/authoring/csv';
import type { Operation, SemanticModel } from '../src/authoring/types';

afterEach(cleanup);

describe('modeling forms wait for the canonical model before clearing a draft', () => {
  it.each(['column', 'metric'] as const)('%s retains an unconfirmed draft and clears only after acceptance', (kind) => {
    const model = semanticModelForDataset(parseLocalCsv('Amount\n2\n3', 'sales.csv'));
    const apply = vi.fn<(ops: Operation[], message: string) => void>();
    const component = (current: SemanticModel) => kind === 'column'
      ? <CalculatedColumnForm model={current} onApplyOperations={apply} />
      : <MetricFormulaForm model={current} onApplyOperations={apply} onAddMetric={vi.fn()} onRemoveMetric={vi.fn()} />;
    const view = render(component(model));
    const name = screen.getByLabelText(kind === 'column' ? 'Nombre de columna calculada' : 'Nombre de métrica') as HTMLInputElement;
    const formula = screen.getByLabelText(kind === 'column' ? 'Fórmula de columna calculada' : 'Fórmula') as HTMLInputElement;
    const text = kind === 'column' ? '[Amount] * 2' : 'SUM([sales.Amount])';
    fireEvent.change(name, { target: { value: 'Calculated' } });
    fireEvent.change(formula, { target: { value: text } });
    fireEvent.click(screen.getByRole('button', { name: kind === 'column' ? 'Crear columna' : 'Crear métrica' }));
    expect(apply).toHaveBeenCalledOnce();
    expect(name.value).toBe('Calculated');
    expect(formula.value).toBe(text);
    view.rerender(component(materialize(model, apply.mock.calls[0][0])));
    expect(name.value).toBe('');
    expect(formula.value).toBe('');
  });

  it.each(['column', 'metric'] as const)('%s keeps newer typing when an earlier submission is confirmed', (kind) => {
    const model = semanticModelForDataset(parseLocalCsv('Amount\n2\n3', 'sales.csv'));
    const apply = vi.fn<(ops: Operation[], message: string) => void>();
    const component = (current: SemanticModel) => kind === 'column'
      ? <CalculatedColumnForm model={current} onApplyOperations={apply} />
      : <MetricFormulaForm model={current} onApplyOperations={apply} onAddMetric={vi.fn()} onRemoveMetric={vi.fn()} />;
    const view = render(component(model));
    const name = screen.getByLabelText(kind === 'column' ? 'Nombre de columna calculada' : 'Nombre de métrica') as HTMLInputElement;
    const formula = screen.getByLabelText(kind === 'column' ? 'Fórmula de columna calculada' : 'Fórmula') as HTMLInputElement;
    fireEvent.change(name, { target: { value: 'Calculated' } });
    fireEvent.change(formula, { target: { value: kind === 'column' ? '[Amount] * 2' : 'SUM([sales.Amount])' } });
    fireEvent.click(screen.getByRole('button', { name: kind === 'column' ? 'Crear columna' : 'Crear métrica' }));
    fireEvent.change(formula, { target: { value: 'new draft' } });
    view.rerender(component(materialize(model, apply.mock.calls[0][0])));
    expect(name.value).toBe('Calculated');
    expect(formula.value).toBe('new draft');
  });
});
