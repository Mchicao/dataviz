import React, { useContext, useEffect, useMemo, useRef, useState } from 'react';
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
import { columnForRef, formatScalar } from '../base/data';
import { TableVisual } from '../base/TableVisual';
import {
  inferGeographicScope,
  loadGeographyAtlas,
  resolveGeographicLocation,
} from './geography';
import type { GeographicPolygonAtlas } from './geography';

export { MapViewStateContext } from './mapViewState';
export type { MapViewStateContextValue } from './mapViewState';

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

export interface MapRegionAggregate {
  readonly regionId: string;
  readonly canonicalName: string;
  readonly locationNames: readonly string[];
  readonly primaryLocationName: string;
  readonly value: number | null;
  readonly count: number;
  readonly fieldRef?: string;
}

const MIN_ZOOM = 1;
const MAX_ZOOM = 16;
const DEFAULT_CLUSTER_THRESHOLD = 12;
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
  if (key === 'location' || ref.endsWith('.location')) {return 100;}
  if (ref.includes('state') || ref.includes('province') || ref.includes('estado')) {return 90;}
  if (ref.includes('city') || ref.includes('ciudad')) {return 85;}
  if (key === 'label') {return 75;}
  if (key === 'detail') {return 65;}
  if (ref.includes('country') || ref.includes('region') || ref.includes('pais')) {return 55;}
  if (key === 'x_axis') {return 40;}
  return 0;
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
        unresolvedDetail: `Coordenadas fuera de rango (${String(rawLat)}, ${String(rawLon)}).`,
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
    const locationName = names[index] || `Location ${index + 1}`;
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
): MapDataPoint[] {
  const latitudes = latitudeRole ? columnForRef(latitudeRole.ref, latitudeRole.data) : [];
  const longitudes = longitudeRole ? columnForRef(longitudeRole.ref, longitudeRole.data) : [];
  const locations = locationRole ? columnForRef(locationRole.ref, locationRole.data) : [];
  const values = valueRole ? columnForRef(valueRole.ref, valueRole.data) : [];
  const count = Math.max(latitudes.length, longitudes.length, locations.length, values.length);
  const locationStrings = Array.from({ length: count }, (_, index) => String(locations[index] ?? ''));
  const inferredScope = inferGeographicScope(locationStrings, locationRole?.ref);
  return Array.from({ length: count }, (_, index) => {
    const locationName = locationStrings[index] || `Location ${index + 1}`;
    return resolvePoint(
      locationName,
      latitudes[index] ?? null,
      longitudes[index] ?? null,
      locationRole?.ref,
      inferredScope,
      values[index] ?? null,
    );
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
  const locationRole = [...entries]
    .sort((left, right) => locationRoleScore(right) - locationRoleScore(left))
    .find((entry) => locationRoleScore(entry) > 0);
  const valueRole = entries.find(([name, role]) => (
    role.ref.startsWith('measure:') || ['value', 'size', 'color'].includes(name)
  ));
  const rowRole = entries.find(([, role]) => Array.isArray(role.data)
    && role.data.some((value) => typeof value === 'object' && value !== null && !Array.isArray(value)));

  const points = rowRole
    ? pointsFromRows(rowRole[1].data as Row[])
    : pointsFromColumns(latitudeRole?.[1], longitudeRole?.[1], locationRole?.[1], valueRole?.[1]);
  const validCoordCount = points.filter((point) => point.latitude !== null && point.longitude !== null).length;
  const resolvedPolygonCount = points.filter((point) => Boolean(point.regionId)).length;
  const unresolvedRegions: UnresolvedMapRegion[] = points
    .filter((point) => point.latitude === null || point.longitude === null)
    .map((point) => ({
      detail: point.unresolvedDetail ?? `Sin coordenadas para ${point.locationName}.`,
      locationName: point.locationName,
      reason: point.unresolvedReason ?? 'unknown_region',
      value: point.value,
    }));

  const hasCoords = validCoordCount > 0;
  const hasLoc = Boolean(locationRole || points.length > 0);

  let status: MapCapabilityStatus = 'ready';
  let message = 'Geocoded coordinates are available for a deterministic geographic plot.';

  if (!tileServerConfigured) {
    status = 'placeholder_unconfigured_tiles';
    message = 'Map tile server is unconfigured or offline. Rendering fallback map placeholder.';
  } else if (!hasCoords) {
    status = 'placeholder_missing_coords';
    message = 'Geocoded coordinates (latitude/longitude) are missing or incomplete. Rendering fallback map placeholder.';
  }

  return {
    hasLatitudeLongitude: hasCoords,
    hasLocationName: hasLoc,
    hasRegionPolygons: resolvedPolygonCount > 0,
    hasTileServer: tileServerConfigured,
    message,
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
  const size = Math.max(0.25, cellDegrees);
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

  const clusters: MapCluster[] = [];
  for (const [id, members] of buckets.entries()) {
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

export function aggregateRegions(points: readonly MapDataPoint[]): MapRegionAggregate[] {
  const byRegion = new Map<string, {
    canonicalName: string;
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
      if (numeric !== null) {
        existing.hasNumeric = true;
        existing.total += numeric;
      }
    } else {
      byRegion.set(point.regionId, {
        canonicalName: point.canonicalName ?? point.locationName,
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
    count: agg.count,
    fieldRef: agg.fieldRef,
    locationNames: [...agg.locationNames],
    primaryLocationName: agg.primaryLocationName,
    regionId,
    value: agg.hasNumeric ? agg.total : null,
  }));
}

function colorForRatio(ratio: number): string {
  const clamped = clamp(ratio, 0, 1);
  const index = Math.min(CHOROPLETH_SCALE.length - 1, Math.floor(clamped * CHOROPLETH_SCALE.length));
  return CHOROPLETH_SCALE[index];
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
  const spanLon = Math.max(12, (east - west) * 1.18);
  const spanLat = Math.max(8, (north - south) * 1.24);
  return {
    centerLat: (south + north) / 2,
    centerLon: (west + east) / 2,
    spanLat,
    spanLon,
  };
}

function defaultModeFor(visual: InterpretedVisual, report: MapCapabilityReport): MapLayerMode {
  const hint = `${visual.title} ${visual.name}`.toLowerCase();
  if (hint.includes('heat') || hint.includes('calor') || hint.includes('density')) {
    return 'heatmap';
  }
  if (report.hasRegionPolygons && report.points.every((point) => point.approximate !== false || Boolean(point.regionId))) {
    return 'polygons';
  }
  return 'points';
}

function unresolvedReasonLabel(reason: UnresolvedMapRegion['reason']): string {
  switch (reason) {
    case 'ambiguous': {return 'Ambigua';}
    case 'unsupported_granularity': {return 'Sin coordenadas (ciudad/CP)';}
    case 'invalid_coordinates': {return 'Coordenadas inválidas';}
    default: {return 'No reconocida';}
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
  const extent = useMemo(
    () => dataExtent(report.points, atlas, effectiveMode),
    [report.points, atlas, effectiveMode],
  );
  const centerLon = hasCustomCenter ? panOffset.lon : extent.centerLon;
  const centerLat = hasCustomCenter ? panOffset.lat : extent.centerLat;
  const baseScale = Math.max(0.08, extent.spanLon / 320, extent.spanLat / 150);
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

  const regionAggregates = useMemo(() => aggregateRegions(report.points), [report.points]);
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
    const cellDegrees = Math.max(0.5, viewWidth / 14);
    return clusterMapPoints(validPoints, cellDegrees);
  }, [effectiveMode, clustering, validPoints, viewWidth]);

  const valueRef = useMemo(
    () => Object.entries(visual.roles).find(([name, role]) => (
      role.ref.startsWith('measure:') || ['value', 'size', 'color'].includes(name)
    ))?.[1].ref,
    [visual.roles],
  );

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

  const handleSelectPoint = (point: MapDataPoint) => {
    if (!onDataSelect || !point.fieldRef || !point.fieldRef.startsWith('field:')) {return;}
    onDataSelect(visual, point.fieldRef, point.locationName);
  };

  const handleSelectRegion = (agg: MapRegionAggregate) => {
    if (!onDataSelect || !agg.fieldRef || !agg.fieldRef.startsWith('field:')) {return;}
    onDataSelect(visual, agg.fieldRef, agg.primaryLocationName);
  };

  const handleZoomToCluster = (cluster: MapCluster) => {
    const [west, south, east, north] = cluster.bounds;
    const span = Math.max(east - west, north - south, 0.5);
    const targetZoom = clamp(Math.max(zoom * 2, (extent.spanLon / span) * 0.6), MIN_ZOOM, MAX_ZOOM);
    applyZoom(targetZoom, { lat: cluster.latitude, lon: cluster.longitude });
  };

  if (!canPlot && !table) {
    return (
      <div
        className="dataviz-map-placeholder"
        role="note"
        aria-label={`${title} - Map Placeholder`}
      >
        <div className="dataviz-map-placeholder-header">
          <h4>{title}</h4>
          <span className="dataviz-map-status-badge">
            {report.status === 'placeholder_missing_coords'
              ? `Mapa: ${report.pointCount} ubicaciones sin coordenadas`
              : 'Mapa: servicio sin conexión'}
          </span>
        </div>
        {report.unresolvedRegions.length > 0 && (
          <div className="dataviz-map-placeholder-locations">
            {report.unresolvedRegions.slice(0, COLLAPSED_LOCATION_LIMIT)
              .map((region) => `${region.locationName} (${unresolvedReasonLabel(region.reason)})`)
              .concat(
                report.unresolvedRegions.length > COLLAPSED_LOCATION_LIMIT
                  ? [`+${report.unresolvedRegions.length - COLLAPSED_LOCATION_LIMIT} más`]
                  : [],
              )
              .join(' · ')}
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
  const heatGradientId = `dv-map-heat-${visual.name.replaceAll(/[^a-zA-Z0-9_-]/g, '_')}`;

  return (
    <div
      className="dataviz-map-canvas"
      role="region"
      aria-label={title}
      tabIndex={0}
      onKeyDown={handleKeyDown}
    >
      <div className="dataviz-map-header">
        <h4>{title}</h4>
        <div className="dataviz-map-controls" role="toolbar" aria-label={`Controles de mapa para ${title}`}>
          {canPlot && !table && (
            <>
              {report.hasRegionPolygons && (
                <button
                  type="button"
                  className="dv-report-action-btn dataviz-map-btn"
                  aria-pressed={effectiveMode === 'polygons'}
                  onClick={() => changeMode('polygons')}
                >
                  Regiones
                </button>
              )}
              <button
                type="button"
                className="dv-report-action-btn dataviz-map-btn"
                aria-pressed={effectiveMode === 'points'}
                onClick={() => changeMode('points')}
              >
                Puntos
              </button>
              <button
                type="button"
                className="dv-report-action-btn dataviz-map-btn"
                aria-pressed={effectiveMode === 'heatmap'}
                onClick={() => changeMode('heatmap')}
              >
                Calor
              </button>
              {effectiveMode === 'points' && validPoints.length > 1 && (
                <button
                  type="button"
                  className="dv-report-action-btn dataviz-map-btn"
                  aria-pressed={clustering}
                  onClick={toggleClustering}
                >
                  Agrupar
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
              {table ? 'Ver mapa' : 'Ver datos'}
            </button>
          )}
        </div>
      </div>

      {table && !canPlot && (
        <small>Mapa no disponible: {report.hasTileServer ? 'faltan coordenadas válidas' : 'servicio sin conexión'}.</small>
      )}

      {table ? (
        <div style={{ flex: 1, minHeight: 0 }}>
          <TableVisual visual={{ ...visual, title: '' }} />
        </div>
      ) : (
        <div className="dataviz-map-view">
          <svg
            ref={svgRef}
            viewBox={viewBox}
            style={{ background: '#e8f1f7', cursor: dragRef.current ? 'grabbing' : 'grab', touchAction: 'none' }}
            width="100%"
            height="100%"
            preserveAspectRatio="xMidYMid meet"
            role="img"
            aria-label={`Mapa (${effectiveMode}) con ${report.validPointCount} ubicaciones`}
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
                {polygonEntries.matched.map(({ agg, d }) => {
                  const ratio = agg.value !== null && regionStats.max > regionStats.min
                    ? (agg.value - regionStats.min) / (regionStats.max - regionStats.min)
                    : 0.6;
                  const isSelected = selectedValue !== undefined && agg.locationNames.includes(String(selectedValue));
                  const formatted = agg.value === null
                    ? `${agg.count}`
                    : formatScalar(agg.value, valueRef, visual.format_string ?? undefined);
                  return (
                    <path
                      key={agg.regionId}
                      data-map-interactive="true"
                      data-region-id={agg.regionId}
                      d={d}
                      fill={colorForRatio(ratio)}
                      stroke={isSelected ? '#0b3a66' : '#ffffff'}
                      strokeWidth={(isSelected ? 0.9 : 0.35) * scale}
                      style={{ cursor: onDataSelect ? 'pointer' : 'default' }}
                      role={onDataSelect ? 'button' : undefined}
                      aria-label={`${agg.canonicalName}: ${formatted}`}
                      onClick={() => handleSelectRegion(agg)}
                    >
                      <title>{`${agg.canonicalName}: ${formatted}`}</title>
                    </path>
                  );
                })}
              </g>
            )}

            {effectiveMode === 'polygons' && (!atlas || polygonEntries.matched.length === 0) && (
              <g data-map-layer="polygons-fallback">
                {validPoints.map((point, index) => {
                  const numeric = typeof point.value === 'number' ? Math.max(point.value, 0) : 0;
                  const radius = maxPointValue > 0 ? 2.5 + Math.sqrt(numeric / maxPointValue) * 4.5 : 4;
                  return (
                    <circle
                      key={index}
                      data-map-interactive="true"
                      aria-label={`${point.locationName}: ${point.latitude}, ${point.longitude}${point.value === null || point.value === undefined ? '' : `, ${String(point.value)}`}`}
                      cx={Number(point.longitude)}
                      cy={-Number(point.latitude)}
                      fill="#1677b8"
                      fillOpacity="0.82"
                      r={radius * scale}
                      stroke="#ffffff"
                      strokeWidth={scale}
                      onClick={() => handleSelectPoint(point)}
                    >
                      <title>{`${point.locationName}: ${point.value ?? `${point.latitude}, ${point.longitude}`}`}</title>
                    </circle>
                  );
                })}
              </g>
            )}

            {effectiveMode === 'heatmap' && (
              <g data-map-layer="heatmap">
                {validPoints.map((point, index) => {
                  const weight = typeof point.value === 'number' && maxPointValue > 0
                    ? 0.45 + 0.55 * (Math.abs(point.value) / maxPointValue)
                    : 0.75;
                  const radius = (8 + weight * 12) * scale;
                  return (
                    <circle
                      key={index}
                      cx={Number(point.longitude)}
                      cy={-Number(point.latitude)}
                      r={radius}
                      fill={`url(#${heatGradientId})`}
                      fillOpacity={weight}
                      aria-label={`Densidad ${point.locationName}: ${point.value ?? 1}`}
                    >
                      <title>{`${point.locationName}: ${point.value ?? `${point.latitude}, ${point.longitude}`}`}</title>
                    </circle>
                  );
                })}
              </g>
            )}

            {effectiveMode === 'points' && clustering && (
              <g data-map-layer="clusters">
                {clusters.map((cluster) => {
                  const isSingle = cluster.points.length === 1;
                  if (isSingle) {
                    const point = cluster.points[0];
                    const numeric = typeof point.value === 'number' ? Math.max(point.value, 0) : 0;
                    const radius = maxPointValue > 0 ? 2.5 + Math.sqrt(numeric / maxPointValue) * 4.5 : 4;
                    const isSelected = selectedValue !== undefined && String(selectedValue) === point.locationName;
                    return (
                      <circle
                        key={cluster.id}
                        data-map-interactive="true"
                        aria-label={`${point.locationName}: ${point.latitude}, ${point.longitude}${point.value === null || point.value === undefined ? '' : `, ${String(point.value)}`}`}
                        cx={Number(point.longitude)}
                        cy={-Number(point.latitude)}
                        fill={isSelected ? '#0b4478' : '#1677b8'}
                        fillOpacity="0.86"
                        r={radius * scale}
                        stroke="#ffffff"
                        strokeWidth={scale}
                        style={{ cursor: onDataSelect ? 'pointer' : 'default' }}
                        onClick={() => handleSelectPoint(point)}
                      >
                        <title>{`${point.locationName}: ${point.value ?? `${point.latitude}, ${point.longitude}`}`}</title>
                      </circle>
                    );
                  }
                  const radius = (4.8 + Math.min(6, Math.log2(cluster.points.length) * 1.9)) * scale;
                  const label = cluster.hasNumericValue
                    ? `Grupo de ${cluster.points.length} ubicaciones (${formatScalar(cluster.totalValue, valueRef, visual.format_string ?? undefined)})`
                    : `Grupo de ${cluster.points.length} ubicaciones`;
                  return (
                    <g
                      key={cluster.id}
                      data-map-interactive="true"
                      data-map-cluster={cluster.points.length}
                      role="button"
                      aria-label={label}
                      style={{ cursor: 'pointer' }}
                      onClick={() => handleZoomToCluster(cluster)}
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
                        x={cluster.longitude}
                        y={-cluster.latitude}
                        textAnchor="middle"
                        dominantBaseline="central"
                        fill="#ffffff"
                        fontSize={radius * 0.9}
                        fontWeight="600"
                      >
                        {cluster.points.length}
                      </text>
                      <title>{`${label} — clic para acercar`}</title>
                    </g>
                  );
                })}
              </g>
            )}

            {effectiveMode === 'points' && !clustering && (
              <g data-map-layer="points">
                {validPoints.map((point, index) => {
                  const numeric = typeof point.value === 'number' ? Math.max(point.value, 0) : 0;
                  const radius = maxPointValue > 0 ? 2.5 + Math.sqrt(numeric / maxPointValue) * 4.5 : 4;
                  const isSelected = selectedValue !== undefined && String(selectedValue) === point.locationName;
                  return (
                    <circle
                      key={index}
                      data-map-interactive="true"
                      aria-label={`${point.locationName}: ${point.latitude}, ${point.longitude}${point.value === null || point.value === undefined ? '' : `, ${String(point.value)}`}`}
                      cx={Number(point.longitude)}
                      cy={-Number(point.latitude)}
                      fill={isSelected ? '#0b4478' : '#1677b8'}
                      fillOpacity="0.82"
                      r={radius * scale}
                      stroke="#ffffff"
                      strokeWidth={scale}
                      style={{ cursor: onDataSelect ? 'pointer' : 'default' }}
                      onClick={() => handleSelectPoint(point)}
                    >
                      <title>{`${point.locationName}: ${point.value ?? `${point.latitude}, ${point.longitude}`}`}</title>
                    </circle>
                  );
                })}
              </g>
            )}
          </svg>

          <div className="dataviz-map-zoom-hud" role="group" aria-label="Zoom del mapa">
            <button
              type="button"
              className="dataviz-map-zoom-btn"
              aria-label="Acercar mapa"
              disabled={zoom >= MAX_ZOOM}
              onClick={() => applyZoom(zoom * 1.5)}
            >
              +
            </button>
            <span className="dataviz-map-zoom-value" aria-live="polite">{`${zoom.toFixed(1)}×`}</span>
            <button
              type="button"
              className="dataviz-map-zoom-btn"
              aria-label="Alejar mapa"
              disabled={zoom <= MIN_ZOOM}
              onClick={() => applyZoom(zoom / 1.5)}
            >
              −
            </button>
            {(zoom > 1 || hasCustomCenter) && (
              <button
                type="button"
                className="dataviz-map-zoom-btn"
                aria-label="Restablecer vista del mapa"
                onClick={resetView}
              >
                ↺
              </button>
            )}
          </div>
        </div>
      )}

      {!table && effectiveMode === 'polygons' && regionStats.max > regionStats.min && (
        <div className="dataviz-map-legend" aria-label="Escala de regiones">
          <span>{formatScalar(regionStats.min, valueRef, visual.format_string ?? undefined)}</span>
          <span className="dataviz-map-legend-bar dataviz-map-legend-bar--choropleth" />
          <span>{formatScalar(regionStats.max, valueRef, visual.format_string ?? undefined)}</span>
        </div>
      )}

      {!table && effectiveMode === 'heatmap' && (
        <div className="dataviz-map-legend" aria-label="Escala de calor">
          <span>Menor intensidad</span>
          <span className="dataviz-map-legend-bar dataviz-map-legend-bar--heat" />
          <span>Mayor intensidad</span>
        </div>
      )}

      {!table && missingOutline && <small>Contornos no disponibles. Solo se muestran coordenadas.</small>}

      {!table && (approximate || report.unresolvedRegions.length > 0) && (
        <div className="dataviz-map-footer">
          <small>
            {approximate ? 'Ubicaciones offline resueltas' : 'Ubicaciones con coordenadas'} · {report.validPointCount} de {report.pointCount}
            {report.unresolvedRegions.length > 0 && ` · Sin ubicar: ${report.unresolvedRegions.length}`}
          </small>
          {report.unresolvedRegions.length > 0 && (
            <button
              type="button"
              className="dataviz-map-unresolved-toggle"
              aria-expanded={showUnresolved}
              onClick={() => setShowUnresolved((open) => !open)}
            >
              {showUnresolved ? 'Ocultar sin ubicar' : `Ver sin ubicar (${report.unresolvedRegions.length})`}
            </button>
          )}
        </div>
      )}

      {!table && showUnresolved && report.unresolvedRegions.length > 0 && (
        <ul className="dataviz-map-unresolved-list" aria-label="Regiones sin ubicar">
          {report.unresolvedRegions.map((region, index) => (
            <li key={`${region.locationName}-${index}`}>
              <strong>{region.locationName}</strong>
              <span>{region.detail}</span>
              {region.value !== null && region.value !== undefined && (
                <span>{formatScalar(region.value, valueRef, visual.format_string ?? undefined)}</span>
              )}
            </li>
          ))}
        </ul>
      )}
    </div>
  );
};
