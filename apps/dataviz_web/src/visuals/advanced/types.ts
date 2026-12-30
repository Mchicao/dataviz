import type { ActiveDrill, FilterCondition } from '../../interactions/types';
import type { AnalysisState } from './analysisState';

export interface MatrixCell {
  rowKey: string;
  colKey: string;
  value: number | string | null;
  formattedValue: string;
  numeric?: boolean;
}

export interface MatrixPivotResult {
  rowHeaders: string[];
  colHeaders: string[];
  cells: MatrixCell[][];
  rowTotals: Record<string, number>;
  colTotals: Record<string, number>;
  grandTotal: number;
}

export type MapCapabilityStatus =
  | 'ready'
  | 'placeholder_missing_coords'
  | 'placeholder_unconfigured_tiles';

type MapResolutionKind = 'coordinates' | 'country' | 'us_state' | 'unresolved';

export type MapUnresolvedReason =
  | 'unknown_region'
  | 'ambiguous'
  | 'unsupported_granularity'
  | 'invalid_coordinates';

export type MapLayerMode = 'polygons' | 'points' | 'heatmap';

export interface MapViewState {
  mode: MapLayerMode;
  zoom: number;
  centerLon: number;
  centerLat: number;
  clustering: boolean;
}

export interface MapDataPoint {
  approximate?: boolean;
  canonicalName?: string;
  colorName?: string;
  colorValue?: number;
  fieldRef?: string;
  latitude: number | null;
  longitude: number | null;
  locationName: string;
  regionId?: string;
  regionLevel?: 'country' | 'us_state';
  resolution?: MapResolutionKind;
  unresolvedDetail?: string;
  unresolvedReason?: MapUnresolvedReason;
  value?: number | string | boolean | null;
}

export interface UnresolvedMapRegion {
  detail: string;
  locationName: string;
  reason: MapUnresolvedReason;
  value?: number | string | boolean | null;
}

export interface MapCapabilityReport {
  status: MapCapabilityStatus;
  hasLatitudeLongitude: boolean;
  hasLocationName: boolean;
  hasTileServer: boolean;
  hasRegionPolygons: boolean;
  pointCount: number;
  validPointCount: number;
  resolvedPolygonCount: number;
  unresolvedRegions: UnresolvedMapRegion[];
  points: MapDataPoint[];
}

export type ParameterStateMap = Record<string, unknown>;

export type BookmarkVisibility = 'private' | 'shared' | 'version';

export interface BookmarkSnapshot {
  analysis?: Record<string, AnalysisState>;
  authored?: boolean;
  id: string;
  isOwner?: boolean;
  mapViews?: Record<string, MapViewState>;
  name: string;
  ownerPrincipalId?: string;
  remote?: boolean;
  sharedWith?: readonly string[];
  targetPageId: string;
  activeFilters: Record<string, FilterCondition>;
  activeSelections: Record<string, unknown>;
  parameterStates: ParameterStateMap;
  activeDrills?: Record<string, ActiveDrill>;
  slicerValues?: Record<string, string>;
  navigatorSelections?: Record<string, string>;
  navigatorMarkSelections?: Record<string, { fieldRef: string; value: string | number }>;
  scopeKey?: string;
  schemaVersion?: string;
  createdAt: string;
  updatedAt?: string;
  valuesWithheld?: boolean;
  visibility?: BookmarkVisibility;
  description?: string;
}

interface TooltipPosition {
  x: number;
  y: number;
}

export interface PageTooltipState {
  tooltipId: string;
  sourceVisualId: string;
  targetPageId: string;
  isVisible: boolean;
  position: TooltipPosition;
  dataContext?: Record<string, unknown>;
}
