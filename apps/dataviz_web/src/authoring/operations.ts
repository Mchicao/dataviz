import { validateModelReferences } from './semanticValidation';
import type {
  Entity,
  Expression,
  Filter,
  Metric,
  Operation,
  OpKind,
  Parameter,
  Relationship,
  RLSIntent,
  SemanticModel,
  TargetKind,
} from './types';

const VALID_OP_KINDS: readonly OpKind[] = ['add', 'update', 'remove'];
const VALID_TARGET_KINDS: readonly TargetKind[] = [
  'entity',
  'metric',
  'parameter',
  'filter',
  'relationship',
  'rls_intent',
];

function validateOperation(op: Operation): void {
  if (!VALID_OP_KINDS.includes(op.kind)) {
    throw new Error(`Invalid op kind: ${String(op.kind)}`);
  }
  if (!VALID_TARGET_KINDS.includes(op.target)) {
    throw new Error(`Invalid op target: ${String(op.target)}`);
  }
  if (!op.name || typeof op.name !== 'string') {
    throw new Error('op.name must be a non-empty string');
  }
  if (op.kind === 'remove') {
    if (op.payload !== undefined && op.payload !== null) {
      throw new Error('remove ops must not carry a payload');
    }
  } else {
    if (!op.payload || typeof op.payload !== 'object') {
      throw new Error(`${op.kind} ops require a payload object`);
    }
    const payloadName = (op.payload as { name?: string }).name;
    if (payloadName !== op.name) {
      throw new Error(
        `payload.name "${String(payloadName)}" must equal op.name "${op.name}"`,
      );
    }
  }
}


function makeOp(kind: OpKind, target: TargetKind, name: string, payload?: unknown): Operation {
  const op: Operation = payload === undefined
    ? { kind, name, target }
    : { kind, name, payload, target };
  validateOperation(op);
  return op;
}

export const addEntity = (entity: Entity): Operation => makeOp('add', 'entity', entity.name, entity);
export const updateEntity = (entity: Entity): Operation => makeOp('update', 'entity', entity.name, entity);
export const removeEntity = (name: string): Operation => makeOp('remove', 'entity', name);
export const addMetric = (metric: Metric): Operation => makeOp('add', 'metric', metric.name, metric);
export const updateMetric = (metric: Metric): Operation => makeOp('update', 'metric', metric.name, metric);
export const removeMetric = (name: string): Operation => makeOp('remove', 'metric', name);
export const addFilter = (filter: Filter): Operation => makeOp('add', 'filter', filter.name, filter);
export const updateFilter = (filter: Filter): Operation => makeOp('update', 'filter', filter.name, filter);
export const removeFilter = (name: string): Operation => makeOp('remove', 'filter', name);
export const removeParameter = (name: string): Operation => makeOp('remove', 'parameter', name);
export const removeRelationship = (name: string): Operation => makeOp('remove', 'relationship', name);
export const removeRLSIntent = (name: string): Operation => makeOp('remove', 'rls_intent', name);

function opaqueDaxBody(payload: unknown): string | null {
  if (!payload || typeof payload !== 'object') {return null;}
  const {expression} = (payload as { expression?: Expression });
  return expression?.kind === 'opaque'
    && expression.name === 'dax'
    && typeof expression.value === 'string'
    ? expression.value
    : null;
}

function guardOpaqueAuthoring(op: Operation, section: Map<string, unknown>): void {
  if (op.target !== 'metric' || op.kind === 'remove') {return;}
  const proposed = opaqueDaxBody(op.payload);
  if (proposed === null) {return;}
  if (op.kind === 'add') {throw new Error('authoring cannot introduce opaque DAX metrics');}
  if (opaqueDaxBody(section.get(op.name)) !== proposed) {
    throw new Error('authoring cannot introduce or modify opaque DAX bodies');
  }
}

export function materialize(model: SemanticModel, ops: Operation[]): SemanticModel {
  const working: Record<TargetKind, Map<string, unknown>> = {
    entity: indexUnique(model.entities, 'entity'),
    filter: indexUnique(model.filters, 'filter'),
    metric: indexUnique(model.metrics, 'metric'),
    parameter: indexUnique(model.parameters, 'parameter'),
    relationship: indexUnique(model.relationships, 'relationship'),
    rls_intent: indexUnique(model.rls_intents, 'rls_intent'),
  };

  for (const op of ops) {
    validateOperation(op);
    const section = working[op.target];
    if (op.kind === 'add') {
      if (section.has(op.name)) {
        throw new Error(`cannot add ${op.target} "${op.name}": already exists`);
      }
      guardOpaqueAuthoring(op, section);
      section.set(op.name, op.payload);
    } else if (op.kind === 'update') {
      if (!section.has(op.name)) {
        throw new Error(`cannot update ${op.target} "${op.name}": not found`);
      }
      guardOpaqueAuthoring(op, section);
      section.set(op.name, op.payload);
    } else if (op.kind === 'remove') {
      if (!section.has(op.name)) {
        throw new Error(`cannot remove ${op.target} "${op.name}": not found`);
      }
      section.delete(op.name);
    }
  }

  const entities = [...working.entity.values()] as Entity[];
  const metrics = [...working.metric.values()] as Metric[];
  const parameters = [...working.parameter.values()] as Parameter[];
  const filters = [...working.filter.values()] as Filter[];
  const relationships = [...working.relationship.values()] as Relationship[];
  const rls_intents = [...working.rls_intent.values()] as RLSIntent[];

  const result = {
    description: model.description,
    entities,
    filters,
    metrics,
    name: model.name,
    parameters,
    relationships,
    rls_intents,
    schema_version: model.schema_version,
  };
  validateModelReferences(result);
  return result;
}

function indexUnique<T extends { name: string }>(items: T[], target: TargetKind): Map<string, unknown> {
  const indexed = new Map<string, unknown>();
  for (const item of items) {
    if (indexed.has(item.name)) {throw new Error(`duplicate ${target} name "${item.name}"`);}
    indexed.set(item.name, item);
  }
  return indexed;
}
