import type { ReactNode } from 'react';
import type { VisualChange } from './types';

export function ProposalChange({ kind, children }: { kind: VisualChange['kind']; children: ReactNode }) {
  return <span className={`dv-change dv-change--${kind}`}>
    {kind === 'added' ? '+' : kind === 'removed' ? '−' : '~'} {children}
  </span>;
}
