export const hasUnsavedEdits = (): boolean => !window.dispatchEvent(new Event('beforeunload', { cancelable: true }));
