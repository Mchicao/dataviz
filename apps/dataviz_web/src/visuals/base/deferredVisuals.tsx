import React from 'react';
import type { QueryResults } from '../../runtime/types';
import type { VisualProps } from './types';

function deferred<P extends VisualProps>(load: () => Promise<React.FC<P>>): React.FC<P> {
  const Visual = React.lazy(async () => ({ default: await load() }));
  return function DeferredVisual(props) {
    return (
      <React.Suspense fallback={<span aria-busy="true">{props.visual.title ?? props.visual.name}</span>}>
        <Visual {...props} />
      </React.Suspense>
    );
  };
}

export const CartesianVisual = deferred(async () => (await import('./CartesianVisual')).CartesianVisual);
export const CircularVisual = deferred(async () => (await import('./CircularVisual')).CircularVisual);
export const TableVisual = deferred(async () => (await import('./TableVisual')).TableVisual);
export const SlicerVisual = deferred(async () => (await import('./SlicerVisual')).SlicerVisual);
export const TextVisual = deferred(async () => (await import('./TextVisual')).TextVisual);
export const TreemapVisual = deferred(async () => (await import('./TreemapVisual')).TreemapVisual);
export const FunnelVisual = deferred(async () => (await import('./FunnelVisual')).FunnelVisual);
export const GaugeVisual = deferred(async () => (await import('./GaugeVisual')).GaugeVisual);
export const HeatmapVisual = deferred(async () => (await import('./HeatmapVisual')).HeatmapVisual);
export const HistogramVisual = deferred(async () => (await import('./HistogramVisual')).HistogramVisual);
export const BoxPlotVisual = deferred(async () => (await import('./BoxPlotVisual')).BoxPlotVisual);
export const ParetoVisual = deferred(async () => (await import('./ParetoVisual')).ParetoVisual);
export const ComboVisual = deferred(async () => (await import('./ComboVisual')).ComboVisual);
export const BulletVisual = deferred(async () => (await import('./BulletVisual')).BulletVisual);
export const PackedBubblesVisual = deferred(async () => (await import('./PackedBubblesVisual')).PackedBubblesVisual);
export const GanttVisual = deferred(async () => (await import('./GanttVisual')).GanttVisual);
const loadImages = () => import('./ImageVisual');
export const ImageVisual = deferred(async () => (await loadImages()).ImageVisual);
export const PagePictureLayer = React.lazy(async () => ({ default: (await loadImages()).PagePictureLayer }));

const LimitHint = React.lazy(async () => ({ default: (await import('./RowLimitHint')).RowLimitHint }));
export const RowLimitHint: React.FC<{ children: React.ReactNode; rows: number }> = (props) => (
  <React.Suspense fallback={props.children}><LimitHint {...props} /></React.Suspense>
);

export const AnalysisVisual = React.lazy(() => import('../advanced/AnalysisVisual'));

export const ExtendedVisual = deferred(async () => (await import('../extended/ExtendedVisual')).ExtendedVisual);
export const ArrangedVisual = deferred<VisualProps & { chart: React.FC<VisualProps> }>(async () => (await import('./ArrangedVisual')).ArrangedVisual);
export const UnavailableVisualData = deferred<VisualProps & { data?: QueryResults; diagnostics?: unknown }>(async () => (await import('../extended/UnavailableVisualData')).UnavailableVisualData);
export const MatrixVisual = deferred(async () => (await import('../advanced/MatrixVisual')).MatrixVisual);
export const MapVisualAdvanced = deferred(async () => (await import('../advanced/MapVisualAdvanced')).MapVisualAdvanced);
export const CustomVisual = deferred(async () => (await import('../custom/CustomVisual')).CustomVisual);
