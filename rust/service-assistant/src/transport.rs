use std::time::Duration;

use async_trait::async_trait;
use dataviz_service_core::{ServiceError, ServiceResult};
use dataviz_service_insight::agent_tools::{
    CODING_ENDPOINT, MAX_RESPONSE_BYTES, ModelProvider, REQUEST_TIMEOUT_SECONDS, ZaiSettings,
    assistant_error,
};
use reqwest::redirect::Policy;
use reqwest::{Client, ClientBuilder};
use serde_json::Value;

pub struct ZaiTransport {
    http: Client,
    endpoint: String,
}

impl ZaiTransport {
    pub fn new() -> ServiceResult<Self> {
        Self::build(
            Client::builder(),
            CODING_ENDPOINT.to_owned(),
            Duration::from_secs(REQUEST_TIMEOUT_SECONDS),
        )
    }

    pub fn loopback(port: u16, timeout: Duration) -> ServiceResult<Self> {
        Self::build(
            Client::builder().no_proxy(),
            format!("http://127.0.0.1:{port}"),
            timeout,
        )
    }

    fn build(builder: ClientBuilder, endpoint: String, timeout: Duration) -> ServiceResult<Self> {
        let http = builder
            .redirect(Policy::none())
            .timeout(timeout)
            .build()
            .map_err(|_| assistant_error("No se pudo iniciar el cliente de Z.ai.", 500))?;
        Ok(Self { http, endpoint })
    }
}

fn unavailable() -> ServiceError {
    assistant_error(
        "Z.ai no respondió a tiempo o no está disponible. Puedes reintentar.",
        504,
    )
}

fn rejected(status: u16) -> ServiceError {
    let message = match status {
        401 => "Z.ai rechazó la clave. Revisa ZAI_API_KEY en el servidor.".to_owned(),
        403 => "Z.ai denegó el acceso al modelo o a esta integración.".to_owned(),
        429 => "Z.ai alcanzó el límite de cuota o concurrencia. Intenta más tarde.".to_owned(),
        code => format!("Z.ai no completó la solicitud (HTTP {code})."),
    };
    assistant_error(message, 502)
}

#[async_trait]
impl ModelProvider for ZaiTransport {
    async fn complete(&self, settings: &ZaiSettings, payload: &Value) -> ServiceResult<Value> {
        if settings.api_key.is_empty() {
            return Err(assistant_error(
                "Falta ZAI_API_KEY en el .env del servidor.",
                503,
            ));
        }
        let mut response = self
            .http
            .post(format!("{}/chat/completions", self.endpoint))
            .bearer_auth(&settings.api_key)
            .header("Content-Type", "application/json")
            .body(payload.to_string())
            .send()
            .await
            .map_err(|_| unavailable())?;
        if !response.status().is_success() {
            return Err(rejected(response.status().as_u16()));
        }
        let mut raw = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| unavailable())? {
            if raw.len() + chunk.len() > MAX_RESPONSE_BYTES {
                return Err(assistant_error(
                    "La respuesta de Z.ai supera el límite permitido.",
                    502,
                ));
            }
            raw.extend_from_slice(&chunk);
        }
        let result: Value = serde_json::from_slice(&raw)
            .map_err(|_| assistant_error("Z.ai devolvió una respuesta ilegible.", 502))?;
        if !result.is_object() {
            return Err(assistant_error(
                "Z.ai devolvió una respuesta inválida.",
                502,
            ));
        }
        Ok(result)
    }
}
