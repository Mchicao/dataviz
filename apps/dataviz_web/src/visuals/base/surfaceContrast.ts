import { isOpaqueHex } from './guards';
import type { TextStyle, VisualLook } from '../../runtime/types';
import './importedText.css';

export { isOpaqueHex };

export const surfaceAccent = (accent: unknown, dark: boolean) => isOpaqueHex(accent) ? accent : dark ? '#60a5fa' : undefined;

export const isAlphaHex = (value: unknown): value is string => typeof value === 'string' && /^#[0-9a-f]{8}$/i.test(value);

export interface SurfaceRect {
  left: number;
  top: number;
  width: number;
  height: number;
}

interface Surface {
  colors?: (rect: SurfaceRect, page: string) => string;
  id: string;
  picture?: boolean;
  rect: SurfaceRect | null;
  background: unknown;
  figure?: { fill?: string | null; fill_opacity?: number | null } | null;
}

export interface Backdrop {
  color: string;
  known: boolean;
}

export function backdrops(surfaces: Surface[], page = '#ffffff'): Map<string, Backdrop> {
  const result = new Map<string, Backdrop>();
  for (const [index, { id, rect, background }] of surfaces.entries()) {
    if (!rect || isOpaqueHex(background)) {continue;}
    const x = rect.left + rect.width / 2;
    const y = rect.top + rect.height / 2;
    let color = page;
    let known = true;
    for (let i = index - 1; i >= 0; i--) {
      const { colors, rect: box, figure, background: under, picture } = surfaces[i];
      if (!box || x < box.left || x >= box.left + box.width || y < box.top || y >= box.top + box.height) {continue;}
      const fill = (figure?.fill_opacity ?? 1) === 1 ? figure?.fill : undefined;
      const paint = isOpaqueHex(fill) ? fill : under;
      if (isOpaqueHex(paint)) {color = paint; break;}
      if (colors) {color = colors(rect, page);}
      if (picture || figure?.fill || isAlphaHex(under)) {known = false;}
    }
    result.set(id, { color, known });
  }
  return result;
}

export const isVisualBackground = (value: unknown): value is string => (
  value === 'transparent' || isOpaqueHex(value) || isAlphaHex(value)
);

function parseRgb(hex: string): [number, number, number] {
  return [
    Number.parseInt(hex.slice(1, 3), 16),
    Number.parseInt(hex.slice(3, 5), 16),
    Number.parseInt(hex.slice(5, 7), 16),
  ];
}

export function isDarkSurface(background: string | undefined, backdrop = '#ffffff'): boolean {
  const base = isOpaqueHex(backdrop) ? parseRgb(backdrop) : [255, 255, 255];
  let rgb = base;
  if (background && isOpaqueHex(background)) {
    rgb = parseRgb(background);
  } else if (background && isAlphaHex(background)) {
    const fg = parseRgb(background);
    const alpha = Number.parseInt(background.slice(7, 9), 16) / 255;
    rgb = [0, 1, 2].map((i) => fg[i] * alpha + base[i] * (1 - alpha));
  }
  return luminance(rgb) <= 0.22;
}

function luminance(rgb: number[]): number {
  const [r, g, b] = rgb.map((c) => {
    const s = c / 255;
    return s <= 0.03928 ? s / 12.92 : ((s + 0.055) / 1.055) ** 2.4;
  });
  return 0.2126 * r + 0.7152 * g + 0.0722 * b;
}

const contrast = (a: string, b: string) => {
  const [dark, light] = [luminance(parseRgb(a)), luminance(parseRgb(b))].sort((x, y) => x - y);
  return (light + 0.05) / (dark + 0.05);
};

export function importedText(style?: TextStyle, background?: unknown, behind?: Backdrop, look?: VisualLook): Record<string, string> {
  const tokens: Record<string, string> = {};
  if (look?.font_family) {tokens['--pbi-font'] = `"${look.font_family}", "Segoe UI", sans-serif`;}
  if (look?.underline) {tokens['--pbi-line'] = 'underline';}
  if (isOpaqueHex(look?.title_background_color)) {tokens['--pbi-band'] = look.title_background_color;}
  const paper = isOpaqueHex(background) ? background : background === 'transparent' && behind?.known ? behind.color : undefined;
  const isSeen = (color: unknown): color is string => isOpaqueHex(color) && !(isOpaqueHex(paper) && contrast(color, paper) < 1.5);
  if (isSeen(look?.label_color)) {
    for (const name of ['--dv-axis-text', '--dv-text']) {tokens[name] = look.label_color;}
  }
  if (!style) {return tokens;}
  const { text_color: color, font_size_pt: size, bold, italic, text_align: align, vertical_align: vertical } = style;
  if (isSeen(color)) {
    tokens['--pbi-color'] = color;
    if (contrast(color, '#ffffff') < 3) {tokens['--pbi-phone'] = '#172536';}
  }
  if (typeof size === 'number' && size >= 1 && size <= 400) {tokens['--pbi-size'] = `${size}pt`;}
  if (typeof bold === 'boolean') {tokens['--pbi-weight'] = bold ? '700' : '400';}
  if (typeof italic === 'boolean') {tokens['--pbi-style'] = italic ? 'italic' : 'normal';}
  if (align === 'left' || align === 'center' || align === 'right') {tokens['--pbi-align'] = align;}
  if (vertical === 'top' || vertical === 'middle' || vertical === 'bottom') {
    tokens['--pbi-vertical'] = vertical === 'middle' ? 'center' : vertical === 'top' ? 'start' : 'end';
  }
  return tokens;
}

export const DARK_SURFACE_TOKENS: Record<string, string> = {
  '--dv-axis-text': '#cbd5e1',
  '--dv-card-title': '#cbd5e1',
  '--dv-grid': 'rgb(255 255 255 / 16%)',
  '--dv-ink': '#f1f5f9',
  '--dv-row-band': 'rgb(255 255 255 / 6%)',
  '--dv-text': '#f1f5f9',
  color: '#f1f5f9',
};
