import type { Expression, SemanticModel } from './types';

export function validateModelReferences({ entities, metrics, parameters, filters, relationships, rls_intents }: SemanticModel): void {
  const entitySet = new Set(entities.map((e) => e.name));
  const fieldsByEntity = new Map(entities.map((entity) => [
    entity.name,
    new Set(entity.fields.map((field) => field.name)),
  ]));
  const metricSet = new Set(metrics.map((metric) => metric.name));
  const parameterSet = new Set(parameters.map((parameter) => parameter.name));
  for (const rel of relationships) {
    if (!entitySet.has(rel.from_entity)) {
      throw new Error(`relationship "${rel.name}": unknown from_entity "${rel.from_entity}"`);
    }
    if (!entitySet.has(rel.to_entity)) {
      throw new Error(`relationship "${rel.name}": unknown to_entity "${rel.to_entity}"`);
    }
    assertRelationshipFields(rel.name, 'from', rel.from_entity, rel.from_fields, fieldsByEntity);
    assertRelationshipFields(rel.name, 'to', rel.to_entity, rel.to_fields, fieldsByEntity);
  }
  for (const entity of entities) {
    for (const field of entity.fields) {
      if (field.expression) {
        assertOpaqueScope(field.expression, `field "${entity.name}.${field.name}"`);
        validateExpression(field.expression, {
          fieldsByEntity,
          homeEntity: entity.name,
          metricSet,
          owner: `field "${entity.name}.${field.name}"`,
          parameterSet,
        });
      }
    }
  }
  for (const metric of metrics) {
    assertOpaqueScope(metric.expression, `metric "${metric.name}"`, true);
    validateExpression(metric.expression, {
      fieldsByEntity,
      homeEntity: metric.entity,
      metricSet,
      owner: `metric "${metric.name}"`,
      ownerMetric: metric.name,
      parameterSet,
    });
  }
  for (const parameter of parameters) {
    if (parameter.expression) {
      assertOpaqueScope(parameter.expression, `parameter "${parameter.name}"`);
      validateExpression(parameter.expression, {
        fieldsByEntity,
        metricSet,
        owner: `parameter "${parameter.name}"`,
        parameterSet,
      });
    }
  }
  for (const filter of filters) {
    assertOpaqueScope(filter.target, `filter "${filter.name}"`);
    validateExpression(filter.target, {
      fieldsByEntity,
      metricSet,
      owner: `filter "${filter.name}"`,
      parameterSet,
    });
  }
  for (const rls of rls_intents) {
    if (!entitySet.has(rls.entity)) {
      throw new Error(`rls_intent "${rls.name}": unknown entity "${rls.entity}"`);
    }
    assertOpaqueScope(rls.expression, `rls_intent "${rls.name}"`);
    validateExpression(rls.expression, {
      fieldsByEntity,
      homeEntity: rls.entity,
      metricSet,
      owner: `rls_intent "${rls.name}"`,
      parameterSet,
    });
  }
}

function countOpaque(expression: Expression): number {
  return (expression.kind === 'opaque' ? 1 : 0)
    + (expression.children ?? []).reduce((count, child) => count + countOpaque(child), 0);
}

function assertOpaqueScope(expression: Expression, owner: string, allowMetricRoot = false): void {
  const opaqueCount = countOpaque(expression);
  if (opaqueCount === 0) {return;}
  if (allowMetricRoot && expression.kind === 'opaque' && opaqueCount === 1) {return;}
  throw new Error(`${owner}: opaque DAX is only allowed as a whole metric expression`);
}

interface ExpressionContext {
  fieldsByEntity: Map<string, Set<string>>;
  homeEntity?: string;
  metricSet: Set<string>;
  parameterSet: Set<string>;
  owner: string;
  ownerMetric?: string;
}

function validateExpression(expression: Expression, context: ExpressionContext): void {
  if (expression.kind === 'field_ref') {
    assertFieldReference(expression, context);
  } else if (expression.kind === 'measure_ref') {
    if (!expression.name || !context.metricSet.has(expression.name)) {
      throw new Error(`${context.owner}: unknown measure_ref "${String(expression.name)}"`);
    }
    if (expression.name === context.ownerMetric) {
      throw new Error(`${context.owner}: direct self reference is not allowed`);
    }
  } else if (expression.kind === 'parameter_ref') {
    if (!expression.name || !context.parameterSet.has(expression.name)) {
      throw new Error(`${context.owner}: unknown parameter_ref "${String(expression.name)}"`);
    }
  }
  expression.children?.forEach((child) => validateExpression(child, context));
}

function assertFieldReference(expression: Expression, context: ExpressionContext): void {
  const {name} = expression;
  if (!name) {throw new Error(`${context.owner}: field_ref name is required`);}
  if (expression.entity) {
    const fields = context.fieldsByEntity.get(expression.entity);
    if (!fields) {throw new Error(`${context.owner}: unknown field_ref entity "${expression.entity}"`);}
    if (!fields.has(name)) {
      throw new Error(`${context.owner}: unknown field_ref "${expression.entity}.${name}"`);
    }
    return;
  }
  if (context.homeEntity && context.fieldsByEntity.get(context.homeEntity)?.has(name)) {return;}
  const matches = [...context.fieldsByEntity.values()].filter((fields) => fields.has(name));
  if (matches.length !== 1) {
    const reason = matches.length === 0 ? 'unknown' : 'ambiguous';
    throw new Error(`${context.owner}: ${reason} field_ref "${name}"`);
  }
}

function assertRelationshipFields(
  relationshipName: string,
  side: 'from' | 'to',
  entity: string,
  fields: string[],
  fieldsByEntity: Map<string, Set<string>>,
): void {
  const known = fieldsByEntity.get(entity);
  for (const field of fields) {
    if (!known?.has(field)) {
      throw new Error(`relationship "${relationshipName}": unknown ${side}_field "${entity}.${field}"`);
    }
  }
}
