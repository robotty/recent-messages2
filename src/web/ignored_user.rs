use crate::web::auth::UserAuthorization;
use crate::web::{ApiError, WebAppData};
use axum::extract::rejection::JsonRejection;
use axum::{Extension, Json};
use http::StatusCode;
use serde::{Deserialize, Serialize};

#[derive(Serialize)]
pub struct GetUserIgnoredResponse {
    ignored: bool,
}

pub async fn get_user_ignored(
    Extension(authorization): Extension<UserAuthorization>,
    Extension(app_data): Extension<WebAppData>,
) -> Result<Json<GetUserIgnoredResponse>, ApiError> {
    let is_ignored = app_data
        .data_storage
        .is_user_ignored(&authorization.user_id)
        .await
        .map_err(ApiError::GetUserIgnored)?;

    Ok(Json(GetUserIgnoredResponse {
        ignored: is_ignored,
    }))
}

#[derive(Deserialize)]
pub struct SetUserIgnoredBodyOptions {
    ignored: bool,
}

pub async fn set_user_ignored(
    Extension(authorization): Extension<UserAuthorization>,
    Extension(app_data): Extension<WebAppData>,
    options: Result<Json<SetUserIgnoredBodyOptions>, JsonRejection>,
) -> Result<StatusCode, ApiError> {
    let Json(SetUserIgnoredBodyOptions {
        ignored: should_be_ignored,
    }) = options.map_err(|_| ApiError::InvalidPayload)?;

    app_data
        .data_storage
        .set_user_ignored(
            &authorization.user_id,
            &authorization.user_login,
            should_be_ignored,
        )
        .await
        .map_err(ApiError::SetUserIgnored)?;

    app_data.ignored_users.set_ignored(
        &authorization.user_id,
        &authorization.user_login,
        should_be_ignored,
    );

    // 204 No Content, empty body
    Ok(StatusCode::NO_CONTENT)
}
