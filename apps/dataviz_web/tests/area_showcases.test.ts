import { expect, test } from 'vitest';
import { createClaims, createFinanceShowcase, financeFilters } from '../src/demos/financeShowcase';
import { createLogisticsShowcase, createStock, logisticsFilters } from '../src/demos/logisticsShowcase';
import { createProcurementShowcase, createPurchases, procurementFilters } from '../src/demos/procurementShowcase';
import type { QueryResults } from '../src/runtime/types';

const sum = <T,>(items: readonly T[], value: (item: T) => number) => items.reduce((total, item) => total + value(item), 0);
const only = (result: QueryResults) => (Object.values(result) as number[])[0];
const column = (result: QueryResults, name: string) => result[name] as number[];
const matches = (first: number, second: number, filter: readonly string[]) => (!filter[0] || first === Number(filter[0])) && (!filter[1] || second === Number(filter[1]));

const FILTERS = [[], ['1'], ['', '2'], ['2', '1']] as const;

test.each(FILTERS)('finance visuals add up to the filtered claims (%s, %s)', (...filter) => {
  const { visuals } = createFinanceShowcase('en', filter).results;
  const claims = createClaims().filter(({ payer, service }) => matches(payer, service, filter));
  const billed = sum(claims, (claim) => claim.billed);
  const collected = sum(claims, (claim) => claim.collected.at(-1) ?? 0);
  const writtenOff = sum(claims, (claim) => claim.writtenOff);
  expect(only(visuals['kpi-0'])).toBe(billed - collected - writtenOff);
  expect(only(visuals['kpi-1'])).toBe(billed);
  expect(only(visuals['kpi-3'])).toBe(collected / billed);
  expect(sum(column(visuals.states, 'measure:Amount'), Number)).toBe(billed);
  expect(column(visuals.cohorts, 'measure:Collected')).toHaveLength(117);
});

test('collections never shrink with age or exceed the billed amount', () => {
  for (const { billed, collected, writtenOff } of createClaims()) {
    expect(collected.every((amount, age) => age === 0 || amount >= collected[age - 1])).toBe(true);
    expect((collected.at(-1) ?? 0) + writtenOff).toBeLessThanOrEqual(billed);
  }
});

test.each(FILTERS)('logistics visuals add up to the filtered stock (%s, %s)', (...filter) => {
  const { visuals } = createLogisticsShowcase('en', filter).results;
  const items = createStock().filter(({ group, store }) => matches(store, group, filter));
  const inventory = sum(items, ({ history }) => history[14].closing);
  const ref = 'measure:Inventory, US dollars';
  const months = visuals.trend['field:Month'] as string[];
  expect(only(visuals['kpi-0'])).toBe(inventory);
  expect(sum(column(visuals.trend, ref).filter((_, index) => months[index] === 'Mar 26'), Number)).toBe(inventory);
  expect(sum(column(visuals.flow, ref), Number)).toBe(inventory);
  expect(sum(column(visuals.tree, ref), Number)).toBe(inventory);
});

test('each month of stock opens with the previous closing', () => {
  for (const { history } of createStock()) {
    history.forEach(({ closing, issued, lost, opening, received }, month) => {
      expect(closing).toBe(opening + received - issued - lost);
      expect(opening).toBe(month > 0 ? history[month - 1].closing : opening);
    });
  }
});

test.each(FILTERS)('procurement visuals add up to the filtered purchases (%s, %s)', (...filter) => {
  const { visuals } = createProcurementShowcase('en', filter).results;
  const purchases = createPurchases().filter(({ group, type }) => matches(group, type, filter));
  const extra = sum(purchases, (item) => item.extra);
  expect(purchases.every(({ lines, outcomes }) => sum(outcomes, Number) === lines)).toBe(true);
  expect(only(visuals['kpi-1'])).toBe(sum(purchases, ({ lines }) => lines));
  expect(only(visuals['kpi-2'])).toBe(sum(purchases, ({ spend }) => spend) + extra);
  expect(sum(column(visuals.mix, 'measure:Purchases'), Number)).toBe(only(visuals['kpi-2']));
  expect(sum(column(visuals.cost, 'measure:Extra cost vs contract'), Number)).toBe(extra);
});

test.each([
  ['finance', createFinanceShowcase, financeFilters],
  ['logistics', createLogisticsShowcase, logisticsFilters],
  ['procurement', createProcurementShowcase, procurementFilters],
] as const)('every %s filter combination has finite values', (_, create, filters) => {
  const [first, second] = filters('es').map(({ options }) => ['', ...options.map((_option, index) => String(index))]);
  for (const left of first) {
    for (const right of second) {
      for (const [name, result] of Object.entries(create('es', [left, right]).results.visuals)) {
        const numbers = Object.values(result).flat().filter((value) => typeof value === 'number');
        expect(numbers.every(Number.isFinite), `${name} with ${left || 'all'}, ${right || 'all'}`).toBe(true);
      }
    }
  }
});
