const getCustomJwtClaims = async ({ token, context, environmentVariables, api }) => {
  const policy = JSON.parse(environmentVariables.DATAVIZ_POLICY);
  const audience = Array.isArray(token.aud) ? token.aud : [token.aud];
  if (audience.length !== 1 || audience[0] !== policy.resource || token.clientId !== policy.clientId) {
    return {};
  }

  const { user, organization } = context;
  if (!organization) {
    return {};
  }
  const deny = () => api.denyAccess('DataVIZ requires a verified organizational grant');
  if (!user || !organization.id || !Array.isArray(user.organizations) ||
      user.organizations.filter(({ id }) => id === organization.id).length !== 1 ||
      !Array.isArray(user.organizationRoles)) {
    return deny();
  }
  const grants = policy.roles.filter(({ id, name }) => user.organizationRoles.some(
    ({ organizationId, roleId, roleName }) =>
      organizationId === organization.id && roleId === id && roleName === name
  ));
  const allowed = new Set(grants.flatMap(({ scopes }) => scopes));
  const scopes = typeof token.scope === 'string' ? token.scope.split(/\s+/).filter(Boolean) : [];
  if (!scopes.length || !scopes.every(scope => allowed.has(scope))) {
    return deny();
  }

  const email = user.primaryEmail;
  if (typeof email !== 'string' || !/^[^@\s]+@[^@\s]+$/.test(email)) {
    return deny();
  }
  const domain = policy.domains[organization.id];
  if (domain && email.split('@')[1].toLowerCase() !== domain) {
    return deny();
  }
  return {
    tenant_id: organization.id,
    roles: grants.map(({ name }) => name),
    email,
    email_verified: true,
  };
};
