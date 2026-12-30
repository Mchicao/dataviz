import { expect, test } from 'vitest';
import { validateInteractionValues } from '../src/interactions/types';

test('relative dates distinguish period offsets from include-today flags', () => {
  const validate = (values: unknown[]) => validateInteractionValues('relative_date', values);
  validate(['periods', -2, 'calendar_quarter', 0]);
  validate(['periods', 0, 'calendar_week_monday', 1]);
  validate(['periods', -1000, 'day', 1000]);
  validate(['last', 2, 'calendar_quarter', false]);
  validate(['this', 1, 'calendar_week', true]);
  for (const values of [
    ['periods', 1, 'calendar_month', 0], ['periods', 0, 'month', 1],
    ['periods', -1001, 'day', 0], ['periods', 0, 'day', 1001],
    ['periods', 0, 'calendar_year', true], ['periods', 0, 'day', 1.5], ['last', 1, 'day', 0],
  ]) {
    expect(() => validate(values)).toThrow('Invalid relative_date range');
  }
});
