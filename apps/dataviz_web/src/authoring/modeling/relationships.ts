import { removeRelationship } from '../operations';
import { validateCanonicalOperation } from '../types';
import type { Cardinality, CrossFilterDirection, Operation, Relationship } from '../types';


export const CARDINALITY_LABELS: Readonly<Record<Cardinality, string>> = {
  many_to_many: 'Varios a varios (*:*)',
  many_to_one: 'Varios a uno (*:1)',
  one_to_many: 'Uno a varios (1:*)',
  one_to_one: 'Uno a uno (1:1)',
};

export const CROSS_FILTER_LABELS: Readonly<Record<CrossFilterDirection, string>> = {
  both: 'Ambas direcciones',
  single: 'Única dirección',
};

export function upsertRelationshipOperation(
  kind: 'add' | 'update',
  relationship: Relationship,
): Operation {
  const op: Operation = { kind, name: relationship.name, payload: relationship, target: 'relationship' };
  validateCanonicalOperation(op);
  return op;
}

export { removeRelationship };
