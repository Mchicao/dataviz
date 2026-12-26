import { tr } from '../uiText';

const INTERNAL_NAME = /^(?:Calculation_\d{6,}|(?:federated|sqlproxy|textscan|excel-direct|hyper)\.[a-z0-9]{12,})$/;

export function modelLabel(item: { readonly name: string; readonly description?: string }): string {
  if (!INTERNAL_NAME.test(item.name)) {return item.name;}
  const caption = item.description?.trim();
  if (caption && caption.length <= 120 && !caption.includes('\n')) {return caption;}
  return item.name.startsWith('Calculation_') ? item.name : tr('Fuente de datos', 'Data source');
}

export function documentLabel(title: string, projectName?: string): string {
  if (projectName) {return projectName;}
  return title === 'source' ? tr('Proyecto', 'Project') : title.replaceAll('_', ' ');
}
