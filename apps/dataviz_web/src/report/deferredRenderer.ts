export const defaultRenderer = undefined;
export const loadReportRenderer = async () => (await import('./renderer')).default;
