import { removeRelationship } from '../operations';
import { validateCanonicalOperation } from '../types';
import type { Cardinality, CrossFilterDirection, Operation, Relationship } from '../types';
import { tr } from '../../uiText';


export const cardinalityLabels = (): Readonly<Record<Cardinality, string>> => ({
  many_to_many: tr('Varios a varios (*:*)', 'Many to many (*:*)'),
  many_to_one: tr('Varios a uno (*:1)', 'Many to one (*:1)'),
  one_to_many: tr('Uno a varios (1:*)', 'One to many (1:*)'),
  one_to_one: tr('Uno a uno (1:1)', 'One to one (1:1)'),
});

export const crossFilterLabels = (): Readonly<Record<CrossFilterDirection, string>> => ({
  both: tr('Ambas direcciones', 'Both directions'),
  single: tr('Única dirección', 'Single direction'),
});

export function upsertRelationshipOperation(
  kind: 'add' | 'update',
  relationship: Relationship,
): Operation {
  const op: Operation = { kind, name: relationship.name, payload: relationship, target: 'relationship' };
  validateCanonicalOperation(op);
  return op;
}

export { removeRelationship };
