import { isFiniteNumber, isIconName, isOpaqueHex, isRecord } from '../visuals/base/guards';
import type { CellFormat, CellIconBound, CellIconRule } from './types';

function isIconBound(bound: unknown): bound is CellIconBound {
  if (!isRecord(bound)) {return false;}
  const entries = Object.entries(bound);
  if (entries.length !== 1) {return false;}
  const [[key, value]] = entries;
  return isFiniteNumber(value) && (key === 'value' || (key === 'percent' && value >= 0 && value <= 1));
}

function isIconRule(rule: unknown): rule is CellIconRule {
  if (!isRecord(rule) || !isIconName(rule.icon)) {return false;}
  let low = 0;
  let high = 0;
  for (const [key, bound] of Object.entries(rule)) {
    if (key === 'icon') {continue;}
    if ((key === 'gt' || key === 'gte' ? ++low : key === 'lt' || key === 'lte' ? ++high : 2) > 1 || !isIconBound(bound)) {return false;}
  }
  return low + high > 0;
}

function validRule([kind, rule]: [string, unknown]): boolean {
  if (!isRecord(rule)) {return false;}
  if (kind === 'icons') {
    return Object.keys(rule).length === 2
      && (rule.layout === 'before' || rule.layout === 'after' || rule.layout === 'only')
      && Array.isArray(rule.rules) && rule.rules.length > 0 && rule.rules.length <= 16
      && rule.rules.every(isIconRule);
  }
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
