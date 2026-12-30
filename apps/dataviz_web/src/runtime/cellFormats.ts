import { isOpaqueHex, isRecord } from '../visuals/base/guards';
import type { CellFormat } from './types';

function validRule([kind, rule]: [string, unknown]): boolean {
  if (!isRecord(rule)) {return false;}
  const bars = kind === 'bars';
  if (bars ? !isOpaqueHex(rule.positive) : kind !== 'scale' || !isOpaqueHex(rule.min) || !isOpaqueHex(rule.max)) {return false;}
  return Object.entries(rule).every(([key, option]) => key === (bars ? 'reverse' : 'null_as_zero')
    ? option === true || option === false
    : bars ? key === 'positive' || (key === 'negative' && isOpaqueHex(option)) : key === 'min' || key === 'max');
}

export function isCellFormats(value: unknown): value is Readonly<Record<string, CellFormat>> {
  if (!isRecord(value)) {return false;}
  const entries = Object.entries(value);
  return entries.length > 0 && entries.length <= 256 && entries.every(([ref, format]) =>
    /^(field|measure):[^\r\n]+$/.test(ref) && isRecord(format) && Object.keys(format).length > 0 && Object.entries(format).every(validRule));
}
