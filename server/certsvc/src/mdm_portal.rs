//! The pages for device management (`nxmdm 2`, 2026-12-26) and their JSON
//! twins, over [`crate::mdm_admin`].  Admins and approvers of a hospital
//! read; an admin uploads, withdraws and sets device ids; an independent
//! approver decides.  SOC 2 CC6.1 / CC8.1, HIPAA 164.308(a)(4).

use askama::Template;
use axum::{
    extract::{DefaultBodyLimit, Extension, Form, Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Redirect, Response},
    routing::{get, post},
    Json, Router,
};
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;

use crate::{
    auth::AuthenticatedUser,
    mdm_admin::{self, Change, Decision, DeviceView, MdmError, ProfileView},
    model::{Role, TenantScope},
    portal::{
        check_csrf, csrf_from_headers, database_error, not_found, rbac_error, render, AppState,
        Page,
    },
    rbac, users,
    users_portal::NOT_INDEPENDENT_MESSAGE,
};

/// Room for the other fields of an upload and for form encoding, which can
/// triple `+`, `/` and line ends.
const UPLOAD_LIMIT: usize = 3 * mdm_admin::MAX_UPLOAD_TEXT + 1024;

pub(crate) fn router() -> Router<AppState> {
    let pages = "/portal/tenants/{tenant_id}/devices";
    let api = "/portal/api/tenants/{tenant_id}/devices";
    let limit = || DefaultBodyLimit::max(UPLOAD_LIMIT);
    Router::new()
        .route(pages, get(list_page))
        .route(&format!("{pages}/{{board_id}}"), get(device_page))
        .route(
            &format!("{pages}/{{board_id}}/device-id"),
            post(device_id_form),
        )
        .route(
            &format!("{pages}/{{board_id}}/profiles"),
            post(upload_form).layer(limit()),
        )
        .route(
            &format!("{pages}/{{board_id}}/profiles/{{profile_id}}/{{decision}}"),
            post(decide_form),
        )
        .route(api, get(list_api))
        .route(&format!("{api}/{{board_id}}"), get(device_api))
        .route(
            &format!("{api}/{{board_id}}/device-id"),
            post(device_id_api),
        )
        .route(
            &format!("{api}/{{board_id}}/profiles"),
            post(upload_api).layer(limit()),
        )
        .route(
            &format!("{api}/{{board_id}}/profiles/{{profile_id}}/{{decision}}"),
            post(decide_api),
        )
}

#[derive(Template)]
#[template(path = "devices.html")]
struct ListTemplate {
    page: Page,
    devices: Vec<DeviceView>,
}

#[derive(Template)]
#[template(path = "device.html")]
struct DeviceTemplate {
    page: Page,
    device: DeviceView,
    profiles: Vec<ProfileView>,
    history: Vec<Change>,
    is_admin: bool,
    is_approver: bool,
    /// Uploaders this approver is not independent of.
    blocked: Vec<Uuid>,
}

fn failure(error: MdmError) -> Response {
    let (status, text) = match error {
        MdmError::Forbidden => (StatusCode::FORBIDDEN, "Request is forbidden".to_owned()),
        MdmError::NotIndependent => (StatusCode::FORBIDDEN, NOT_INDEPENDENT_MESSAGE.to_owned()),
        MdmError::NotFound => return not_found(),
        MdmError::Refused(text) => (StatusCode::UNPROCESSABLE_ENTITY, text),
        MdmError::Conflict(text) => (StatusCode::CONFLICT, text.to_owned()),
        MdmError::Database => return database_error(),
    };
    (status, text).into_response()
}

async fn list_page(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
    Path(tenant): Path<Uuid>,
    headers: HeaderMap,
) -> Response {
    let scope = match rbac::require_request_reader(&user, tenant) {
        Ok(scope) => scope,
        Err(error) => return rbac_error(error),
    };
    match mdm_admin::devices(state.pool(), scope).await {
        Ok(devices) => render(ListTemplate {
            page: Page::new("Devices", &user, csrf_from_headers(&headers)),
            devices,
        }),
        Err(_) => database_error(),
    }
}

async fn list_api(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
    Path(tenant): Path<Uuid>,
) -> Response {
    let scope = match rbac::require_request_reader(&user, tenant) {
        Ok(scope) => scope,
        Err(error) => return rbac_error(error),
    };
    match mdm_admin::devices(state.pool(), scope).await {
        Ok(devices) => Json(devices).into_response(),
        Err(_) => database_error(),
    }
}

async fn load(
    state: &AppState,
    scope: TenantScope,
    board: Uuid,
) -> Result<(DeviceView, Vec<ProfileView>, Vec<Change>), Response> {
    let pool = state.pool();
    let device = mdm_admin::device(pool, scope, board)
        .await
        .map_err(|_| database_error())?
        .ok_or_else(not_found)?;
    let profiles = mdm_admin::profiles(pool, scope, board)
        .await
        .map_err(failure)?;
    let history = mdm_admin::history(pool, scope, board)
        .await
        .map_err(|_| database_error())?;
    Ok((device, profiles, history))
}

async fn device_page(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
    Path((tenant, board)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
) -> Response {
    let scope = match rbac::require_request_reader(&user, tenant) {
        Ok(scope) => scope,
        Err(error) => return rbac_error(error),
    };
    let (device, profiles, history) = match load(&state, scope, board).await {
        Ok(parts) => parts,
        Err(response) => return response,
    };
    let is_approver = user.role == Role::HospitalApprover;
    let mut blocked = Vec::new();
    if is_approver {
        let uploaders: Vec<_> = profiles
            .iter()
            .filter(|profile| profile.is_pending())
            .map(|profile| profile.uploaded_by)
            .collect();
        blocked = match users::not_independent_of(state.pool(), user.id, &uploaders).await {
            Ok(blocked) => blocked,
            Err(_) => return database_error(),
        };
    }
    render(DeviceTemplate {
        page: Page::new("Device", &user, csrf_from_headers(&headers)),
        device,
        profiles,
        history,
        is_admin: user.role == Role::HospitalAdmin,
        is_approver,
        blocked,
    })
}

async fn device_api(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
    Path((tenant, board)): Path<(Uuid, Uuid)>,
) -> Response {
    let scope = match rbac::require_request_reader(&user, tenant) {
        Ok(scope) => scope,
        Err(error) => return rbac_error(error),
    };
    match load(&state, scope, board).await {
        Ok((device, profiles, history)) => Json(json!({
            "device": device,
            "profiles": profiles,
            "history": history,
        }))
        .into_response(),
        Err(response) => response,
    }
}

/// Role first, then the CSRF token, then the change.
async fn allowed(
    state: &AppState,
    user: &AuthenticatedUser,
    headers: &HeaderMap,
    tenant: Uuid,
    role: Role,
    csrf: &str,
) -> Result<TenantScope, Response> {
    let scope = rbac::require_tenant_role(user, tenant, role).map_err(rbac_error)?;
    check_csrf(state, user, headers, csrf).await?;
    Ok(scope)
}

fn to_device(tenant: Uuid, board: Uuid) -> Response {
    Redirect::to(&format!("/portal/tenants/{tenant}/devices/{board}")).into_response()
}

#[derive(Deserialize)]
struct DeviceIdInput {
    #[serde(default)]
    csrf_token: String,
    /// Empty: the board is not managed.
    #[serde(default)]
    device_id: String,
}

async fn set_device_id(
    state: &AppState,
    user: &AuthenticatedUser,
    headers: &HeaderMap,
    (tenant, board): (Uuid, Uuid),
    input: &DeviceIdInput,
) -> Result<(), Response> {
    let admin = Role::HospitalAdmin;
    let scope = allowed(state, user, headers, tenant, admin, &input.csrf_token).await?;
    let id = input.device_id.trim();
    let id = (!id.is_empty()).then_some(id);
    mdm_admin::set_device_id(state.pool(), scope, user.id, board, id)
        .await
        .map_err(failure)
}

async fn device_id_form(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
    Path((tenant, board)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    Form(input): Form<DeviceIdInput>,
) -> Response {
    match set_device_id(&state, &user, &headers, (tenant, board), &input).await {
        Ok(()) => to_device(tenant, board),
        Err(response) => response,
    }
}

async fn device_id_api(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
    Path((tenant, board)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    Json(input): Json<DeviceIdInput>,
) -> Response {
    match set_device_id(&state, &user, &headers, (tenant, board), &input).await {
        Ok(()) => {
            Json(json!({ "board_id": board, "device_id": input.device_id.trim() })).into_response()
        }
        Err(response) => response,
    }
}

#[derive(Deserialize)]
struct UploadInput {
    #[serde(default)]
    csrf_token: String,
    profile: String,
}

async fn upload(
    state: &AppState,
    user: &AuthenticatedUser,
    headers: &HeaderMap,
    (tenant, board): (Uuid, Uuid),
    input: &UploadInput,
) -> Result<Uuid, Response> {
    let admin = Role::HospitalAdmin;
    let scope = allowed(state, user, headers, tenant, admin, &input.csrf_token).await?;
    mdm_admin::upload(state.pool(), scope, user.id, board, &input.profile)
        .await
        .map_err(failure)
}

async fn upload_form(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
    Path((tenant, board)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    Form(input): Form<UploadInput>,
) -> Response {
    match upload(&state, &user, &headers, (tenant, board), &input).await {
        Ok(_) => to_device(tenant, board),
        Err(response) => response,
    }
}

async fn upload_api(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
    Path((tenant, board)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    Json(input): Json<UploadInput>,
) -> Response {
    match upload(&state, &user, &headers, (tenant, board), &input).await {
        Ok(id) => (
            StatusCode::CREATED,
            Json(json!({ "profile_id": id, "status": "pending" })),
        )
            .into_response(),
        Err(response) => response,
    }
}

#[derive(Deserialize)]
struct DecisionInput {
    #[serde(default)]
    csrf_token: String,
    #[serde(default)]
    reason: String,
}

async fn decide(
    state: &AppState,
    user: &AuthenticatedUser,
    headers: &HeaderMap,
    (tenant, board, profile, word): (Uuid, Uuid, Uuid, String),
    input: &DecisionInput,
) -> Result<&'static str, Response> {
    let decision = Decision::parse(&word).ok_or_else(not_found)?;
    let role = match decision {
        Decision::Withdraw => Role::HospitalAdmin,
        Decision::Approve | Decision::Refuse => Role::HospitalApprover,
    };
    let scope = allowed(state, user, headers, tenant, role, &input.csrf_token).await?;
    mdm_admin::decide(
        state.pool(),
        scope,
        user.id,
        board,
        profile,
        decision,
        &input.reason,
    )
    .await
    .map_err(failure)
}

async fn decide_form(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
    Path(target): Path<(Uuid, Uuid, Uuid, String)>,
    headers: HeaderMap,
    Form(input): Form<DecisionInput>,
) -> Response {
    let (tenant, board) = (target.0, target.1);
    match decide(&state, &user, &headers, target, &input).await {
        Ok(_) => to_device(tenant, board),
        Err(response) => response,
    }
}

async fn decide_api(
    State(state): State<AppState>,
    Extension(user): Extension<AuthenticatedUser>,
    Path(target): Path<(Uuid, Uuid, Uuid, String)>,
    headers: HeaderMap,
    Json(input): Json<DecisionInput>,
) -> Response {
    let profile = target.2;
    match decide(&state, &user, &headers, target, &input).await {
        Ok(status) => Json(json!({ "profile_id": profile, "status": status })).into_response(),
        Err(response) => response,
    }
}
