import type { AuthController } from '../auth/controller';
import { WorkspaceApi } from '../workspaces/api';

export { findProjectName } from './projectAccess';

export const workspaceApi = (controller: AuthController, apiBaseUrl: string) => new WorkspaceApi({
  apiBaseUrl,
  fetchImpl: controller.fetch,
  getAccessToken: async () => {
    const token = await controller.getAccessToken();
    if (!token) { throw new Error('Sign in required'); }
    return token;
  },
});
