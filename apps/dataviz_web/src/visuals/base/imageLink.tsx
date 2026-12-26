import React from 'react';
import type { Scalar } from '../../runtime/types';
import { tr } from '../../uiText';

const WEB_ADDRESS = /^https?:\/\/[^\s/]+\S*$/i;
const IMAGE_FILE = /\.(?:gif|jpe?g|png|svg|webp)(?:\?\S*)?$/i;

export function linkFor(value: Scalar | undefined): React.ReactElement | undefined {
  const address = typeof value === 'string' ? value.trim() : '';
  if (!WEB_ADDRESS.test(address)) {return undefined;}
  const stop = (event: React.SyntheticEvent) => event.stopPropagation();
  return (
    <a href={address} onClick={stop} onKeyDown={stop} rel="noopener noreferrer" target="_blank" title={address}>
      {IMAGE_FILE.test(address) ? tr('Ver imagen', 'View image') : address}
    </a>
  );
}
