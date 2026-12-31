const COPY = {
  en: {
    sourcePowerBi: 'Power BI (DAX)',
    sourceTableau: 'Tableau',
    mappingsPowerBi: 'Power BI DAX expressions and filters translated into DataVIZ semantic references.',
    mappingsTableau: 'Tableau calculated fields and filters translated into DataVIZ semantic references.',
    total: 'Selected total',
    records: 'Category breakdown',
    empty: 'No data for the selected filter.',
    metric: 'Metric',
    field: 'Field',
    filter: 'Filter',
    unavailable: 'The interactive migration example could not be loaded.',
  },
  es: {
    sourcePowerBi: 'Power BI (DAX)',
    sourceTableau: 'Tableau',
    mappingsPowerBi: 'Medidas DAX y filtros de Power BI traducidos a referencias semánticas de DataVIZ.',
    mappingsTableau: 'Campos calculados y filtros de Tableau traducidos a referencias semánticas de DataVIZ.',
    total: 'Total seleccionado',
    records: 'Desglose por categoría',
    empty: 'Sin datos para el filtro seleccionado.',
    metric: 'Métrica',
    field: 'Campo',
    filter: 'Filtro',
    unavailable: 'No se pudo cargar el ejemplo interactivo de migración.',
  },
};

const ARROW_SVG = '<svg class="migration-table-arrow" viewBox="0 0 20 20" fill="none" aria-hidden="true"><path d="M4 10h11m-4-4 4 4-4 4" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"/></svg>';

function escapeHtml(value) {
  return String(value)
    .replaceAll('&', '&amp;')
    .replaceAll('<', '&lt;')
    .replaceAll('>', '&gt;')
    .replaceAll('"', '&quot;');
}

function clampZoom(value) {
  return Math.min(200, Math.max(30, Math.round(value)));
}

function niceStep(max) {
  if (max <= 0) return 1;
  const rough = max / 4;
  const pow = 10 ** Math.floor(Math.log10(rough));
  const norm = rough / pow;
  const mult = norm <= 1 ? 1 : norm <= 2 ? 2 : norm <= 2.5 ? 2.5 : norm <= 5 ? 5 : 10;
  return mult * pow;
}

function formatAxisTick(value, currency) {
  const prefix = currency ? '$' : '';
  if (Math.abs(value) >= 1000) {
    const k = value / 1000;
    return `${prefix}${Number.isInteger(k) ? k : k.toFixed(1)}K`;
  }
  return `${prefix}${value}`;
}

function renderBarSvg(labels, values, formatter, emptyLabel, compact) {
  if (!labels.length) {
    return `<div class="migration-chart-empty">${escapeHtml(emptyLabel)}</div>`;
  }
  const width = compact ? 420 : 980;
  const height = compact ? 210 : 310;
  const padLeft = compact ? 76 : 110;
  const padRight = compact ? 64 : 92;
  const padTop = compact ? 10 : 16;
  const padBottom = compact ? 32 : 40;
  const fontSize = compact ? 13 : 15;
  const tickFont = compact ? 11 : 14;
  const plotW = width - padLeft - padRight;
  const plotH = height - padTop - padBottom;
  const rawMax = Math.max(1, ...values.map((v) => Math.abs(v)));
  const step = niceStep(rawMax);
  const axisMax = Math.ceil(rawMax / step) * step;
  const ticks = [];
  for (let v = 0; v <= axisMax + 0.001; v += step) {
    ticks.push(Math.round(v));
  }
  const rowGap = plotH / labels.length;
  const barH = Math.min(compact ? 30 : 44, rowGap * 0.56);

  const gridLines = ticks.map((tick) => {
    const x = padLeft + (tick / axisMax) * plotW;
    return `<line x1="${x.toFixed(1)}" y1="${padTop}" x2="${x.toFixed(1)}" y2="${height - padBottom}" stroke="#e2e8f0" stroke-dasharray="4 4"/>`
      + `<text x="${x.toFixed(1)}" y="${height - 10}" text-anchor="middle" fill="#64748b" font-size="${tickFont}">${escapeHtml(formatAxisTick(tick, true))}</text>`;
  }).join('');

  const bars = labels.map((label, idx) => {
    const value = Number(values[idx] ?? 0);
    const cy = padTop + rowGap * idx + rowGap / 2;
    const y = cy - barH / 2;
    const barW = Math.max(2, (Math.abs(value) / axisMax) * plotW);
    return `<text x="${padLeft - 10}" y="${(cy + 4).toFixed(1)}" text-anchor="end" fill="#475569" font-size="${fontSize}">${escapeHtml(label)}</text>`
      + `<rect x="${padLeft}" y="${y.toFixed(1)}" width="${barW.toFixed(1)}" height="${barH.toFixed(1)}" rx="4" fill="#1b75bc"/>`
      + `<text x="${(padLeft + barW + 8).toFixed(1)}" y="${(cy + 4).toFixed(1)}" fill="#334155" font-size="${fontSize}" font-weight="600">$${escapeHtml(formatter.format(value))}</text>`;
  }).join('');

  return `<svg class="migration-chart-svg" viewBox="0 0 ${width} ${height}" role="img" aria-label="${escapeHtml(labels.map((l, i) => `${l}: ${formatter.format(values[i] ?? 0)}`).join(', '))}">`
    + `${gridLines}`
    + `<line x1="${padLeft}" y1="${padTop}" x2="${padLeft}" y2="${height - padBottom}" stroke="#cbd5e1"/>`
    + `<line x1="${padLeft}" y1="${height - padBottom}" x2="${width - padRight}" y2="${height - padBottom}" stroke="#cbd5e1"/>`
    + `${bars}`
    + `</svg>`;
}

function renderLineSvg(labels, values, formatter, emptyLabel, compact) {
  if (!labels.length) {
    return `<div class="migration-chart-empty">${escapeHtml(emptyLabel)}</div>`;
  }
  const width = compact ? 420 : 980;
  const height = compact ? 210 : 310;
  const padLeft = compact ? 54 : 84;
  const padRight = compact ? 32 : 56;
  const padTop = compact ? 26 : 34;
  const padBottom = compact ? 36 : 46;
  const fontSize = compact ? 12 : 15;
  const tickFont = compact ? 11 : 14;
  const plotW = width - padLeft - padRight;
  const plotH = height - padTop - padBottom;
  const rawMax = Math.max(1, ...values.map((v) => Math.abs(v)));
  const step = niceStep(rawMax);
  const axisMax = Math.ceil(rawMax / step) * step;
  const ticks = [];
  for (let v = 0; v <= axisMax + 0.001; v += step) {
    ticks.push(Math.round(v));
  }

  const gridLines = ticks.map((tick) => {
    const y = height - padBottom - (tick / axisMax) * plotH;
    return `<line x1="${padLeft}" y1="${y.toFixed(1)}" x2="${width - padRight}" y2="${y.toFixed(1)}" stroke="#e2e8f0" stroke-dasharray="4 4"/>`
      + `<text x="${padLeft - 8}" y="${(y + 4).toFixed(1)}" text-anchor="end" fill="#64748b" font-size="${tickFont}">${escapeHtml(formatAxisTick(tick, true))}</text>`;
  }).join('');

  const points = labels.map((label, idx) => {
    const x = labels.length === 1 ? padLeft + plotW / 2 : padLeft + (idx / (labels.length - 1)) * plotW;
    const value = Number(values[idx] ?? 0);
    const y = height - padBottom - (Math.max(0, value) / axisMax) * plotH;
    return { label, value, x, y };
  });

  const polyline = points.map((p) => `${p.x.toFixed(1)},${p.y.toFixed(1)}`).join(' ');
  const area = `${padLeft},${height - padBottom} ${polyline} ${points[points.length - 1].x.toFixed(1)},${height - padBottom}`;

  const markers = points.map((p) => (
    `<circle cx="${p.x.toFixed(1)}" cy="${p.y.toFixed(1)}" r="${compact ? 4.5 : 6}" fill="#1b75bc" stroke="#ffffff" stroke-width="2"/>`
    + `<text x="${p.x.toFixed(1)}" y="${(p.y - 11).toFixed(1)}" text-anchor="middle" fill="#1e293b" font-size="${fontSize}" font-weight="600">$${escapeHtml(formatter.format(p.value))}</text>`
    + `<text x="${p.x.toFixed(1)}" y="${height - 12}" text-anchor="middle" fill="#475569" font-size="${fontSize}">${escapeHtml(p.label)}</text>`
  )).join('');

  return `<svg class="migration-chart-svg" viewBox="0 0 ${width} ${height}" role="img" aria-label="${escapeHtml(points.map((p) => `${p.label}: ${formatter.format(p.value)}`).join(', '))}">`
    + `${gridLines}`
    + `<line x1="${padLeft}" y1="${height - padBottom}" x2="${width - padRight}" y2="${height - padBottom}" stroke="#cbd5e1"/>`
    + `<polygon points="${area}" fill="rgba(27, 117, 188, 0.08)"/>`
    + `<polyline points="${polyline}" fill="none" stroke="#1b75bc" stroke-width="${compact ? 2.8 : 3.5}" stroke-linecap="round" stroke-linejoin="round"/>`
    + `${markers}`
    + `</svg>`;
}

function renderVisualHtml(visual, result, formatter, emptyLabel, compact) {
  const roles = visual.data_roles || {};
  if (visual.kind === 'kpi') {
    const key = roles.value || roles.label || roles.y_axis || Object.keys(result || {})[0];
    const raw = key && result ? result[key] : null;
    const text = typeof raw === 'number' && Number.isFinite(raw) ? formatter.format(raw) : '—';
    return `<div class="migration-kpi-card" role="figure" aria-label="${escapeHtml(`${visual.title}: ${text}`)}">`
      + `<p class="migration-kpi-title">${escapeHtml(visual.title)}</p>`
      + `<p class="migration-kpi-value">${escapeHtml(text)}</p>`
      + `</div>`;
  }
  if (visual.kind === 'bar') {
    const catKey = Object.values(roles).find((ref) => ref.startsWith('field:'));
    const valKey = Object.values(roles).find((ref) => ref.startsWith('measure:'));
    const categories = Array.isArray(result?.[catKey]) ? result[catKey] : [];
    const values = Array.isArray(result?.[valKey]) ? result[valKey] : [];
    return `<div class="migration-chart-card">`
      + `<h4 class="migration-chart-title">${escapeHtml(visual.title)}</h4>`
      + `${renderBarSvg(categories, values, formatter, emptyLabel, compact)}`
      + `</div>`;
  }
  if (visual.kind === 'line') {
    const xKey = Object.values(roles).find((ref) => ref.startsWith('field:'));
    const yKey = Object.values(roles).find((ref) => ref.startsWith('measure:'));
    const labels = Array.isArray(result?.[xKey]) ? result[xKey] : [];
    const values = Array.isArray(result?.[yKey]) ? result[yKey] : [];
    return `<div class="migration-chart-card">`
      + `<h4 class="migration-chart-title">${escapeHtml(visual.title)}</h4>`
      + `${renderLineSvg(labels, values, formatter, emptyLabel, compact)}`
      + `</div>`;
  }
  return '';
}

function validateArtifact(data) {
  if (!data || typeof data !== 'object' || data.schema_version !== 'migration-showcase/1' || !Array.isArray(data.examples)) {
    throw new Error('Invalid showcase artifact');
  }
  const hasPowerBi = data.examples.some((e) => e.id === 'power-bi');
  const hasTableau = data.examples.some((e) => e.id === 'tableau');
  if (!hasPowerBi || !hasTableau) {
    throw new Error('Missing showcase examples');
  }
  return data;
}

async function init() {
  const root = document.querySelector('[data-migration-demo]');
  if (!root) return;
  const lang = root.dataset.lang === 'es' ? 'es' : 'en';
  const t = COPY[lang];
  const formatter = new Intl.NumberFormat(lang === 'es' ? 'es-CL' : 'en-US');

  let data;
  try {
    const response = await fetch('/assets/migration-showcase.json', { credentials: 'omit' });
    if (!response.ok) throw new Error('HTTP error');
    data = validateArtifact(await response.json());
  } catch {
    const status = root.querySelector('[data-demo-status]');
    if (status) {
      status.textContent = t.unavailable;
      status.hidden = false;
    }
    return;
  }

  const state = {
    source: 'power-bi',
    pageId: '',
    filter: '',
    focus: false,
    zoom: 62,
    fit: true,
    stacked: false,
  };

  const els = {
    sourceButtons: [...root.querySelectorAll('[data-source]')],
    pageSelect: root.querySelector('#migration-page'),
    regionSelect: root.querySelector('#migration-region'),
    regionLabel: root.querySelector('[data-region-label]'),
    resetBtn: root.querySelector('[data-reset]'),
    viewButtons: [...root.querySelectorAll('[data-view]')],
    comparison: root.querySelector('[data-comparison]'),
    sourcePanel: root.querySelector('[data-source-panel]'),
    sourceHeading: root.querySelector('#migration-source-heading'),
    sourceFormat: root.querySelector('[data-source-format]'),
    sourceMenubar: root.querySelector('[data-source-menubar]'),
    sourceSheetTitle: root.querySelector('[data-source-sheet-title]'),
    sourceSelection: root.querySelector('[data-source-selection]'),
    sourceTotal: root.querySelector('[data-source-total]'),
    sourceRows: root.querySelector('[data-source-rows]'),
    sourcePage: root.querySelector('[data-source-page]'),
    zoomBox: root.querySelector('[data-zoom]'),
    zoomViewport: root.querySelector('[data-zoom-viewport]'),
    zoomSize: root.querySelector('[data-zoom-size]'),
    zoomContent: root.querySelector('[data-zoom-content]'),
    canvas: root.querySelector('[data-canvas]'),
    zoomFit: root.querySelector('[data-zoom-fit]'),
    zoomLess: root.querySelector('[data-zoom-less]'),
    zoomRange: root.querySelector('[data-zoom-range]'),
    zoomMore: root.querySelector('[data-zoom-more]'),
    zoomOutput: root.querySelector('[data-zoom-output]'),
    mappingsLead: document.querySelector('[data-mappings-lead]'),
    mappingsSourceHead: document.querySelector('[data-mappings-source-head]'),
    mappingsBody: document.querySelector('[data-mappings-body]'),
    convertBody: document.querySelector('[data-convert-body]'),
  };

  const tableauExample = data.examples.find((e) => e.id === 'tableau');
  const powerBiExample = data.examples.find((e) => e.id === 'power-bi');
  if (els.convertBody && tableauExample && powerBiExample) {
    const pbiByDest = new Map(powerBiExample.mappings.map((item) => [item.destination, item]));
    els.convertBody.innerHTML = tableauExample.mappings.map((item) => {
      const match = pbiByDest.get(item.destination);
      if (!match) return '';
      return `<tr>`
        + `<th scope="row"><span class="migration-kind-label">${escapeHtml(t[item.kind])}</span><code class="migration-code migration-code--dark-source">${escapeHtml(item.source)}</code></th>`
        + `<td class="migration-arrow-col" aria-hidden="true">${ARROW_SVG}</td>`
        + `<td><code class="migration-code migration-code--dark-dest">${escapeHtml(match.source)}</code></td>`
        + `</tr>`;
    }).join('');
  }

  function currentSlice() {
    const example = data.examples.find((e) => e.id === state.source) || data.examples[0];
    const page = example.pages.find((p) => p.id === state.pageId) || example.pages[0];
    const filter = example.filter.options.find((o) => o.value === state.filter)?.value ?? example.filter.options[0].value;
    const variant = page.variants.find((v) => v.filter === filter) || page.variants[0];
    return { example, page, filter, variant };
  }

  function applyZoomLayout() {
    const { page } = currentSlice();
    const width = page.width || 1120;
    const height = page.height || 680;
    const vp = els.zoomViewport;
    if (!vp) return;
    const vpW = vp.clientWidth;
    const vpH = vp.clientHeight;
    const narrow = vpW > 0 && vpW < 520;
    state.stacked = narrow;
    els.zoomBox.dataset.stacked = String(narrow);
    if (narrow) {
      state.zoom = 100;
    } else if (state.fit && vpW > 32 && vpH > 32) {
      const wScale = (vpW - 32) / width;
      const hScale = (vpH - 32) / height;
      state.zoom = clampZoom(Math.floor(Math.min(wScale, hScale) * 100));
    }
    const scale = state.zoom / 100;
    els.zoomSize.style.width = `${width * scale}px`;
    els.zoomSize.style.height = `${height * scale}px`;
    els.zoomContent.style.width = `${width}px`;
    els.zoomContent.style.transform = narrow ? 'none' : `scale(${scale})`;
    els.zoomRange.value = String(state.zoom);
    els.zoomRange.setAttribute('aria-valuetext', `${state.zoom}%`);
    els.zoomOutput.textContent = `${state.zoom}%`;
    els.zoomLess.disabled = state.zoom <= 30;
    els.zoomMore.disabled = state.zoom >= 200;
  }

  function render() {
    const { example, page, filter, variant } = currentSlice();
    const isPowerBi = example.id === 'power-bi';

    els.sourceButtons.forEach((btn) => {
      btn.setAttribute('aria-pressed', String(btn.dataset.source === state.source));
    });
    els.viewButtons.forEach((btn) => {
      btn.setAttribute('aria-pressed', String((btn.dataset.view === 'focus') === state.focus));
    });

    els.pageSelect.innerHTML = example.pages
      .map((entry) => `<option value="${escapeHtml(entry.id)}">${escapeHtml(entry.title[lang])}</option>`)
      .join('');
    els.pageSelect.value = page.id;

    els.regionLabel.textContent = example.filter.label[lang];
    els.regionSelect.setAttribute('aria-label', example.filter.label[lang]);
    els.regionSelect.innerHTML = example.filter.options
      .map((opt) => `<option value="${escapeHtml(opt.value)}">${escapeHtml(opt.label[lang])}</option>`)
      .join('');
    els.regionSelect.value = filter;
    els.resetBtn.disabled = filter === example.filter.options[0].value;

    els.comparison.classList.toggle('migration-comparison--focus', state.focus);
    els.sourcePanel.hidden = state.focus;
    els.sourcePanel.className = `migration-panel migration-source migration-source--${example.id}`;
    els.sourceHeading.textContent = isPowerBi ? 'Power BI' : 'Tableau';
    els.sourceFormat.textContent = isPowerBi ? '.pbip' : '.twb';
    els.sourceMenubar.textContent = example.title[lang];
    els.sourceSheetTitle.textContent = page.title[lang];
    const filterOption = example.filter.options.find((opt) => opt.value === filter);
    els.sourceSelection.innerHTML = `${escapeHtml(example.filter.label[lang])}: <strong>${escapeHtml(filterOption ? filterOption.label[lang] : filter)}</strong>`;

    const values = variant.sourceValues || [];
    const total = values.reduce((sum, item) => sum + item.value, 0);
    els.sourceTotal.textContent = values.length ? formatter.format(total) : '—';
    const maxVal = Math.max(1, ...values.map((item) => Math.abs(item.value)));
    els.sourceRows.innerHTML = values.map((item) => (
      `<tr><th scope="row">${escapeHtml(item.label[lang])}</th>`
      + `<td><span class="migration-source-bar" style="width:${(Math.abs(item.value) / maxVal * 100).toFixed(2)}%"></span>`
      + `<span>${escapeHtml(formatter.format(item.value))}</span></td></tr>`
    )).join('');
    els.sourcePage.textContent = page.title[lang];

    const width = page.width || 1120;
    const height = page.height || 680;
    els.canvas.style.width = `${width}px`;
    els.canvas.style.minHeight = `${height}px`;
    const vpW = els.zoomViewport ? els.zoomViewport.clientWidth : 0;
    const compact = vpW > 0 && vpW < 520;
    els.canvas.innerHTML = variant.runtime.plan.visuals.map((visual) => {
      const g = visual.geometry;
      const hasGeom = g && ['x', 'y', 'width', 'height'].every((k) => Number.isFinite(Number(g[k]))) && g.width > 0 && g.height > 0;
      const style = hasGeom
        ? `position:absolute;left:${Number(g.x)}px;top:${Number(g.y)}px;width:${Number(g.width)}px;height:${Number(g.height)}px;`
        : 'min-height:240px;';
      const res = variant.runtime.results.visuals[visual.name];
      return `<div class="migration-visual" data-visual-kind="${escapeHtml(visual.kind)}" style="${style}">`
        + `${renderVisualHtml(visual, res, formatter, t.empty, compact)}</div>`;
    }).join('');

    if (els.mappingsLead) {
      els.mappingsLead.textContent = isPowerBi ? t.mappingsPowerBi : t.mappingsTableau;
    }
    if (els.mappingsSourceHead) {
      els.mappingsSourceHead.textContent = isPowerBi ? t.sourcePowerBi : t.sourceTableau;
    }
    if (els.mappingsBody) {
      els.mappingsBody.innerHTML = example.mappings.map((mapping) => (
        `<tr>`
        + `<th scope="row"><span class="migration-kind-label">${escapeHtml(t[mapping.kind])}</span><code class="migration-code migration-code--source">${escapeHtml(mapping.source)}</code></th>`
        + `<td class="migration-arrow-col" aria-hidden="true">${ARROW_SVG}</td>`
        + `<td><code class="migration-code migration-code--dest">${escapeHtml(mapping.destination)}</code></td>`
        + `<td class="migration-note-col">${escapeHtml(mapping.note[lang])}</td>`
        + `</tr>`
      )).join('');
    }

    applyZoomLayout();
  }

  els.sourceButtons.forEach((btn) => {
    btn.addEventListener('click', () => {
      state.source = btn.dataset.source === 'tableau' ? 'tableau' : 'power-bi';
      state.pageId = '';
      state.filter = '';
      state.fit = true;
      render();
    });
  });

  els.pageSelect.addEventListener('change', (event) => {
    state.pageId = event.target.value;
    state.fit = true;
    render();
  });

  els.regionSelect.addEventListener('change', (event) => {
    state.filter = event.target.value;
    render();
  });

  els.resetBtn.addEventListener('click', () => {
    const { example } = currentSlice();
    state.filter = example.filter.options[0].value;
    render();
  });

  els.viewButtons.forEach((btn) => {
    btn.addEventListener('click', () => {
      state.focus = btn.dataset.view === 'focus';
      state.fit = true;
      render();
    });
  });

  els.zoomFit.addEventListener('click', () => {
    state.fit = true;
    applyZoomLayout();
    els.zoomViewport.scrollLeft = 0;
    els.zoomViewport.scrollTop = 0;
  });

  els.zoomLess.addEventListener('click', () => {
    state.fit = false;
    state.zoom = clampZoom(state.zoom - 10);
    applyZoomLayout();
  });

  els.zoomMore.addEventListener('click', () => {
    state.fit = false;
    state.zoom = clampZoom(state.zoom + 10);
    applyZoomLayout();
  });

  els.zoomRange.addEventListener('input', (event) => {
    state.fit = false;
    state.zoom = clampZoom(Number(event.target.value));
    applyZoomLayout();
  });

  if (typeof ResizeObserver !== 'undefined') {
    new ResizeObserver(() => {
      const nextStacked = els.zoomViewport.clientWidth > 0 && els.zoomViewport.clientWidth < 520;
      if (nextStacked !== state.stacked) {
        render();
      } else {
        applyZoomLayout();
      }
    }).observe(els.zoomViewport);
  } else {
    window.addEventListener('resize', () => applyZoomLayout());
  }

  render();
}

init();
