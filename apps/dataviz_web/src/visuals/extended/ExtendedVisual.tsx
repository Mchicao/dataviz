import React from 'react';
import type { VisualProps } from '../base/types';
import { SankeyVisual, SunburstVisual } from './FlowVisuals';
import { CircleViewVisual, DensityVisual, PolygonVisual } from './PlotVisuals';
import { SubstituteVisual } from './SubstituteVisual';
import { MultiRowCardVisual, RadarVisual, ShapeVisual, WordCloudVisual } from './RadialAndTextVisuals';

const RENDERERS: Record<string, React.FC<VisualProps>> = {
  circle_view: CircleViewVisual,
  density: DensityVisual,
  multi_row_card: MultiRowCardVisual,
  polygon: PolygonVisual,
  radar: RadarVisual,
  sankey: SankeyVisual,
  shape: ShapeVisual,
  sunburst: SunburstVisual,
  word_cloud: WordCloudVisual,
};

export const ExtendedVisual: React.FC<VisualProps> = (props) => {
  const Renderer = RENDERERS[props.visual.kind] ?? SubstituteVisual;
  return <Renderer {...props} />;
};
