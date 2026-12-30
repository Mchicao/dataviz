import React, { useContext, useEffect, useMemo, useRef, useState } from 'react';
import './map.css';
import { MapViewStateContext } from './mapViewState';
import type { InterpretedRole, InterpretedVisual, Row, Scalar } from '../../runtime/types';
import type { VisualProps } from '../base/types';
import type {
  MapCapabilityReport,
  MapCapabilityStatus,
  MapDataPoint,
  MapLayerMode,
  MapViewState,
  UnresolvedMapRegion,
} from './types';
import { displayTitle } from '../base/title';
import { formatAxis, roleLabel, selectAttrs, useChartMarks, visualSid } from '../base/chartPrimitives';
import { addition, sumNote } from '../base/RowTotals';
import { columnForRef, formatScalar, roleFormat } from '../base/data';
import { measureShade, pointColorRole } from '../base/measureColor';
import { memberColor } from '../base/visualLook';
import { isOpaqueHex } from '../base/surfaceContrast';
import { TableVisual } from '../base/TableVisual';
import {
  inferGeographicScope,
  loadGeographyAtlas,
  resolveGeographicLocation,
} from './geography';
import type { GeographicPolygonAtlas } from './geography';
import { tr } from '../../uiText';

export { MapViewStateContext } from './mapViewState';

export interface MapCapabilityOptions {
  tileServerConfigured?: boolean;
}

export interface MapCluster {
  readonly id: string;
  readonly latitude: number;
  readonly longitude: number;
  readonly points: readonly MapDataPoint[];
  readonly totalValue: number;
  readonly hasNumericValue: boolean;
  readonly bounds: readonly [number, number, number, number];
}

interface MapRegionAggregate {
  readonly regionId: string;
  readonly canonicalName: string;
  readonly locationNames: readonly string[];
  readonly primaryLocationName: string;
  readonly value: number | null;
  readonly colorName?: string;
  readonly colorValue: number | null;
  readonly count: number;
  readonly fieldRef?: string;
}

const MIN_ZOOM = 1;
const MAX_ZOOM = 16;
const DEFAULT_CLUSTER_THRESHOLD = 12;
const CELLS_ACROSS = 30;
const TOUCHING = 0.9;
const COLLAPSED_LOCATION_LIMIT = 4;
const CHOROPLETH_SCALE = ['#d2e7f7', '#94c5ea', '#4a98d4', '#1d6cb0', '#0b4478'] as const;

function clamp(value: number, min: number, max: number): number {
  return Math.min(max, Math.max(min, value));
}

function isLatitudeRole(name: string, role: InterpretedRole): boolean {
  const ref = role.ref.toLowerCase();
  return name.toLowerCase() === 'latitude' || /(^|[.:_])lat(itude)?($|[.:_])/.test(ref);
}

function isLongitudeRole(name: string, role: InterpretedRole): boolean {
  const ref = role.ref.toLowerCase();
  return name.toLowerCase() === 'longitude' || /(^|[.:_])(lng|lon|longitude)($|[.:_])/.test(ref);
}

function locationRoleScore([name, role]: [string, InterpretedRole]): number {
  const key = name.toLowerCase();
  const ref = role.ref.toLowerCase();
  if (ref.startsWith('measure:') || key.startsWith('tooltip')) {return 0;}
  if (key === 'location' || ref.endsWith('.location')) {return 100;}
  if (ref.includes('state') || ref.includes('province') || ref.includes('estado')) {return 90;}
  if (ref.includes('city') || ref.includes('ciudad')) {return 85;}
  if (key === 'label') {return 75;}
  if (key === 'detail') {return 65;}
  if (ref.includes('country') || ref.includes('region') || ref.includes('pais')) {return 55;}
  if (['category', 'x_axis'].includes(key)) {return 40;}
  return 0;
}

function mapValueRole(visual: InterpretedVisual): InterpretedRole | undefined {
  const { size, value, color, y_axis: yAxis } = visual.roles;
  return size ?? value ?? color ?? (yAxis?.ref.startsWith('measure:') ? yAxis : undefined);
}

function mapColorRole(visual: InterpretedVisual): InterpretedRole | undefined {
  const { color } = visual.roles;
  const shaded = pointColorRole(visual);
  if (shaded) {return shaded;}
  return color?.ref.startsWith('measure:') && color !== mapValueRole(visual) ? color : undefined;
}

function numericCoordinate(value: Scalar): { present: boolean; value: number | null } {
  if (value === null || value === undefined || value === '') {return { present: false, value: null };}
  if (typeof value === 'number') {
    return { present: true, value: Number.isFinite(value) ? value : null };
  }
  if (typeof value === 'string' && value.trim()) {
    const parsed = Number(value);
    return { present: true, value: Number.isFinite(parsed) ? parsed : null };
  }
  return { present: true, value: null };
}

function resolvePoint(
  locationName: string,
  rawLat: Scalar,
  rawLon: Scalar,
  field: string | undefined,
  inferredScope: 'country' | 'us_state' | null,
  value: Scalar,
): MapDataPoint {
  const lat = numericCoordinate(rawLat);
  const lon = numericCoordinate(rawLon);
  const coordsProvided = lat.present || lon.present;

  if (coordsProvided) {
    if (
      lat.value === null
      || lon.value === null
      || Math.abs(lat.value) > 90
      || Math.abs(lon.value) > 180
    ) {
      return {
        fieldRef: field,
        latitude: null,
        longitude: null,
        locationName,
        resolution: 'unresolved',
        unresolvedDetail: tr(`Coordenadas fuera de rango (${String(rawLat)}, ${String(rawLon)}).`, `Coordinates out of range (${String(rawLat)}, ${String(rawLon)}).`),
        unresolvedReason: 'invalid_coordinates',
        value,
      };
    }
    const geo = locationName ? resolveGeographicLocation(locationName, { field, inferredScope }) : null;
    return {
      approximate: false,
      canonicalName: geo?.resolved ? geo.canonicalName : locationName,
      fieldRef: field,
      latitude: lat.value,
      longitude: lon.value,
      locationName,
      ...(geo?.resolved ? { regionId: geo.regionId, regionLevel: geo.regionLevel } : {}),
      resolution: 'coordinates',
      value,
    };
  }

  const geo = resolveGeographicLocation(locationName, { field, inferredScope });
  if (geo.resolved) {
    return {
      approximate: true,
      canonicalName: geo.canonicalName,
      fieldRef: field,
      latitude: geo.latitude,
      longitude: geo.longitude,
      locationName,
      regionId: geo.regionId,
      regionLevel: geo.regionLevel,
      resolution: geo.regionLevel,
      value,
    };
  }

  return {
    fieldRef: field,
    latitude: null,
    longitude: null,
    locationName,
    resolution: 'unresolved',
    unresolvedDetail: geo.detail,
    unresolvedReason: geo.reason,
    value,
  };
}

function pointsFromRows(rows: Row[]): MapDataPoint[] {
  const names = rows.map((row) => String(
    row.location ?? row.city ?? row.state ?? row.province ?? row.country ?? row.name ?? '',
  ));
  const sampleField = rows.length > 0
    ? Object.keys(rows[0]).find((key) => ['location', 'city', 'state', 'province', 'country', 'name'].includes(key))
    : undefined;
  const inferredScope = inferGeographicScope(names, sampleField);
  return rows.map((row, index) => {
    const locationName = names[index] || tr(`Ubicación ${index + 1}`, `Location ${index + 1}`);
    const matchedKey = Object.keys(row).find((key) => String(row[key] ?? '') === locationName) ?? sampleField;
    return resolvePoint(
      locationName,
      row.latitude ?? row.lat ?? row.lat_val ?? null,
      row.longitude ?? row.lng ?? row.lon ?? row.lng_val ?? null,
      matchedKey,
      inferredScope,
      (row.value as Scalar) ?? null,
    );
  });
}

function pointsFromColumns(
  latitudeRole: InterpretedRole | undefined,
  longitudeRole: InterpretedRole | undefined,
  locationRole: InterpretedRole | undefined,
  valueRole: InterpretedRole | undefined,
  colorRole: InterpretedRole | undefined,
  blankShade: number | null,
): MapDataPoint[] {
  const colors = colorRole ? columnForRef(colorRole.ref, colorRole.data) : [];
  const latitudes = latitudeRole ? columnForRef(latitudeRole.ref, latitudeRole.data) : [];
  const longitudes = longitudeRole ? columnForRef(longitudeRole.ref, longitudeRole.data) : [];
  const locations = locationRole ? columnForRef(locationRole.ref, locationRole.data) : [];
  const values = valueRole ? columnForRef(valueRole.ref, valueRole.data) : [];
  const count = Math.max(latitudes.length, longitudes.length, locations.length, values.length);
  const locationStrings = Array.from({ length: count }, (_, index) => String(locations[index] ?? ''));
  const inferredScope = inferGeographicScope(locationStrings, locationRole?.ref);
  return Array.from({ length: count }, (_, index) => {
    const locationName = locationStrings[index] || tr(`Ubicación ${index + 1}`, `Location ${index + 1}`);
    const point = resolvePoint(
      locationName,
      latitudes[index] ?? null,
      longitudes[index] ?? null,
      locationStrings[index] ? locationRole?.ref : undefined,
      inferredScope,
      values[index] ?? null,
    );
    const color = colors[index] ?? blankShade;
    return typeof color === 'number' && Number.isFinite(color) ? { ...point, colorValue: color } : { ...point, ...(typeof color === 'string' && { colorName: color }) };
  });
}

export function detectMapCapability(
  visual: InterpretedVisual,
  options: MapCapabilityOptions = {},
): MapCapabilityReport {
  const tileServerConfigured = options.tileServerConfigured ?? true;

  const entries = Object.entries(visual.roles);
  const latitudeRole = entries.find(([name, role]) => name === 'row' || isLatitudeRole(name, role));
  const longitudeRole = entries.find(([name, role]) => name === 'column' || isLongitudeRole(name, role));
  const locationRole = entries.filter((entry) => entry !== latitudeRole && entry !== longitudeRole)
    .sort((left, right) => locationRoleScore(right) - locationRoleScore(left))
    .find((entry) => locationRoleScore(entry) > 0);
  const valueRole = mapValueRole(visual);
  const rowRole = entries.find(([, role]) => Array.isArray(role.data)
    && role.data.some((value) => typeof value === 'object' && value !== null && !Array.isArray(value)));

  const points = rowRole
    ? pointsFromRows(rowRole[1].data as Row[])
    : pointsFromColumns(latitudeRole?.[1], longitudeRole?.[1], locationRole?.[1], valueRole, mapColorRole(visual) ?? (visual.look && visual.roles.color), pointColorRole(visual) && visual.look?.color_scale?.null_as_zero ? 0 : null);
  const validCoordCount = points.filter((point) => point.latitude !== null && point.longitude !== null).length;
  const resolvedPolygonCount = points.filter((point) => Boolean(point.regionId)).length;
  const unresolvedRegions: UnresolvedMapRegion[] = points
    .filter((point) => point.latitude === null || point.longitude === null)
    .map((point) => ({
      detail: point.unresolvedDetail ?? tr(`Sin coordenadas para ${point.locationName}.`, `No coordinates for ${point.locationName}.`),
      locationName: point.locationName,
      reason: point.unresolvedReason ?? 'unknown_region',
      value: point.value,
    }));

  const hasCoords = validCoordCount > 0;
  const hasLoc = Boolean(locationRole || points.length > 0);

  let status: MapCapabilityStatus = 'ready';

  if (!tileServerConfigured) {
    status = 'placeholder_unconfigured_tiles';
  } else if (!hasCoords) {
    status = 'placeholder_missing_coords';
  }

  return {
    hasLatitudeLongitude: hasCoords,
    hasLocationName: hasLoc,
    hasRegionPolygons: resolvedPolygonCount > 0,
    hasTileServer: tileServerConfigured,
    pointCount: points.length,
    points,
    resolvedPolygonCount,
    status,
    unresolvedRegions,
    validPointCount: validCoordCount,
  };
}

export function clusterMapPoints(
  points: readonly MapDataPoint[],
  cellDegrees: number,
): MapCluster[] {
  const valid = points.filter((point) => point.latitude !== null && point.longitude !== null);
  const size = Math.max(1e-6, cellDegrees);
  const buckets = new Map<string, MapDataPoint[]>();

  for (const point of valid) {
    const lon = Number(point.longitude);
    const lat = Number(point.latitude);
    const gx = Math.floor((lon + 180) / size);
    const gy = Math.floor((lat + 90) / size);
    const key = `${gx}:${gy}`;
    const list = buckets.get(key) ?? [];
    list.push(point);
    buckets.set(key, list);
  }

  const joined: { id: string; lat: number; lon: number; members: MapDataPoint[] }[] = [];
  for (const [id, members] of [...buckets].sort(([, left], [, right]) => right.length - left.length)) {
    const lon = members.reduce((sum, point) => sum + Number(point.longitude), 0) / members.length;
    const lat = members.reduce((sum, point) => sum + Number(point.latitude), 0) / members.length;
    const touching = joined.find((other) => Math.hypot(other.lon - lon, other.lat - lat) < size * TOUCHING);
    if (touching) {touching.members.push(...members);} else {joined.push({ id, lat, lon, members });}
  }

  const clusters: MapCluster[] = [];
  for (const { id, members } of joined) {
    let sumLat = 0;
    let sumLon = 0;
    let totalValue = 0;
    let hasNumericValue = false;
    let west = 180;
    let east = -180;
    let south = 90;
    let north = -90;
    for (const member of members) {
      const lat = Number(member.latitude);
      const lon = Number(member.longitude);
      sumLat += lat;
      sumLon += lon;
      west = Math.min(west, lon);
      east = Math.max(east, lon);
      south = Math.min(south, lat);
      north = Math.max(north, lat);
      if (typeof member.value === 'number' && Number.isFinite(member.value)) {
        totalValue += member.value;
        hasNumericValue = true;
      }
    }
    clusters.push({
      bounds: [west, south, east, north],
      hasNumericValue,
      id,
      latitude: sumLat / members.length,
      longitude: sumLon / members.length,
      points: members,
      totalValue,
    });
  }
  return clusters;
}

function aggregateRegions(points: readonly MapDataPoint[], adds: boolean): MapRegionAggregate[] {
  const byRegion = new Map<string, {
    canonicalName: string;
    colorName?: string;
    colorTotal: number | null;
    count: number;
    fieldRef?: string;
    hasNumeric: boolean;
    locationNames: Set<string>;
    primaryLocationName: string;
    total: number;
  }>();

  for (const point of points) {
    if (!point.regionId) {continue;}
    const existing = byRegion.get(point.regionId);
    const numeric = typeof point.value === 'number' && Number.isFinite(point.value) ? point.value : null;
    if (existing) {
      existing.count += 1;
      existing.locationNames.add(point.locationName);
      if (point.colorValue !== undefined) {existing.colorTotal = (existing.colorTotal ?? 0) + point.colorValue;}
      if (numeric !== null) {
        existing.hasNumeric = true;
        existing.total += numeric;
      }
    } else {
      byRegion.set(point.regionId, {
        canonicalName: point.canonicalName ?? point.locationName,
        colorName: point.colorName,
        colorTotal: point.colorValue ?? null,
        count: 1,
        fieldRef: point.fieldRef,
        hasNumeric: numeric !== null,
        locationNames: new Set([point.locationName]),
        primaryLocationName: point.locationName,
        total: numeric ?? 0,
      });
    }
  }

  return [...byRegion.entries()].map(([regionId, agg]) => ({
    canonicalName: agg.canonicalName,
    colorName: agg.colorName,
    colorValue: agg.colorTotal,
    count: agg.count,
    fieldRef: agg.fieldRef,
    locationNames: [...agg.locationNames],
    primaryLocationName: agg.primaryLocationName,
    regionId,
    value: agg.hasNumeric && (adds || agg.count === 1) ? agg.total : null,
  }));
}

function colorForRatio(ratio: number): string {
  const clamped = clamp(ratio, 0, 1);
  const index = Math.min(CHOROPLETH_SCALE.length - 1, Math.floor(clamped * CHOROPLETH_SCALE.length));
  return CHOROPLETH_SCALE[index];
}

const OUTLYING_STATES: ReadonlySet<string> = new Set(['US-AK', 'US-HI']);
const isOutlying = (point: MapDataPoint): boolean => OUTLYING_STATES.has(point.regionId ?? '');

function isUnitedStates(points: readonly MapDataPoint[]): boolean {
  const located = points.filter((point) => point.latitude !== null);
  return located.length > 0 && located.every((point) => point.regionLevel === 'us_state');
}

function outlyingStates(points: readonly MapDataPoint[], atlas: GeographicPolygonAtlas | null): string[] {
  if (!atlas || !isUnitedStates(points) || !points.some((point) => point.regionId && !isOutlying(point))) {return [];}
  return [...new Set(points.filter(isOutlying).map((point) => point.regionId ?? ''))].filter((id) => atlas.regions[id]).sort();
}

function dataExtent(
  points: readonly MapDataPoint[],
  atlas: GeographicPolygonAtlas | null,
  mode: MapLayerMode,
): { centerLat: number; centerLon: number; spanLon: number; spanLat: number } {
  let west = 180;
  let east = -180;
  let south = 90;
  let north = -90;
  let found = false;

  if (mode === 'polygons' && atlas) {
    for (const point of points) {
      if (!point.regionId) {continue;}
      const poly = atlas.regions[point.regionId];
      if (!poly) {continue;}
      west = Math.min(west, poly.b[0]);
      south = Math.min(south, poly.b[1]);
      east = Math.max(east, poly.b[2]);
      north = Math.max(north, poly.b[3]);
      found = true;
    }
  }

  for (const point of points) {
    if (point.latitude === null || point.longitude === null) {continue;}
    west = Math.min(west, point.longitude);
    east = Math.max(east, point.longitude);
    south = Math.min(south, point.latitude);
    north = Math.max(north, point.latitude);
    found = true;
  }

  if (!found) {
    return { centerLat: 15, centerLon: 0, spanLat: 150, spanLon: 320 };
  }
  const [marginLon, marginLat] = mode === 'polygons' && isUnitedStates(points) ? [1.02, 1.04] : [1.18, 1.24];
  const scattered = east > west || north > south;
  const spanLon = Math.max(scattered ? 0.05 : 12, (east - west) * marginLon);
  const spanLat = Math.max(scattered ? 0.03 : 8, (north - south) * marginLat);
  return {
    centerLat: (south + north) / 2,
    centerLon: (west + east) / 2,
    spanLat,
    spanLon,
  };
}

function defaultModeFor(visual: InterpretedVisual, report: MapCapabilityReport): MapLayerMode {
  const hint = `${visual.title} ${visual.name}`.toLowerCase();
  if (visual.map_style === 'density' || hint.includes('heat') || hint.includes('calor') || hint.includes('density')) {
    return 'heatmap';
  }
  if (report.hasRegionPolygons && report.points.every((point) => point.approximate !== false || Boolean(point.regionId))) {
    return 'polygons';
  }
  return 'points';
}

function unresolvedReasonLabel(reason: UnresolvedMapRegion['reason']): string {
  switch (reason) {
    case 'ambiguous': {return tr('Ambigua', 'Ambiguous');}
    case 'unsupported_granularity': {return tr('Sin coordenadas (ciudad/CP)', 'No coordinates (city/postal code)');}
    case 'invalid_coordinates': {return tr('Coordenadas inválidas', 'Invalid coordinates');}
    default: {return tr('No reconocida', 'Not recognized');}
  }
}

export interface MapVisualAdvancedProps extends VisualProps {
  tileServerConfigured?: boolean;
  initialAtlas?: GeographicPolygonAtlas | null;
  loadAtlas?: () => Promise<GeographicPolygonAtlas | null>;
  viewState?: Partial<MapViewState>;
  onViewStateChange?: (state: MapViewState) => void;
}

export const MapVisualAdvanced: React.FC<MapVisualAdvancedProps> = ({
  visual,
  tileServerConfigured = true,
  initialAtlas,
  loadAtlas,
  onDataSelect,
  selectedFieldRef,
  selectedValue,
  viewState,
  onViewStateChange,
}) => {
  const mapViewContext = useContext(MapViewStateContext);
  const effectiveViewState = viewState ?? mapViewContext?.views[visual.name];
  const notifyViewState = onViewStateChange
    ?? (mapViewContext ? (next: MapViewState) => mapViewContext.onChange(visual.name, next) : undefined);
  const report = useMemo(
    () => detectMapCapability(visual, { tileServerConfigured }),
    [visual, tileServerConfigured],
  );
  const title = displayTitle(visual.title, visual.name);
  const [atlas, setAtlas] = useState<GeographicPolygonAtlas | null>(initialAtlas ?? null);
  const [showTable, setShowTable] = useState(false);
  const [showUnresolved, setShowUnresolved] = useState(false);
  const [missingOutline, setMissingOutline] = useState(false);
  const [mode, setMode] = useState<MapLayerMode>(() => effectiveViewState?.mode ?? defaultModeFor(visual, report));
  const [mapStyle, setMapStyle] = useState(visual.map_style);
  if (mapStyle !== visual.map_style) {
    setMapStyle(visual.map_style);
    setMode(defaultModeFor(visual, report));
  }
  const [clustering, setClustering] = useState<boolean>(
    () => effectiveViewState?.clustering ?? report.validPointCount >= DEFAULT_CLUSTER_THRESHOLD,
  );
  const [zoom, setZoom] = useState<number>(() => clamp(effectiveViewState?.zoom ?? 1, MIN_ZOOM, MAX_ZOOM));
  const [panOffset, setPanOffset] = useState<{ lon: number; lat: number }>({
    lat: effectiveViewState?.centerLat ?? 0,
    lon: effectiveViewState?.centerLon ?? 0,
  });
  const [hasCustomCenter, setHasCustomCenter] = useState<boolean>(
    () => effectiveViewState?.centerLat !== undefined && effectiveViewState?.centerLon !== undefined,
  );
  const dragRef = useRef<{ x: number; y: number; lon: number; lat: number } | null>(null);
  const svgRef = useRef<SVGSVGElement | null>(null);

  useEffect(() => {
    if (initialAtlas !== undefined) {
      setAtlas(initialAtlas);
      return;
    }
    let active = true;
    void loadGeographyAtlas(loadAtlas).then((loaded) => {
      if (active && loaded) {setAtlas(loaded);}
    });
    return () => {active = false;};
  }, [initialAtlas, loadAtlas]);

  useEffect(() => {
    if (!effectiveViewState) {return;}
    if (effectiveViewState.mode) {setMode(effectiveViewState.mode);}
    if (effectiveViewState.zoom !== undefined) {setZoom(clamp(effectiveViewState.zoom, MIN_ZOOM, MAX_ZOOM));}
    if (effectiveViewState.clustering !== undefined) {setClustering(effectiveViewState.clustering);}
    if (effectiveViewState.centerLat !== undefined && effectiveViewState.centerLon !== undefined) {
      setPanOffset({ lat: effectiveViewState.centerLat, lon: effectiveViewState.centerLon });
      setHasCustomCenter(true);
    }
  }, [effectiveViewState]);

  const effectiveMode: MapLayerMode = mode === 'polygons' && !report.hasRegionPolygons ? 'points' : mode;
  const insets = useMemo(() => outlyingStates(report.points, atlas), [report.points, atlas]);
  const extent = useMemo(
    () => dataExtent(insets.length > 0 ? report.points.filter((point) => !isOutlying(point)) : report.points, atlas, effectiveMode),
    [report.points, atlas, effectiveMode, insets],
  );
  const centerLon = hasCustomCenter ? panOffset.lon : extent.centerLon;
  const centerLat = hasCustomCenter ? panOffset.lat : extent.centerLat;
  const baseScale = Math.max(extent.spanLon / 320, extent.spanLat / 150);
  const scale = baseScale / zoom;
  const viewWidth = 360 * scale;
  const viewHeight = 180 * scale;
  const viewBox = `${centerLon - viewWidth / 2} ${-centerLat - viewHeight / 2} ${viewWidth} ${viewHeight}`;

  const emitView = (next: Partial<MapViewState>) => {
    notifyViewState?.({
      centerLat: next.centerLat ?? centerLat,
      centerLon: next.centerLon ?? centerLon,
      clustering: next.clustering ?? clustering,
      mode: next.mode ?? effectiveMode,
      zoom: next.zoom ?? zoom,
    });
  };

  const applyZoom = (nextZoom: number, nextCenter?: { lon: number; lat: number }) => {
    const clampedZoom = clamp(Number(nextZoom.toFixed(2)), MIN_ZOOM, MAX_ZOOM);
    setZoom(clampedZoom);
    if (nextCenter) {
      const clampedLon = clamp(nextCenter.lon, -180, 180);
      const clampedLat = clamp(nextCenter.lat, -85, 85);
      setPanOffset({ lat: clampedLat, lon: clampedLon });
      setHasCustomCenter(true);
      emitView({ centerLat: clampedLat, centerLon: clampedLon, zoom: clampedZoom });
    } else {
      emitView({ zoom: clampedZoom });
    }
  };

  const resetView = () => {
    setZoom(1);
    setHasCustomCenter(false);
    setPanOffset({ lat: extent.centerLat, lon: extent.centerLon });
    emitView({ centerLat: extent.centerLat, centerLon: extent.centerLon, zoom: 1 });
  };

  const changeMode = (nextMode: MapLayerMode) => {
    setMode(nextMode);
    emitView({ mode: nextMode });
  };

  const toggleClustering = () => {
    const next = !clustering;
    setClustering(next);
    emitView({ clustering: next });
  };

  const canPlot = report.status === 'ready';
  const hasColumns = Object.values(visual.roles).some((role) => (
    Array.isArray(role.data) && role.data.some((value) => value !== null && typeof value !== 'object')
  ));
  const table = hasColumns && (showTable || !canPlot);

  const valueRef = mapValueRole(visual)?.ref;
  const adding = valueRef?.startsWith('measure:') ? addition(visual, valueRef) : 'yes';
  const regionAggregates = useMemo(() => aggregateRegions(report.points, adding !== 'no'), [adding, report.points]);
  const regionStats = useMemo(() => {
    const numeric = regionAggregates
      .map((agg) => agg.value)
      .filter((value): value is number => value !== null);
    if (numeric.length === 0) {return { max: 0, min: 0 };}
    return {
      max: numeric.reduce((acc, value) => Math.max(acc, value), numeric[0]),
      min: numeric.reduce((acc, value) => Math.min(acc, value), numeric[0]),
    };
  }, [regionAggregates]);

  const validPoints = useMemo(
    () => report.points.filter((point) => point.latitude !== null && point.longitude !== null),
    [report.points],
  );
  const maxPointValue = useMemo(() => {
    let max = 0;
    for (const point of validPoints) {
      if (typeof point.value === 'number' && Number.isFinite(point.value)) {
        max = Math.max(max, Math.abs(point.value));
      }
    }
    return max;
  }, [validPoints]);

  const clusters = useMemo(() => {
    if (effectiveMode !== 'points' || !clustering) {return [];}
    return clusterMapPoints(insets.length > 0 ? validPoints.filter((point) => !isOutlying(point)) : validPoints, viewWidth / CELLS_ACROSS);
  }, [effectiveMode, clustering, insets, validPoints, viewWidth]);

  const valueFormat = roleFormat(visual, valueRef) ?? undefined;
  const { look } = visual;
  const colorRef = (mapColorRole(visual) ?? (look?.color_scale && visual.roles.color))?.ref;
  const colorFormat = visual.role_formats?.[colorRef ?? ''];
  const regionColor = useMemo(() => {
    if (!colorRef || (addition(visual, colorRef) === 'no' && regionAggregates.some((agg) => agg.count > 1))) {return null;}
    const values = regionAggregates.flatMap((agg) => (agg.colorValue === null ? [] : [agg.colorValue]));
    const min = Math.min(...values);
    const max = Math.max(...values);
    return values.length > 1 && max > min ? { max, min, ref: colorRef, ...measureShade(min, max, look?.color_scale) } : null;
  }, [colorRef, regionAggregates, visual]);
  const markColor = isOpaqueHex(look?.color) ? look.color : undefined;
  const pointShade = useMemo(() => {
    const values = look?.color_scale ? validPoints.flatMap((point) => point.colorValue ?? []) : [];
    return values.length > 0 ? measureShade(Math.min(...values), Math.max(...values), look?.color_scale).shade : undefined;
  }, [look, validPoints]);
  const regionLegend = regionColor
    ? {
        bar: { background: `linear-gradient(90deg, ${[0, 0.25, 0.5, 0.75, 1].map((step) => regionColor.shade(regionColor.min + (regionColor.max - regionColor.min) * step)).join(', ')})` },
        max: formatAxis(regionColor.max, regionColor.ref, colorFormat),
        min: `${roleLabel(visual, regionColor.ref)}: ${formatAxis(regionColor.min, regionColor.ref, colorFormat)}`,
      }
    : {
        bar: undefined,
        max: formatScalar(regionStats.max, valueRef, valueFormat),
        min: formatScalar(regionStats.min, valueRef, valueFormat),
      };

  const polygonEntries = useMemo(() => {
    if (!atlas) {return { base: [] as { id: string; d: string }[], matched: [] as { agg: MapRegionAggregate; d: string }[] };}
    const matchedIds = new Set(regionAggregates.map((agg) => agg.regionId));
    const hasUsState = regionAggregates.some((agg) => atlas.regions[agg.regionId]?.l === 'us_state');
    const baseLevel = hasUsState ? 'us_state' : 'country';
    const base: { id: string; d: string }[] = [];
    for (const [id, region] of Object.entries(atlas.regions)) {
      if (region.l === baseLevel && !matchedIds.has(id)) {
        base.push({ d: region.d, id });
      }
    }
    const matched = regionAggregates.flatMap((agg) => {
      const poly = atlas.regions[agg.regionId];
      return poly ? [{ agg, d: poly.d }] : [];
    });
    return { base, matched };
  }, [atlas, regionAggregates]);

  const mapViewRef = useRef<HTMLDivElement | null>(null);
  const sid = visualSid(visual.name);
  useChartMarks(mapViewRef, { hintId: `${sid}-hint`, label: title });

  const mapButtonProps = (activate: () => void, label: string, key: string, pressed?: boolean) => ({
    'data-map-interactive': 'true',
    ...selectAttrs(activate, label, { key, pressed, rawLabel: true, selected: pressed }),
  });

  const selectionProps = (fieldRef: string | undefined, value: string, label: string, key: string, pressed: boolean) => {
    if (!onDataSelect || !fieldRef?.startsWith('field:')) {return {};}
    return mapButtonProps(() => onDataSelect(visual, fieldRef, value), label, key, pressed);
  };

  const pointLabel = (point: MapDataPoint) => {
    const coords = `${point.latitude}, ${point.longitude}`;
    const value = point.value === null || point.value === undefined
      ? '' : ` · ${formatScalar(point.value, valueRef, valueFormat)}`;
    return `${point.locationName}: ${coords}${value}`;
  };
  const isPointSelected = (point: MapDataPoint) => selectedFieldRef === point.fieldRef
    && selectedValue === point.locationName;

  const handleZoomToCluster = (cluster: MapCluster) => {
    const [west, south, east, north] = cluster.bounds;
    const span = Math.max(east - west, north - south, extent.spanLon / 100);
    const targetZoom = clamp(Math.max(zoom * 2, (extent.spanLon / span) * 0.6), MIN_ZOOM, MAX_ZOOM);
    applyZoom(targetZoom, { lat: cluster.latitude, lon: cluster.longitude });
  };

  if (!canPlot && !table) {
    const placeholderLocations = report.unresolvedRegions.slice(0, COLLAPSED_LOCATION_LIMIT)
      .map((region) => `${region.locationName} (${unresolvedReasonLabel(region.reason)})`)
      .concat(
        report.unresolvedRegions.length > COLLAPSED_LOCATION_LIMIT
          ? [tr(`+${report.unresolvedRegions.length - COLLAPSED_LOCATION_LIMIT} más`, `+${report.unresolvedRegions.length - COLLAPSED_LOCATION_LIMIT} more`)]
          : [],
      )
      .join(' · ');
    return (
      <div
        className="dataviz-map-placeholder"
        role="note"
        aria-label={tr(`${title}: mapa no disponible`, `${title} - Map Placeholder`)}
      >
        <div className="dataviz-map-placeholder-header">
          <h4 title={title}>{title}</h4>
          <span className="dataviz-map-status-badge">
            {report.status === 'placeholder_missing_coords'
              ? report.pointCount === 0 ? tr('Sin datos', 'No data') : tr(`Mapa: ${report.pointCount} ubicaciones sin coordenadas`, `Map: ${report.pointCount} locations without coordinates`)
              : tr('Mapa: servicio sin conexión', 'Map: service offline')}
          </span>
        </div>
        {report.unresolvedRegions.length > 0 && (
          <div className="dataviz-map-placeholder-locations" title={placeholderLocations}>
            {placeholderLocations}
          </div>
        )}
      </div>
    );
  }

  const handlePointerDown = (event: React.PointerEvent<SVGSVGElement>) => {
    if (event.button !== 0 || (event.target as Element).closest('[data-map-interactive="true"]')) {return;}
    event.currentTarget.setPointerCapture?.(event.pointerId);
    dragRef.current = { lat: centerLat, lon: centerLon, x: event.clientX, y: event.clientY };
  };

  const handlePointerMove = (event: React.PointerEvent<SVGSVGElement>) => {
    const drag = dragRef.current;
    const svg = svgRef.current;
    if (!drag || !svg) {return;}
    const rect = svg.getBoundingClientRect();
    if (rect.width <= 0 || rect.height <= 0) {return;}
    const dx = (event.clientX - drag.x) * (viewWidth / rect.width);
    const dy = (event.clientY - drag.y) * (viewHeight / rect.height);
    const nextLon = clamp(drag.lon - dx, -180, 180);
    const nextLat = clamp(drag.lat + dy, -85, 85);
    setPanOffset({ lat: nextLat, lon: nextLon });
    setHasCustomCenter(true);
  };

  const handlePointerUp = () => {
    if (!dragRef.current) {return;}
    dragRef.current = null;
    emitView({ centerLat, centerLon });
  };

  const handleWheel = (event: React.WheelEvent<SVGSVGElement>) => {
    if (!event.ctrlKey && !event.metaKey) {return;}
    event.preventDefault();
    const factor = event.deltaY < 0 ? 1.4 : 1 / 1.4;
    applyZoom(zoom * factor);
  };

  const handleKeyDown = (event: React.KeyboardEvent<HTMLDivElement>) => {
    if (event.key === '+' || event.key === '=') {
      event.preventDefault();
      applyZoom(zoom * 1.5);
    } else if (event.key === '-' || event.key === '_') {
      event.preventDefault();
      applyZoom(zoom / 1.5);
    } else if (event.key === '0') {
      event.preventDefault();
      resetView();
    }
  };

  const approximate = report.points.some((point) => point.approximate);
  const scaleLegend = effectiveMode === 'heatmap'
    ? { bar: undefined, kind: 'heat', max: tr('Mayor intensidad', 'Higher intensity'), min: tr('Menor intensidad', 'Lower intensity'), name: tr('Escala de calor', 'Heat scale') }
    : effectiveMode === 'polygons' && (regionColor || (!markColor && !look?.series_colors && regionStats.max > regionStats.min))
      ? { ...regionLegend, kind: 'choropleth', name: tr('Escala de regiones', 'Region scale') }
      : null;
  const heatGradientId = `dv-map-heat-${visual.name.replaceAll(/[^a-zA-Z0-9_-]/g, '_')}`;

  const regionMark = ({ agg, d }: { agg: MapRegionAggregate; d: string }, markScale: number, isInert = false) => {
    const ratio = agg.value !== null && regionStats.max > regionStats.min
      ? (agg.value - regionStats.min) / (regionStats.max - regionStats.min)
      : 0.6;
    const isSelected = selectedFieldRef === agg.fieldRef && typeof selectedValue === 'string'
      && agg.locationNames.includes(selectedValue);
    const shaded = regionColor && agg.colorValue !== null ? agg.colorValue : null;
    const formatted = `${agg.value === null
      ? adding === 'no' ? tr(`${agg.count} filas; el valor no se puede sumar`, `${agg.count} rows; the value cannot be added up`) : agg.count
      : formatScalar(agg.value, valueRef, valueFormat)}${agg.value !== null && agg.count > 1 && adding === 'unknown' ? ` · ${sumNote(agg.count)}` : ''}${regionColor && shaded !== null
      ? ` · ${roleLabel(visual, regionColor.ref)}: ${formatAxis(shaded, regionColor.ref, colorFormat)}` : ''}`;
    return (
      <path
        key={agg.regionId}
        {...(isInert ? { 'aria-hidden': true } : {
          ...selectionProps(agg.fieldRef, agg.primaryLocationName, `${agg.canonicalName}: ${formatted}`, agg.regionId, isSelected),
          'aria-label': `${agg.canonicalName}: ${formatted}`,
          'data-region-id': agg.regionId,
        })}
        d={d}
        fill={memberColor(look, agg.colorName) ?? (regionColor && shaded !== null ? regionColor.shade(shaded) : markColor ?? colorForRatio(ratio))}
        stroke={isSelected ? '#0b3a66' : '#ffffff'}
        strokeWidth={(isSelected ? 0.9 : 0.35) * markScale}
      >
        <title>{`${agg.canonicalName}: ${formatted}`}</title>
      </path>
    );
  };

  const pointMark = (point: MapDataPoint, key: React.Key, markScale: number, isInert = false) => {
    const numeric = typeof point.value === 'number' ? Math.max(point.value, 0) : 0;
    const radius = maxPointValue > 0 ? 2.5 + Math.sqrt(numeric / maxPointValue) * 4.5 : 4;
    const isSelected = isPointSelected(point);
    const label = pointLabel(point);
    return (
      <circle
        key={key}
        {...(isInert ? { 'aria-hidden': true } : { ...selectionProps(point.fieldRef, point.locationName, label, point.locationName, isSelected), 'aria-label': label })}
        cx={Number(point.longitude)}
        cy={-Number(point.latitude)}
        fill={isSelected ? '#0b4478' : memberColor(look, point.colorName) ?? (pointShade && point.colorValue !== undefined ? pointShade(point.colorValue) : markColor ?? '#1677b8')}
        fillOpacity="0.82"
        r={radius * markScale}
        stroke="#ffffff"
        strokeWidth={markScale}
      >
        <title>{label}</title>
      </circle>
    );
  };

  const heatMark = (point: MapDataPoint, key: React.Key, markScale: number, isInert = false) => {
    const weight = typeof point.value === 'number' && maxPointValue > 0
      ? 0.45 + 0.55 * (Math.abs(point.value) / maxPointValue)
      : 0.75;
    const label = tr(`Densidad ${point.locationName}: ${point.value ?? 1}`, `Density ${point.locationName}: ${point.value ?? 1}`);
    return (
      <circle
        key={key}
        {...(isInert ? { 'aria-hidden': true } : {
          ...selectionProps(point.fieldRef, point.locationName, label, point.locationName, isPointSelected(point)),
          'aria-label': label,
        })}
        cx={Number(point.longitude)}
        cy={-Number(point.latitude)}
        r={(8 + weight * 12) * markScale}
        fill={`url(#${heatGradientId})`}
        fillOpacity={weight}
      >
        <title>{`${point.locationName}: ${point.value ?? `${point.latitude}, ${point.longitude}`}`}</title>
      </circle>
    );
  };

  const isInset = (point: MapDataPoint) => insets.includes(point.regionId ?? '');

  const insetMap = (id: string) => {
    const region = atlas?.regions[id];
    if (!region) {return null;}
    const [west, south, east, north] = region.b;
    const span = Math.max(east - west, (north - south) * 1.6);
    const padding = span * 0.08;
    const markScale = span / 60;
    const agg = regionAggregates.find((entry) => entry.regionId === id);
    const mark = effectiveMode === 'heatmap' ? heatMark : pointMark;
    return (
      <svg
        aria-label={agg?.canonicalName}
        className="dataviz-map-inset"
        data-map-inset={id}
        key={id}
        role="group"
        viewBox={`${west - padding} ${-north - padding} ${east - west + padding * 2} ${north - south + padding * 2}`}
      >
        {effectiveMode === 'polygons' && agg
          ? regionMark({ agg, d: region.d }, markScale)
          : <>
              <path aria-hidden="true" d={region.d} fill="#dde8f0" stroke="#a9bfcf" strokeWidth={0.2 * markScale} />
              {validPoints.map((point, index) => (point.regionId === id ? mark(point, index, markScale) : null))}
            </>}
      </svg>
    );
  };

  return (
    <div
      className="dataviz-map-canvas"
      role="region"
      aria-label={title}
      onKeyDown={handleKeyDown}
    >
      <div className="dataviz-map-header">
        <h4 title={title}>{title}</h4>
        <div className="dataviz-map-controls" role="toolbar" aria-label={tr(`Controles de mapa para ${title}`, `Map controls for ${title}`)}>
          {canPlot && !table && (
            <>
              {report.hasRegionPolygons && (
                <button
                  type="button"
                  className="dv-report-action-btn dataviz-map-btn"
                  aria-pressed={effectiveMode === 'polygons'}
                  onClick={() => changeMode('polygons')}
                >
                  {tr('Regiones', 'Regions')}
                </button>
              )}
              <button
                type="button"
                className="dv-report-action-btn dataviz-map-btn"
                aria-pressed={effectiveMode === 'points'}
                onClick={() => changeMode('points')}
              >
                {tr('Puntos', 'Points')}
              </button>
              <button
                type="button"
                className="dv-report-action-btn dataviz-map-btn"
                aria-pressed={effectiveMode === 'heatmap'}
                onClick={() => changeMode('heatmap')}
              >
                {tr('Calor', 'Heat')}
              </button>
              {effectiveMode === 'points' && validPoints.length > 1 && (
                <button
                  type="button"
                  className="dv-report-action-btn dataviz-map-btn"
                  aria-pressed={clustering}
                  onClick={toggleClustering}
                >
                  {tr('Agrupar', 'Cluster')}
                </button>
              )}
            </>
          )}
          {canPlot && hasColumns && (
            <button
              type="button"
              className="dv-report-action-btn dataviz-map-btn"
              onClick={() => setShowTable(!showTable)}
            >
              {table ? tr('Ver mapa', 'Show map') : tr('Ver datos', 'Show data')}
            </button>
          )}
        </div>
      </div>

      {table && !canPlot && (
        <small>{tr('Mapa no disponible:', 'Map not available:')} {report.hasTileServer ? tr('faltan coordenadas válidas', 'valid coordinates are missing') : tr('servicio sin conexión', 'service offline')}.</small>
      )}

      {!table && (scaleLegend || approximate || report.unresolvedRegions.length > 0) && (
        <div className="dataviz-map-notes">
          {scaleLegend && (
            <div className="dataviz-map-legend" aria-label={scaleLegend.name}>
              <span title={scaleLegend.min}>{scaleLegend.min}</span>
              <span className={`dataviz-map-legend-bar dataviz-map-legend-bar--${scaleLegend.kind}`} style={scaleLegend.bar} />
              <span>{scaleLegend.max}</span>
            </div>
          )}
          {(approximate || report.unresolvedRegions.length > 0) && (
            <small>
              {approximate ? tr('Ubicaciones offline resueltas', 'Approximate locations') : tr('Ubicaciones con coordenadas', 'Locations with coordinates')} · {report.validPointCount} {tr('de', 'of')} {report.pointCount}
            </small>
          )}
          {report.unresolvedRegions.length > 0 && (
            <button
              type="button"
              className="dataviz-map-unresolved-toggle"
              aria-expanded={showUnresolved}
              aria-label={showUnresolved ? tr('Ocultar sin ubicar', 'Hide not located') : tr(`Ver sin ubicar (${report.unresolvedRegions.length})`, `Show not located (${report.unresolvedRegions.length})`)}
              onClick={() => setShowUnresolved((open) => !open)}
            >
              <span className="dataviz-map-verb">{showUnresolved ? tr('Ocultar ', 'Hide ') : tr('Ver ', 'Show ')}</span>
              {tr('sin ubicar', 'not located')}{!showUnresolved && ` (${report.unresolvedRegions.length})`}
            </button>
          )}
        </div>
      )}

      {!table && showUnresolved && report.unresolvedRegions.length > 0 && (
        <ul className="dataviz-map-unresolved-list" aria-label={tr('Regiones sin ubicar', 'Regions not located')}>
          {report.unresolvedRegions.map((region, index) => (
            <li key={`${region.locationName}-${index}`}>
              <strong>{region.locationName}</strong>
              <span>{region.detail}</span>
              {region.value !== null && region.value !== undefined && (
                <span>{formatScalar(region.value, valueRef, valueFormat)}</span>
              )}
            </li>
          ))}
        </ul>
      )}

      {table ? (
        <div style={{ flex: 1, minHeight: 0 }}>
          <TableVisual visual={{ ...visual, title: '' }} />
        </div>
      ) : (
        <div className="dataviz-map-view" ref={mapViewRef}>
          <svg
            ref={svgRef}
            viewBox={viewBox}
            style={{ background: '#e8f1f7', cursor: dragRef.current ? 'grabbing' : 'grab', touchAction: 'none' }}
            width="100%"
            height="100%"
            preserveAspectRatio="xMidYMid meet"
            role="group"
            aria-label={tr(`Mapa (${effectiveMode}) con ${report.validPointCount} ubicaciones`, `Map (${effectiveMode}) with ${report.validPointCount} locations`)}
            onPointerDown={handlePointerDown}
            onPointerMove={handlePointerMove}
            onPointerUp={handlePointerUp}
            onPointerCancel={handlePointerUp}
            onWheel={handleWheel}
          >
            <defs>
              <radialGradient id={heatGradientId} cx="50%" cy="50%" r="50%">
                <stop offset="0%" stopColor="#dc2626" stopOpacity="0.72" />
                <stop offset="45%" stopColor="#f59e0b" stopOpacity="0.45" />
                <stop offset="100%" stopColor="#0ea5e9" stopOpacity="0" />
              </radialGradient>
            </defs>

            {(!atlas || effectiveMode !== 'polygons' || polygonEntries.matched.length === 0) && !missingOutline && (
              <image
                href="/natural-earth-110m.svg"
                x={-180}
                y={-90}
                width={360}
                height={180}
                onError={() => setMissingOutline(true)}
              />
            )}

            {effectiveMode === 'polygons' && atlas && polygonEntries.matched.length > 0 && (
              <g data-map-layer="polygons">
                {polygonEntries.base.map((entry) => (
                  <path
                    key={entry.id}
                    d={entry.d}
                    fill="#dde8f0"
                    stroke="#a9bfcf"
                    strokeWidth={0.2 * scale}
                  />
                ))}
                {polygonEntries.matched.map((entry) => regionMark(entry, scale, insets.includes(entry.agg.regionId)))}
              </g>
            )}

            {effectiveMode === 'polygons' && (!atlas || polygonEntries.matched.length === 0) && (
              <g data-map-layer="polygons-fallback">
                {validPoints.map((point, index) => pointMark(point, index, scale))}
              </g>
            )}

            {effectiveMode === 'heatmap' && (
              <g data-map-layer="heatmap">
                {validPoints.map((point, index) => heatMark(point, index, scale, isInset(point)))}
              </g>
            )}

            {effectiveMode === 'points' && clustering && (
              <g data-map-layer="clusters">
                {validPoints.map((point, index) => (isInset(point) ? pointMark(point, index, scale, true) : null))}
                {clusters.map((cluster) => {
                  const isSingle = cluster.points.length === 1;
                  if (isSingle) {return pointMark(cluster.points[0], cluster.id, scale);}
                  const radius = (4.6 + Math.min(3, Math.log2(cluster.points.length) * 0.7)) * scale;
                  const label = cluster.hasNumericValue && adding !== 'no'
                    ? tr(`Grupo de ${cluster.points.length} ubicaciones (${formatScalar(cluster.totalValue, valueRef, valueFormat)})`, `Group of ${cluster.points.length} locations (${formatScalar(cluster.totalValue, valueRef, valueFormat)})`)
                    : tr(`Grupo de ${cluster.points.length} ubicaciones`, `Group of ${cluster.points.length} locations`);
                  return (
                    <g
                      key={cluster.id}
                      {...mapButtonProps(() => handleZoomToCluster(cluster), label, cluster.id)}
                      data-map-cluster={cluster.points.length}
                      aria-label={label}
                    >
                      <circle
                        cx={cluster.longitude}
                        cy={-cluster.latitude}
                        r={radius}
                        fill="#0f5c96"
                        fillOpacity="0.88"
                        stroke="#ffffff"
                        strokeWidth={scale}
                      />
                      <text
                        transform={`translate(${cluster.longitude} ${-cluster.latitude}) scale(${scale})`}
                        textAnchor="middle"
                        dominantBaseline="central"
                        fill="#ffffff"
                        fontSize={(radius / scale) * (cluster.points.length > 99 ? 0.85 : 1.1)}
                        fontWeight="600"
                      >
                        {cluster.points.length}
                      </text>
                      <title>{tr(`${label} — Acercar mapa`, `${label} — Zoom in`)}</title>
                    </g>
                  );
                })}
              </g>
            )}

            {effectiveMode === 'points' && !clustering && (
              <g data-map-layer="points">
                {validPoints.map((point, index) => pointMark(point, index, scale, isInset(point)))}
              </g>
            )}
          </svg>

          {insets.length > 0 && <div className="dataviz-map-insets">{insets.map(insetMap)}</div>}

          <div className="dataviz-map-zoom-hud" role="group" aria-label={tr('Zoom del mapa', 'Map zoom')}>
            <button
              type="button"
              className="dataviz-map-zoom-btn"
              aria-label={tr('Acercar mapa', 'Zoom in map')}
              disabled={zoom >= MAX_ZOOM}
              onClick={() => applyZoom(zoom * 1.5)}
            >
              +
            </button>
            <span className="dataviz-map-zoom-value" aria-live="polite">{`${zoom.toFixed(1)}×`}</span>
            <button
              type="button"
              className="dataviz-map-zoom-btn"
              aria-label={tr('Alejar mapa', 'Zoom out map')}
              disabled={zoom <= MIN_ZOOM}
              onClick={() => applyZoom(zoom / 1.5)}
            >
              −
            </button>
            {(zoom > 1 || hasCustomCenter) && (
              <button
                type="button"
                className="dataviz-map-zoom-btn"
                aria-label={tr('Restablecer vista del mapa', 'Reset map view')}
                onClick={resetView}
              >
                ↺
              </button>
            )}
          </div>
        </div>
      )}

      {!table && missingOutline && <small>{tr('Contornos no disponibles. Solo se muestran coordenadas.', 'Outlines not available. Only coordinates are shown.')}</small>}
    </div>
  );
};
