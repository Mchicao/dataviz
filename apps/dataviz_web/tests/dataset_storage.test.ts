import { afterEach, describe, expect, it } from 'vitest';

import { loadLocalDataset, saveLocalDataset, validateLocalDataset } from '../src/authoring/datasetStorage';
import { parseLocalCsv } from '../src/authoring/csv';

afterEach(() => window.localStorage.clear());

describe('local dataset storage', () => {
  it('roundtrips a defensive snapshot', () => {
    const dataset = parseLocalCsv('A,B\nx,1', 'data.csv');
    saveLocalDataset(window.localStorage, 'dataset', dataset);
    dataset.rows[0].B = 999;

    const loaded = loadLocalDataset(window.localStorage, 'dataset');
    expect(loaded?.rows[0].B).toBe(1);
    loaded!.rows[0].B = 500;
    expect(loadLocalDataset(window.localStorage, 'dataset')?.rows[0].B).toBe(1);
  });

  it('backs up corrupt content and fails safely when storage is blocked', () => {
    window.localStorage.setItem('broken', '{');
    expect(loadLocalDataset(window.localStorage, 'broken')).toBeNull();
    expect(window.localStorage.getItem('broken.corrupt')).toBe('{');

    const blocked = { getItem: () => { throw new DOMException('blocked'); } } as unknown as Storage;
    expect(loadLocalDataset(blocked, 'dataset')).toBeNull();
  });

  it('roundtrips datasets generated from hostile-length headers', () => {
    const longHeader = 'x'.repeat(200);
    const dataset = parseLocalCsv(`${longHeader},Total\n1,2`, 'ventas.csv');

    saveLocalDataset(window.localStorage, 'hostile', dataset);
    const loaded = loadLocalDataset(window.localStorage, 'hostile');

    expect(loaded?.columns[0].source_name).toBe(dataset.columns[0].source_name);
    expect(loaded?.rows).toEqual(dataset.rows);
  });

  it('rejects unexpected row keys and non-finite values', () => {
    const dataset = parseLocalCsv('A\n1', 'data.csv');
    const wrongKey = structuredClone(dataset) as unknown as { rows: Record<string, unknown>[] };
    wrongKey.rows[0] = { B: 1 };
    expect(() => validateLocalDataset(wrongKey)).toThrow(/columnas inesperadas/);

    const nonFinite = structuredClone(dataset);
    nonFinite.rows[0].A = Number.POSITIVE_INFINITY;
    expect(() => validateLocalDataset(nonFinite)).toThrow(/no escalar/);
  });
});
