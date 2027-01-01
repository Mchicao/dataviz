use std::sync::Arc;

use async_trait::async_trait;
use dataviz_service_core::ServiceResult;

#[async_trait]
pub trait TenantDirectory: Send + Sync {
    async fn active_tenants(&self) -> ServiceResult<Vec<String>>;
}

#[derive(Clone)]
pub enum Tenants {
    Listed(Vec<String>),
    Active(Arc<dyn TenantDirectory>),
}

impl Tenants {
    pub fn select(listed: Option<Vec<String>>, directory: Arc<dyn TenantDirectory>) -> Self {
        listed.map_or(Self::Active(directory), Self::Listed)
    }

    pub async fn current(&self) -> ServiceResult<Vec<String>> {
        match self {
            Self::Listed(tenants) => Ok(tenants.clone()),
            Self::Active(directory) => directory.active_tenants().await,
        }
    }
}

impl From<Vec<String>> for Tenants {
    fn from(tenants: Vec<String>) -> Self {
        Self::Listed(tenants)
    }
}
