import earth from './natural-earth.json';
import type { MapUnresolvedReason } from './types';
import { tr } from '../../uiText';

interface GeographicRegionPolygon {
  readonly b: readonly [number, number, number, number];
  readonly d: string;
  readonly l: 'country' | 'us_state';
}

export interface GeographicPolygonAtlas {
  readonly regions: Readonly<Record<string, GeographicRegionPolygon>>;
}

export type GeographicResolutionResult =
  | {
    readonly resolved: true;
    readonly canonicalName: string;
    readonly latitude: number;
    readonly longitude: number;
    readonly regionId: string;
    readonly regionLevel: 'country' | 'us_state';
  }
  | {
    readonly resolved: false;
    readonly candidates?: readonly string[];
    readonly detail: string;
    readonly reason: MapUnresolvedReason;
  };

type RegionTuple = readonly [number, number, string];

const COUNTRIES = earth.countries as unknown as Readonly<Record<string, RegionTuple>>;
const STATES = earth.states as unknown as Readonly<Record<string, RegionTuple>>;
const COUNTRY_ALIASES = new Map<string, string>(Object.entries(earth.countryAliases));
const STATE_ALIASES = new Map<string, string>(Object.entries(earth.stateAliases));

function normalizeGeographicKey(raw: string): string {
  return raw
    .normalize('NFD')
    .replaceAll(/\p{Diacritic}/gu, '')
    .toLocaleLowerCase('en-US')
    .replaceAll(/[.'’]/g, '')
    .replaceAll(/[^a-z0-9-]+/g, ' ')
    .trim()
    .replaceAll(/\s+/g, ' ');
}

for (const [id, entry] of Object.entries(COUNTRIES)) {
  COUNTRY_ALIASES.set(normalizeGeographicKey(entry[2]), id);
  COUNTRY_ALIASES.set(normalizeGeographicKey(id), id);
}

for (const [id, entry] of Object.entries(STATES)) {
  STATE_ALIASES.set(normalizeGeographicKey(entry[2]), id);
  STATE_ALIASES.set(normalizeGeographicKey(id), id);
}

const UNSUPPORTED_GRANULARITY_FIELD = /(city|ciudad|postal|zip|street|address|direccion|barrio|municipio|county)/i;
const COUNTRY_FIELD = /(country|pais|nation|iso[_-]?a?[23])/i;
const STATE_FIELD = /(state|estado|province|provincia|us[_-]?state)/i;
const US_CONTEXT_KEYS = new Set(['us', 'usa', 'united states', 'united states of america', 'estados unidos', 'eeuu']);

function countryEntry(id: string): GeographicResolutionResult {
  const [latitude, longitude, canonicalName] = COUNTRIES[id];
  return { canonicalName, latitude, longitude, regionId: id, regionLevel: 'country', resolved: true };
}

function stateEntry(id: string): GeographicResolutionResult {
  const [latitude, longitude, canonicalName] = STATES[id];
  return { canonicalName, latitude, longitude, regionId: id, regionLevel: 'us_state', resolved: true };
}

export function inferGeographicScope(locations: readonly string[], field = ''): 'country' | 'us_state' | null {
  if (UNSUPPORTED_GRANULARITY_FIELD.test(field)) {return null;}
  if (COUNTRY_FIELD.test(field)) {return 'country';}
  if (STATE_FIELD.test(field)) {return 'us_state';}
  let countryOnly = 0;
  let stateOnly = 0;
  for (const location of locations) {
    const key = normalizeGeographicKey(location);
    if (!key) {continue;}
    const countryId = COUNTRY_ALIASES.get(key);
    const stateId = STATE_ALIASES.get(key);
    if (countryId && !stateId) {countryOnly += 1;}
    else if (stateId && !countryId) {stateOnly += 1;}
  }
  if (stateOnly > 0 && countryOnly === 0) {return 'us_state';}
  if (countryOnly > 0 && stateOnly === 0) {return 'country';}
  if (stateOnly >= countryOnly * 2 && stateOnly >= 2) {return 'us_state';}
  if (countryOnly >= stateOnly * 2 && countryOnly >= 2) {return 'country';}
  return null;
}

export function resolveGeographicLocation(
  location: string,
  options: { field?: string; inferredScope?: 'country' | 'us_state' | null } = {},
): GeographicResolutionResult {
  const field = options.field ?? '';
  if (UNSUPPORTED_GRANULARITY_FIELD.test(field)) {
    return {
      detail: tr(`Campo de nivel detallado (${field.split(':').at(-1) ?? field}) sin coordenadas.`, `Detail-level field (${field.split(':').at(-1) ?? field}) without coordinates.`),
      reason: 'unsupported_granularity',
      resolved: false,
    };
  }
  const trimmed = location.trim();
  if (!trimmed) {
    return { detail: tr('Nombre de ubicación vacío.', 'Empty location name.'), reason: 'unknown_region', resolved: false };
  }

  const parts = trimmed.split(',').map((part) => normalizeGeographicKey(part)).filter(Boolean);
  if (parts.length === 2) {
    const [first, second] = parts;
    if (US_CONTEXT_KEYS.has(second)) {
      const stateId = STATE_ALIASES.get(first);
      if (stateId) {return stateEntry(stateId);}
    }
    if (US_CONTEXT_KEYS.has(first)) {
      const stateId = STATE_ALIASES.get(second);
      if (stateId) {return stateEntry(stateId);}
    }
  }

  const normalized = normalizeGeographicKey(trimmed);
  const countryId = COUNTRY_ALIASES.get(normalized);
  const stateId = STATE_ALIASES.get(normalized);

  if (COUNTRY_FIELD.test(field)) {
    return countryId
      ? countryEntry(countryId)
      : { detail: tr(`País no reconocido: ${trimmed}.`, `Country not recognized: ${trimmed}.`), reason: 'unknown_region', resolved: false };
  }
  if (STATE_FIELD.test(field)) {
    return stateId
      ? stateEntry(stateId)
      : { detail: tr(`Estado o provincia sin geometría offline: ${trimmed}.`, `State or province without an outline: ${trimmed}.`), reason: 'unknown_region', resolved: false };
  }

  if (countryId && stateId) {
    if (options.inferredScope === 'country') {return countryEntry(countryId);}
    if (options.inferredScope === 'us_state') {return stateEntry(stateId);}
    const countryName = COUNTRIES[countryId][2];
    const stateName = STATES[stateId][2];
    return {
      candidates: [`${countryName} (country)`, `${stateName} (US state)`],
      detail: tr(`Región ambigua: coincide con ${countryName} (país) y ${stateName} (estado de EE. UU.).`, `Ambiguous region: matches ${countryName} (country) and ${stateName} (US state).`),
      reason: 'ambiguous',
      resolved: false,
    };
  }

  if (countryId) {return countryEntry(countryId);}
  if (stateId) {return stateEntry(stateId);}
  return {
    detail: tr(`Región no encontrada en catálogo geográfico offline: ${trimmed}.`, `Region not found in the map catalog: ${trimmed}.`),
    reason: 'unknown_region',
    resolved: false,
  };
}

let cachedAtlasPromise: Promise<GeographicPolygonAtlas | null> | null = null;

export async function loadGeographyAtlas(
  fetchAtlas?: () => Promise<GeographicPolygonAtlas | null>,
): Promise<GeographicPolygonAtlas | null> {
  if (fetchAtlas) {return fetchAtlas();}
  if (cachedAtlasPromise) {return cachedAtlasPromise;}
  if (typeof fetch !== 'function') {return null;}
  cachedAtlasPromise = fetch('/natural-earth-regions.json')
    .then(async (response) => {
      if (!response.ok) {return null;}
      const body = await response.json() as unknown;
      if (!body || typeof body !== 'object' || !('regions' in body)) {return null;}
      const regions = (body as { regions?: unknown }).regions;
      if (!regions || typeof regions !== 'object') {return null;}
      return { regions: regions as Record<string, GeographicRegionPolygon> };
    })
    .catch(() => null)
    .then((atlas) => {
      if (!atlas) {cachedAtlasPromise = null;}
      return atlas;
    });
  return cachedAtlasPromise;
}
