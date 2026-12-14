import React, { useRef } from 'react';
import type { Metric, Operation, SemanticModel } from '../types';
import { CalculatedColumnForm } from './CalculatedColumnForm';
import type { CalculatedColumnDraft } from './CalculatedColumnForm';
import { MetricFormulaForm } from './MetricFormulaForm';
import type { MetricFormulaDraft } from './MetricFormulaForm';
import { RelationshipSection } from './RelationshipSection';
import type { RelationshipDraft } from './RelationshipSection';

export interface ModelPaneDraftState {
  metric?: MetricFormulaDraft;
  calculatedColumn?: CalculatedColumnDraft;
  relationship?: RelationshipDraft;
}

export interface ModelInspectorPaneProps {
  model: SemanticModel;
  onApplyOperations?: (ops: Operation[], message: string) => void;
  onAddMetric: (metric: Metric) => void;
  onRemoveMetric: (name: string) => void;
  draftRef?: React.MutableRefObject<ModelPaneDraftState>;
}

export const ModelInspectorPane: React.FC<ModelInspectorPaneProps> = ({
  model,
  onApplyOperations,
  onAddMetric,
  onRemoveMetric,
  draftRef,
}) => {
  const metricDraftRef = useRef<MetricFormulaDraft | undefined>(draftRef?.current.metric);
  const calculatedColumnDraftRef = useRef<CalculatedColumnDraft | undefined>(draftRef?.current.calculatedColumn);
  const relationshipDraftRef = useRef<RelationshipDraft | undefined>(draftRef?.current.relationship);

  React.useEffect(() => () => {
    if (draftRef) {
      draftRef.current = {
        calculatedColumn: calculatedColumnDraftRef.current,
        metric: metricDraftRef.current,
        relationship: relationshipDraftRef.current,
      };
    }
  }, [draftRef]);

  return (
    <>
      <MetricFormulaForm
        draftRef={metricDraftRef}
        model={model}
        onAddMetric={onAddMetric}
        onApplyOperations={onApplyOperations}
        onRemoveMetric={onRemoveMetric}
      />
      <CalculatedColumnForm
        draftRef={calculatedColumnDraftRef}
        model={model}
        onApplyOperations={onApplyOperations}
      />
      <RelationshipSection
        draftRef={relationshipDraftRef}
        model={model}
        onApplyOperations={onApplyOperations}
      />
    </>
  );
};

export default ModelInspectorPane;

