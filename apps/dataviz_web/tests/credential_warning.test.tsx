
import { describe, expect, it } from 'vitest';

import { CredentialWarningBanner } from '../src/security/CredentialWarningBanner';
import type { CredentialScanReport } from '../src/runtime/client';
import { render } from '@testing-library/react';

function makeReport(overrides: Partial<CredentialScanReport> = {}): CredentialScanReport {
  return {
    finding_count: 1,
    findings: [
      {
        kind: 'embedded_secret',
        severity: 'high',
        source: 'Data/query.m',
        line: 3,
        message: "Possible embedded credential in field 'password'. The value was redacted.",
      },
    ],
    has_credential_risk: true,
    redaction_count: 1,
    sanitized: true,
    scanned_file_count: 5,
    status: 'warning',
    ...overrides,
  };
}

describe(CredentialWarningBanner, () => {
  it('renders nothing when there is no credential risk', () => {
    const { container } = render(
      <CredentialWarningBanner report={makeReport({ findings: [], has_credential_risk: false })} />,
    );
    expect(container.innerHTML).toBe('');
  });

  it('renders a warning banner when risk is detected', () => {
    const { container, getByText } = render(<CredentialWarningBanner report={makeReport()} />);
    const banner = container.querySelector('.dv-credential-warning');
    expect(banner).toBeTruthy();
    expect(banner?.dataset.findingCount).toBe('1');
    expect(banner?.dataset.redactionCount).toBe('1');
    expect(getByText(/Posible credencial embebida detectada/i)).toBeTruthy();
  });

  it('warns that embedding credentials is a bad practice', () => {
    const { getByText } = render(<CredentialWarningBanner report={makeReport()} />);
    expect(getByText(/mala práctica de seguridad/i)).toBeTruthy();
  });

  it('never displays the secret value from the finding', () => {
    const { container } = render(<CredentialWarningBanner report={makeReport()} />);
    expect(container.textContent).not.toContain('real-secret');
    expect(container.textContent).not.toContain('hunter2');
  });

  it('shows finding details when expanded', () => {
    const { container } = render(<CredentialWarningBanner report={makeReport()} />);
    const details = container.querySelector('.dv-credential-warning-details');
    expect(details).toBeTruthy();
    const summary = details?.querySelector('summary');
    expect(summary?.textContent).toContain('alta');
  });

  it('handles multiple findings with mixed severities', () => {
    const report = makeReport({
      finding_count: 3,
      findings: [
        { kind: 'embedded_secret', line: 1, message: 'm1', severity: 'high', source: 'a.m' },
        { kind: 'sensitive_field', line: null, message: 'm2', severity: 'high', source: 'b.json' },
        { kind: 'connection_string', line: 5, message: 'm3', severity: 'warning', source: 'c.txt' },
      ],
    });
    const { container } = render(<CredentialWarningBanner report={report} />);
    const findings = container.querySelectorAll('.dv-credential-finding');
    expect(findings).toHaveLength(3);
    const highCount = container.querySelectorAll('.dv-severity-high').length;
    expect(highCount).toBe(2);
  });
});
