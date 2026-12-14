import { createHash } from 'node:crypto';
import { readFile, writeFile } from 'node:fs/promises';

const COUNTRY_SOURCE = {
  sha256: '6866c877d39cba9c357620878839b336d569f8c662d3cfab4cb1dbe2d39c977f',
  url: 'https://raw.githubusercontent.com/nvkelso/natural-earth-vector/v5.1.2/geojson/ne_110m_admin_0_countries.geojson',
};

const STATE_SOURCE = {
  sha256: '0067dec6a2c4f9c7a644bf7a9a46163d8d881595953326d0c67d89934190aefe',
  url: 'https://raw.githubusercontent.com/nvkelso/natural-earth-vector/v5.1.2/geojson/ne_110m_admin_1_states_provinces.geojson',
};

function normalizeKey(raw) {
  return String(raw ?? '')
    .normalize('NFD')
    .replaceAll(/\p{Diacritic}/gu, '')
    .toLocaleLowerCase('en-US')
    .replaceAll(/[.'’]/g, '')
    .replaceAll(/[^a-z0-9-]+/g, ' ')
    .trim()
    .replaceAll(/\s+/g, ' ');
}

function round(value) {
  return +Number(value).toFixed(2);
}

function geometryToPathAndBounds(geometry) {
  const polygons = geometry.type === 'Polygon' ? [geometry.coordinates] : geometry.coordinates;
  const parts = [];
  let west = 180;
  let east = -180;
  let south = 90;
  let north = -90;
  for (const polygon of polygons) {
    for (const ring of polygon) {
      if (!ring.length) {continue;}
      const coords = [];
      for (const [lon, lat] of ring) {
        if (lon < west) {west = lon;}
        if (lon > east) {east = lon;}
        if (lat < south) {south = lat;}
        if (lat > north) {north = lat;}
        coords.push(`${round(lon)},${round(-lat)}`);
      }
      parts.push(`M${coords.join(' ')}Z`);
    }
  }
  return {
    bounds: [round(west), round(south), round(east), round(north)],
    d: parts.join(''),
  };
}

async function loadVerified(source, argPath) {
  const bytes = argPath ? await readFile(argPath) : Buffer.from(await (await fetch(source.url)).arrayBuffer());
  const actual = createHash('sha256').update(bytes).digest('hex');
  if (actual !== source.sha256) {
    throw new Error(`Unexpected Natural Earth 5.1.2 payload for ${source.url}: ${actual}`);
  }
  return JSON.parse(bytes.toString('utf8'));
}

const countriesData = await loadVerified(COUNTRY_SOURCE, process.argv[2]);
const statesData = await loadVerified(STATE_SOURCE, process.argv[3]);

const countries = {};
const states = {};
const countryAliases = new Map();
const stateAliases = new Map();
const polygonRegions = {};
const svgPaths = [];

function addAlias(map, alias, id, canonical) {
  const key = normalizeKey(alias);
  if (!key || key === '-99' || key === canonical) {return;}
  if (!map.has(key)) {map.set(key, id);}
}

for (const feature of countriesData.features) {
  const props = feature.properties;
  const id = [props.ISO_A3_EH, props.ISO_A3, props.ADM0_A3, props.BRK_A3]
    .find((value) => typeof value === 'string' && value && value !== '-99');
  if (!id) {continue;}
  const { d, bounds } = geometryToPathAndBounds(feature.geometry);
  const lat = round(props.LABEL_Y);
  const lon = round(props.LABEL_X);
  const displayName = String(props.NAME_LONG || props.ADMIN || props.NAME || id);
  const canonical = normalizeKey(displayName);

  countries[id] = [lat, lon, displayName];
  polygonRegions[id] = { b: bounds, d, l: 'country' };
  svgPaths.push(`<path data-region="${id}" d="${d}"/>`);

  for (const alias of [
    props.ADMIN,
    props.NAME,
    props.NAME_LONG,
    props.NAME_ES,
    props.ISO_A3,
    props.ISO_A3_EH,
    props.ADM0_A3,
    props.ISO_A2,
    props.ISO_A2_EH,
  ]) {
    addAlias(countryAliases, alias, id, canonical);
  }
}

const EXTRA_COUNTRY_ALIASES = [
  ['uk', 'GBR'],
  ['great britain', 'GBR'],
  ['britain', 'GBR'],
  ['england', 'GBR'],
  ['us', 'USA'],
  ['usa', 'USA'],
  ['united states', 'USA'],
  ['eeuu', 'USA'],
  ['ee uu', 'USA'],
  ['czech republic', 'CZE'],
  ['republica checa', 'CZE'],
  ['south korea', 'KOR'],
  ['republic of korea', 'KOR'],
  ['north korea', 'PRK'],
  ['ivory coast', 'CIV'],
  ['cote d ivoire', 'CIV'],
  ['uae', 'ARE'],
  ['drc', 'COD'],
  ['swaziland', 'SWZ'],
  ['burma', 'MMR'],
  ['holland', 'NLD'],
  ['paises bajos', 'NLD'],
  ['holanda', 'NLD'],
];
for (const [alias, id] of EXTRA_COUNTRY_ALIASES) {
  if (countries[id]) {addAlias(countryAliases, alias, id, normalizeKey(countries[id][2]));}
}

for (const feature of statesData.features) {
  const props = feature.properties;
  const iso = typeof props.iso_3166_2 === 'string' && props.iso_3166_2 ? props.iso_3166_2 : null;
  if (!iso) {continue;}
  const { d, bounds } = geometryToPathAndBounds(feature.geometry);
  const lat = round(props.latitude);
  const lon = round(props.longitude);
  const displayName = String(props.name || iso);
  const canonical = normalizeKey(displayName);

  states[iso] = [lat, lon, displayName];
  polygonRegions[iso] = { b: bounds, d, l: 'us_state' };

  for (const alias of [props.name, props.name_es, props.postal, props.iso_3166_2]) {
    addAlias(stateAliases, alias, iso, canonical);
  }
}

addAlias(stateAliases, 'washington dc', 'US-DC', 'district of columbia');
addAlias(stateAliases, 'washington d c', 'US-DC', 'district of columbia');
addAlias(stateAliases, 'dc', 'US-DC', 'district of columbia');

const indexOutput = new URL('../src/visuals/advanced/natural-earth.json', import.meta.url);
await writeFile(
  indexOutput,
  `${JSON.stringify({
    countries,
    countryAliases: Object.fromEntries(countryAliases),
    stateAliases: Object.fromEntries(stateAliases),
    states,
  })}\n`,
);

const regionsOutput = new URL('../public/natural-earth-regions.json', import.meta.url);
await writeFile(
  regionsOutput,
  `${JSON.stringify({
    regions: polygonRegions,
    sources: { countries: COUNTRY_SOURCE, states: STATE_SOURCE },
  })}\n`,
);

const worldOutput = new URL('../public/natural-earth-110m.svg', import.meta.url);
await writeFile(
  worldOutput,
  `<svg xmlns="http://www.w3.org/2000/svg" viewBox="-180 -90 360 180"><title>Natural Earth 5.1.2</title><g fill="#d3e3ec" stroke="#9db6c8" stroke-width="0.22">${svgPaths.join('')}</g></svg>\n`,
);
