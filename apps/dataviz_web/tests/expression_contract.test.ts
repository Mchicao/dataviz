import { expect, test } from 'vitest';

import capabilities from '../../../rust/custom-visual/src/capabilities.json';
import contract from '../../../rust/semantic-authoring/tests/fixtures/expression_contract.json';
import { formulaText, parseFormula, scopeFromModel } from '../src/authoring/modeling/expression';
import { CANONICAL_CONTRACT, CANONICAL_CONTRACT_FIXTURE, validateCanonicalExpression } from '../src/authoring/types';
import { CANONICAL_LAYER_ROLES } from '../src/visuals/custom/spec';

const sorted = (names: readonly string[]) => [...names].sort();
const { expression, data_types } = CANONICAL_CONTRACT.semantic;

test.each(['agg_funcs', 'binary_ops', 'kinds', 'lod_names', 'scalar_funcs', 'unary_ops', 'window_funcs'] as const)('the editor knows every %s name the server saves', (key) => {
  expect(sorted(expression[key])).toEqual(sorted(contract[key]));
});

test('shares data types and custom visual roles with the server', () => {
  expect(sorted(data_types)).toEqual(sorted(contract.data_types));
  expect(sorted(CANONICAL_LAYER_ROLES)).toEqual(sorted(capabilities.roles));
});

test.each(contract.accepted)('opens the $kind example the server accepts', (example) => {
  expect(() => validateCanonicalExpression(example)).not.toThrow();
});

test.each(contract.rejected)('refuses the $kind example the server refuses', (example) => {
  expect(() => validateCanonicalExpression(example)).toThrow();
});

test('does not offer text editing when the text would lose part of the expression', () => {
  const field = { kind: 'field_ref', name: 'Amount', entity: 'Sales' } as const;
  expect(formulaText({ kind: 'agg', name: 'stddev_samp', children: [field] })).toEqual({ editable: true, text: 'STDDEV_SAMP([Sales.Amount])' });
  expect(formulaText({ kind: 'agg', name: 'percentile', op: '0.9', children: [field] }).editable).toBe(false);
  expect(formulaText({ kind: 'literal', value: '08:30', data_type: 'timestamp' }).editable).toBe(false);
  expect(formulaText({ ...field, op: 'related' }).editable).toBe(false);
  expect(() => parseFormula('PERCENTILE(1)', scopeFromModel(CANONICAL_CONTRACT_FIXTURE))).toThrow();
});
