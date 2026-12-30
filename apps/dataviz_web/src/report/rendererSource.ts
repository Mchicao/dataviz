import renderer from './renderer';

export const defaultRenderer = renderer;
export const loadReportRenderer = () => Promise.resolve(renderer);
