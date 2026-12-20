use std::sync::LazyLock;

use crate::ignored_users::ObservedLoginAction;
use crate::web::WebAppData;
use crate::web::error::ApiError;
use axum::response::IntoResponse;
use axum::{body::Body, middleware::Next};
use http::Request;
use regex::Regex;

static RE_AUTHORIZATION_HEADER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new("^Bearer ([0-9a-f]{128})$").unwrap());

pub async fn with_authorization(
    mut req: Request<Body>,
    next: Next,
    app_data: WebAppData,
) -> impl IntoResponse {
    let auth_header = req
        .headers()
        .get(http::header::AUTHORIZATION)
        .map(|header| header.to_str());
    let auth_header = match auth_header {
        Some(Ok(auth_header)) => auth_header,
        Some(Err(_)) => return Err(ApiError::HeaderValueNotUtf8(http::header::AUTHORIZATION)),
        None => return Err(ApiError::MissingHeader(http::header::AUTHORIZATION)),
    };

    let access_token = RE_AUTHORIZATION_HEADER
        .captures(auth_header)
        .ok_or(ApiError::MalformedAuthorizationHeader)?
        .get(1)
        .unwrap()
        .as_str();

    // data storage query ensures token is not totally expired
    let mut authorization = app_data
        .data_storage
        .get_user_authorization(access_token)
        .await
        .map_err(ApiError::QueryAccessToken)?
        .ok_or(ApiError::Unauthorized)?;

    // and then this ensures that the user has not revoked the connection from the Twitch side
    let pre_validation_auth = authorization.clone();
    authorization
        .validate_still_valid(
            &app_data.config.web.twitch_api_credentials,
            app_data.config.web.recheck_twitch_auth_after,
        )
        .await?;

    if pre_validation_auth != authorization {
        app_data
            .data_storage
            .update_user_authorization(&authorization)
            .await
            .map_err(ApiError::UpdateUserAuthorization)?;
    }

    // Reconcile cached/stored login across Twitch renames or login reassignments so
    // login-only matching (CLEARMSG and reply-thread-parent-user-login) stays accurate.
    let login_action = app_data
        .ignored_users
        .observe_user_login(&authorization.user_id, &authorization.user_login);
    if login_action != ObservedLoginAction::NoChange
        && let Err(e) = app_data
            .data_storage
            .apply_observed_login_action(&login_action)
            .await
    {
        tracing::error!("Failed to reconcile ignored user login in DB: {}", e);
    }

    req.extensions_mut().insert(authorization);

    Ok(next.run(req).await)
}
