import { expect, test } from 'vitest';
import { planAgentProposal } from '../src/authoring/agent';
import { parseLocalCsv } from '../src/authoring/csv';
import { evaluateExpression } from '../src/authoring/modeling/evaluate';
import { formulaText } from '../src/authoring/modeling/expression';
import { LocalEvaluationError } from '../src/authoring/modeling/localEvaluationError';
import { createAuthoringDocument, createSeedModel } from '../src/authoring/seed';
import { validateCanonicalOperation } from '../src/authoring/types';
import { applyOps, getHeadVersion } from '../src/authoring/versioning';

const dataset = parseLocalCsv('Sales,Profit\n40,10', 'sales.csv');

function evaluate(name: string, ...args: (string | number)[]) {
  return evaluateExpression({ kind: 'func', name, children: args.map(value => ({ kind: 'literal', value })) },
    dataset.rows, { activeMetrics: new Set(), source: { dataset, model: createSeedModel() } });
}

test.each([
  [2 ** 53, 0, 2 ** 53],
  [-(2 ** 54), 2, -(2 ** 54)],
  [2 ** 52, -1, 4503599627370500],
  [4503599627370505, -1, 4503599627370500],
  [2.5, 0, 2],
  [3.5, 0, 4],
])('rounds %s to %s places with ties to even', (value, digits, expected) => {
  expect(evaluate('round', value, digits)).toBe(expected);
});

test.each(['2023-02-29', '1900-02-29', '0000-01-01'])('rejects invalid date %s', (date) => {
  expect(() => evaluate('year', date)).toThrow(LocalEvaluationError);
});

test('date arithmetic preserves early years and leap days', () => {
  expect(evaluate('date_add', '0099-12-31', 'days', 1)).toBe('0100-01-01');
  expect(evaluate('date_trunc', '0001-01-07', 'week_monday')).toBe('0001-01-01');
  expect(evaluate('date_add', '2000-02-28', 'days', 1)).toBe('2000-02-29');
});

test('the margin proposal produces an editable, executable profit ratio', () => {
  const doc = createAuthoringDocument();
  const proposal = planAgentProposal(doc, 'margin');
  const { model } = getHeadVersion(applyOps(doc, proposal.semantic_ops.map(validateCanonicalOperation)));
  const { expression } = model.metrics.find(metric => metric.name === 'ProfitMargin')!;
  expect(formulaText(expression).editable).toBe(true);
  expect(evaluateExpression(expression, dataset.rows, { activeMetrics: new Set(), source: { dataset, model } })).toBe(0.25);
});
