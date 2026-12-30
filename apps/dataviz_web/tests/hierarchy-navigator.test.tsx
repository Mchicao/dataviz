import React from 'react';
import { fireEvent, render, screen } from '@testing-library/react';
import { describe, expect, test, vi } from 'vitest';

import { HierarchyNavigatorVisual, buildFlatHierarchy, buildRecursiveHierarchy } from '../src/visuals/advanced/HierarchyNavigatorVisual';
import type { HierarchyNavigatorSpec } from '../src/visuals/advanced/navigatorContract';

const recursive: HierarchyNavigatorSpec = {
  data: { idField: 'EmployeeId', labelField: 'EmployeeName', parentField: 'ManagerId', pathFields: [] }, geometry: {}, kind: 'hierarchy', mode: 'recursive', navigationId: 'abc', pageId: 'Navigate', pathSeparator: '|', searchable: true, selectionParameters: { id: 'PId', label: 'PName', path: [] }, sourceSelection: { emitField: 'EmployeeId', listen: false }, sourceVisualId: 'Navigate::Source',
};

test('builds a recursive hierarchy from aligned worksheet columns', () => {
  const roots = buildRecursiveHierarchy(recursive, {
    'field:EmployeeId': [1, 2, 3],
    'field:EmployeeName': ['President', 'VP', 'Analyst'],
    'field:ManagerId': [null, 1, 2],
  });
  expect(roots).toHaveLength(1);
  expect(roots[0].label).toBe('President');
  expect(roots[0].children[0].children[0].path).toEqual(['President', 'VP', 'Analyst']);
});

test('names nodes from a label column without Latin letters', () => {
  const [root] = buildRecursiveHierarchy(recursive, {
    'field:EmployeeId': [1], 'field:ManagerId': [null], 'field:Mark': ['?'], 'field:Office': ['Москва'],
  }, { detail: 'field:Mark', label: 'field:Office' });
  expect(root.label).toBe('Москва');
});

test('uses the neutral detail role for flat hierarchy levels absent as columns', () => {
  const flat: HierarchyNavigatorSpec = {
    ...recursive,
    data: { ...recursive.data, pathFields: ['Category', 'Sub-Category', 'Manufacturer', 'Product Name'] },
    mode: 'flat',
  };
  const roots = buildFlatHierarchy(flat, {
    'field:HierarchyPath': ['Furniture|Chairs|Hon|Chair A', 'Furniture|Tables|Bretford|Table A'],
  }, { detail: 'field:HierarchyPath' });
  expect(roots[0].label).toBe('Furniture');
  expect(roots[0].children.map((node) => node.label)).toEqual(['Chairs', 'Tables']);
  expect(roots[0].children[0].children[0].label).toBe('Hon');
});


test('falls back to the worksheet label role when a calculated label is not materialized by its internal field name', () => {
  const withCalculatedLabel = {
    ...recursive,
    data: { ...recursive.data, labelField: 'CalculatedFullName' },
  };
  const roots = buildRecursiveHierarchy(withCalculatedLabel, {
    'field:DisplayLabel': ['President', 'VP'],
    'field:EmployeeId': [1, 2],
    'field:ManagerId': [null, 1],
    'field:TechnicalPath': ['1/1/', '2/1/2/'],
  }, { label: 'field:TechnicalPath', y_axis_3: 'field:DisplayLabel' });
  expect(roots[0].label).toBe('President');
  expect(roots[0].children[0].label).toBe('VP');
});

test('searches, expands and emits the selected recursive node', () => {
  const onSelect = vi.fn();
  render(<HierarchyNavigatorVisual
    navigator={recursive}
    onSelect={onSelect}
    results={{
      'field:EmployeeId': [1, 2, 3],
      'field:EmployeeName': ['President', 'VP', 'Analyst'],
      'field:ManagerId': [null, 1, 2],
    }}
    sourceRoles={{}}
  />);
  fireEvent.change(screen.getByRole('searchbox', { name: 'Buscar en la jerarquía' }), { target: { value: 'Analyst' } });
  fireEvent.click(screen.getByRole('button', { name: 'Analyst' }));
  expect(onSelect).toHaveBeenCalledWith({ id: '3', label: 'Analyst', path: ['President', 'VP', 'Analyst'] });
});
