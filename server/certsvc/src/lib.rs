pub mod audit;
pub mod auth;
pub mod board_api;
pub mod bundles;
pub mod cli;
pub mod config;
pub mod csr;
pub mod db;
pub mod issuance;
pub mod mdm;
pub mod mdm_admin;
pub mod mdm_portal;
pub mod model;
pub mod openbao;
pub mod openbao_auth;
pub mod policy;
pub mod portal;
pub mod privilege;
pub mod rbac;
pub mod scheduler;
pub mod shutdown;
pub mod signer;
pub mod tls;
pub mod user_requests;
pub mod users;
pub mod users_portal;
pub mod zt_clients;
pub mod zt_scopes;

use axum::{extract::State, http::StatusCode, response::Json, routing::get, Router};
use config::Environment;
use serde_json::json;
use sqlx::PgPool;

pub fn app(pool: PgPool) -> Router {
    app_with_environment(pool, Environment::Dev)
}

pub fn app_with_environment(pool: PgPool, environment: Environment) -> Router {
    app_with_state(portal::AppState::new(pool, environment))
}

pub fn app_with_openbao(
    pool: PgPool,
    environment: Environment,
    openbao: openbao::OpenBaoClient,
) -> Router {
    app_with_state(portal::AppState::with_openbao(pool, environment, openbao))
}

/// `/healthz` plus the portal over one `AppState`: the health check shares
/// the state's pool and drain state (`AppState::with_shutdown`).  main.rs
/// builds the state with the trusted proxies
/// (`CERTSVC_TRUSTED_PROXIES`, `auth::client_source`), the sign-in counter
/// key and the process `Shutdown`; serve it with
/// `into_make_service_with_connect_info::<SocketAddr>()`.
pub fn app_with_state(state: portal::AppState) -> Router {
    Router::new()
        .route("/healthz", get(healthz))
        .with_state(Health {
            pool: state.pool().clone(),
            shutdown: state.shutdown().clone(),
        })
        .merge(portal::router(state))
}

#[derive(Clone)]
struct Health {
    pool: PgPool,
    shutdown: shutdown::Shutdown,
}

/// 503 `draining` once a shutdown began (CR-008), so the proxy stops routing
/// new requests here while the drain finishes the running ones.
async fn healthz(State(health): State<Health>) -> (StatusCode, Json<serde_json::Value>) {
    if health.shutdown.is_draining() {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "status": "draining" })),
        );
    }
    match db::healthcheck(&health.pool).await {
        Ok(()) => (StatusCode::OK, Json(json!({ "status": "ok" }))),
        Err(_) => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "status": "unavailable" })),
        ),
    }
}
