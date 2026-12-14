//! Authentication & Hosted account routes (`/api/auth/*`, `/api/account/*`).

use crate::account_mail::issue_link;
use crate::app::{ClientIp, WebState};
use crate::auth::{SESSION_COOKIE, hash_password, verify_password};
use crate::db::{random_token_b64url, sha256_hex};
use crate::error::{ServerError, ServerResult};
use crate::gateway::GatewayAccounts;
use crate::loopback::parse_cookies;
use crate::signed::now_ms;
use axum::extract::State;
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch, post};
use axum::{Extension, Json, Router};
use outpost_protocol::auth::AccountUser;
use outpost_protocol::error::ErrorCode;
use outpost_protocol::target::DeploymentMode;
use outpost_protocol::validate::{is_base64url_43, is_valid_name};
use serde::Deserialize;
use serde_json::{json, Value};
use std::net::IpAddr;
use uuid::Uuid;

pub(crate) fn account_routes(gateway: Option<GatewayAccounts>) -> Router<WebState> {
    let mut routes = Router::new()
        .route("/api/auth/session", get(get_session))
        .route("/api/auth/login", post(login))
        .route("/api/auth/logout", post(logout))
        .route("/api/account/profile", patch(update_profile))
        .route("/api/account/password", post(change_password));
    if gateway.as_ref().is_none_or(|g| g.signup_open) {
        routes = routes
            .route("/api/auth/signup", post(signup))
            .route("/api/auth/resend-verification", post(resend_verification))
            .route("/api/auth/verify-email", post(verify_email));
    }
    if gateway.as_ref().is_none_or(|g| g.recovery) {
        routes = routes
            .route("/api/auth/forgot-password", post(forgot_password))
            .route("/api/auth/reset-password", post(reset_password));
    }
    match gateway {
        Some(accounts) => routes.layer(Extension(accounts)),
        None => routes.route("/api/account/ssh-key", get(get_ssh_key)),
    }
}

pub(crate) fn normalize_email(raw: &str) -> ServerResult<String> {
    let trimmed = raw.trim().to_ascii_lowercase();
    if trimmed.len() < 3 || trimmed.len() > 254 || trimmed.contains(char::is_whitespace) {
        return Err(ServerError::bad_request("Enter a valid email address."));
    }
    let Some((local, domain)) = trimmed.split_once('@') else {
        return Err(ServerError::bad_request("Enter a valid email address."));
    };
    if local.is_empty() || domain.is_empty() || !domain.contains('.') || domain.contains('@') {
        return Err(ServerError::bad_request("Enter a valid email address."));
    }
    Ok(trimmed)
}

fn normalize_name(raw: &str) -> ServerResult<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ServerError::bad_request("Name is required."));
    }
    if !is_valid_name(trimmed) {
        return Err(ServerError::bad_request(
            "Name must be between 1 and 80 characters.",
        ));
    }
    Ok(trimmed.to_owned())
}

fn check_new_password(pw: &str) -> ServerResult<()> {
    if pw.len() < 8 || pw.len() > 1024 {
        return Err(ServerError::bad_request(
            "Password must be between 8 and 1024 characters.",
        ));
    }
    Ok(())
}

fn check_non_empty_password(pw: &str) -> ServerResult<()> {
    if pw.is_empty() || pw.len() > 1024 {
        return Err(ServerError::bad_request("Password is required."));
    }
    Ok(())
}

fn check_token(tok: &str) -> ServerResult<()> {
    if !is_base64url_43(tok) {
        return Err(ServerError::bad_request("Invalid token."));
    }
    Ok(())
}

fn rate_limit_auth(
    state: &WebState,
    action: &str,
    ip: IpAddr,
    email: Option<&str>,
) -> ServerResult<()> {
    let ip_limit = if action == "login" { 50 } else { 20 };
    state.auth_limits.consume(&format!("{action}:ip:{ip}"), ip_limit)?;
    if let Some(em) = email {
        let em_limit = if action == "login" { 10 } else { 5 };
        state.auth_limits.consume(
            &format!("{action}:email:{}", em.trim().to_ascii_lowercase()),
            em_limit,
        )?;
    }
    Ok(())
}

fn set_session_cookie(headers: &mut HeaderMap, token: &str, secure: bool) {
    let sec = if secure { "; Secure" } else { "" };
    let val = format!(
        "{SESSION_COOKIE}={token}; Path=/; HttpOnly; SameSite=Lax; Max-Age={}{sec}",
        30 * 24 * 60 * 60
    );
    if let Ok(hv) = HeaderValue::from_str(&val) {
        headers.append(header::SET_COOKIE, hv);
    }
}

fn clear_session_cookie(headers: &mut HeaderMap, secure: bool) {
    let sec = if secure { "; Secure" } else { "" };
    let val = format!(
        "{SESSION_COOKIE}=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0{sec}"
    );
    if let Ok(hv) = HeaderValue::from_str(&val) {
        headers.append(header::SET_COOKIE, hv);
    }
}

async fn issue_web_cookie(
    state: &WebState,
    user: &AccountUser,
    headers: &mut HeaderMap,
) -> ServerResult<()> {
    if user.email_verified_at.is_none() {
        return Err(ServerError::forbidden("Verify your email before signing in."));
    }
    let token = random_token_b64url();
    let id = Uuid::new_v4().to_string();
    let expires_at = now_ms() + 30 * 24 * 60 * 60_000;
    state
        .deployment
        .db
        .insert_web_session(id, sha256_hex(token.as_bytes()), user.id.clone(), expires_at)
        .await?;
    let secure = state
        .deployment
        .hosted()
        .is_some_and(|h| h.public_url.scheme() == "https");
    set_session_cookie(headers, &token, secure);
    Ok(())
}

async fn get_session(
    State(state): State<WebState>,
    headers: HeaderMap,
    gateway: Option<Extension<GatewayAccounts>>,
) -> Response {
    let user = state.deployment.session_user_from_headers(&headers).await;
    state.respond(user.map(|user| {
        let mut session = json!({ "mode": state.deployment.mode(), "user": user });
        if let Some(Extension(accounts)) = gateway {
            session["gateway"] = accounts.info(user.as_ref().map(|u| u.id.as_str()));
        }
        Json(session)
    }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SignupBody {
    email: String,
    name: String,
    password: String,
}

async fn signup(
    State(state): State<WebState>,
    ClientIp(ip): ClientIp,
    Json(body): Json<SignupBody>,
) -> Response {
    let res: ServerResult<(StatusCode, Json<Value>)> = async {
        let hosted = state.deployment.hosted().ok_or_else(|| ServerError::not_found("Not found"))?;
        rate_limit_auth(&state, "signup", ip, Some(&body.email))?;
        let email = normalize_email(&body.email)?;
        let name = normalize_name(&body.name)?;
        check_new_password(&body.password)?;
        let hash = hash_password(&body.password).await?;
        let user = state.deployment.db.create_user(email.clone(), name, hash).await?;
        let link = issue_link(&state.deployment, &user, "verify").await?;
        let (delivered, dev_url) = match &hosted.mailer {
            Some(mailer) => (mailer.send(&link).await.is_ok(), None),
            None => (true, Some(link.link)),
        };
        let message = if delivered {
            "Account created. Check your email to verify it before signing in."
        } else {
            "Account created, but the verification email could not be delivered. Try resending it later."
        };
        let mut resp = json!({ "email": email, "message": message });
        if let Some(u) = dev_url {
            resp["devUrl"] = Value::String(u);
        }
        Ok((StatusCode::CREATED, Json(resp)))
    }
    .await;
    state.respond(res)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct LoginBody {
    email: String,
    password: String,
    new_password: Option<String>,
}

async fn login(
    State(state): State<WebState>,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Json(body): Json<LoginBody>,
) -> Response {
    let res: ServerResult<Response> = async {
        let hosted = state
            .deployment
            .hosted()
            .ok_or_else(|| ServerError::not_found("Not found"))?;
        rate_limit_auth(&state, "login", ip, Some(&body.email))?;
        let email = normalize_email(&body.email)?;
        check_non_empty_password(&body.password)?;

        let user = state.deployment.db.user_by_email(email).await?;
        let hash_to_check = user
            .as_ref()
            .map(|u| u.password_hash.as_str())
            .unwrap_or(&hosted.dummy_password_hash);
        // A temporary credential can only authorize replacing itself. No login
        // cookie or reset link is issued until the atomic password change.
        let temporary = hash_to_check
            .strip_prefix("temporary$")
            .and_then(|v| v.split_once('$'));
        let valid = verify_password(
            &body.password,
            temporary.map_or(hash_to_check, |(_, hash)| hash),
        )
        .await?;
        let Some(user) = user.as_ref() else {
            return Err(ServerError::unauthorized("Invalid email or password."));
        };
        if !valid
            || temporary
                .is_some_and(|(until, _)| until.parse::<i64>().unwrap_or_default() <= now_ms())
        {
            return Err(ServerError::unauthorized("Invalid email or password."));
        }
        // Re-check password_hash did not rotate concurrently.
        let latest = state.deployment.db.user_by_id(user.user.id.clone()).await?;
        if latest.as_ref().map(|u| u.password_hash.as_str()) != Some(user.password_hash.as_str()) {
            return Err(ServerError::unauthorized("Invalid email or password."));
        }
        let safe_user = latest.unwrap().user;
        if safe_user.email_verified_at.is_none() {
            return Err(
                ServerError::forbidden("Verify your email before signing in.")
                    .with_code(ErrorCode::EmailNotVerified),
            );
        }

        if temporary.is_some() {
            let Some(password) = body.new_password else {
                return Ok(Json(json!({"passwordChangeRequired":true})).into_response());
            };
            check_new_password(&password)?;
            if password == body.password {
                return Err(ServerError::bad_request("Choose a different password."));
            }
            let hash = hash_password(&password).await?;
            state
                .deployment
                .db
                .change_password(safe_user.id.clone(), hash, user.password_hash.clone())
                .await?;
        } else if body.new_password.is_some() {
            return Err(ServerError::bad_request(
                "Sign in again before changing your password.",
            ));
        }

        if let Some(old_tok) = parse_cookies(&headers).get(SESSION_COOKIE)
            && !old_tok.is_empty()
        {
            let _ = state
                .deployment
                .db
                .revoke_web_session(sha256_hex(old_tok.as_bytes()))
                .await;
        }
        let mut resp_headers = HeaderMap::new();
        issue_web_cookie(&state, &safe_user, &mut resp_headers).await?;
        Ok((resp_headers, Json(json!({ "user": safe_user }))).into_response())
    }
    .await;
    state.respond(res)
}

async fn logout(State(state): State<WebState>, headers: HeaderMap) -> Response {
    let res: ServerResult<Response> = async {
        let hosted = state
            .deployment
            .hosted()
            .ok_or_else(|| ServerError::not_found("Not found"))?;
        if let Some(tok) = parse_cookies(&headers).get(SESSION_COOKIE)
            && !tok.is_empty()
        {
            let _ = state
                .deployment
                .db
                .revoke_web_session(sha256_hex(tok.as_bytes()))
                .await;
        }
        let mut resp_headers = HeaderMap::new();
        clear_session_cookie(&mut resp_headers, hosted.public_url.scheme() == "https");
        Ok((StatusCode::NO_CONTENT, resp_headers).into_response())
    }
    .await;
    state.respond(res)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EmailOnlyBody {
    email: String,
}

async fn resend_verification(
    State(state): State<WebState>,
    ClientIp(ip): ClientIp,
    Json(body): Json<EmailOnlyBody>,
) -> Response {
    let res: ServerResult<Json<Value>> = async {
        if state.deployment.mode() != DeploymentMode::Hosted {
            return Err(ServerError::not_found("Not found"));
        }
        rate_limit_auth(&state, "resend", ip, Some(&body.email))?;
        let email = normalize_email(&body.email)?;
        state.account_mail.enqueue(email, "verify").await?;
        Ok(Json(json!({ "message": "If an unverified account exists, check your email for a verification link." })))
    }
    .await;
    state.respond(res)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TokenOnlyBody {
    token: String,
}

async fn verify_email(
    State(state): State<WebState>,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Json(body): Json<TokenOnlyBody>,
) -> Response {
    let res: ServerResult<Response> = async {
        if state.deployment.mode() != DeploymentMode::Hosted {
            return Err(ServerError::not_found("Not found"));
        }
        rate_limit_auth(&state, "verify", ip, None)?;
        check_token(&body.token)?;
        let user = state
            .deployment
            .db
            .consume_account_token(sha256_hex(body.token.as_bytes()), "verify", None)
            .await?;
        if let Some(old_tok) = parse_cookies(&headers).get(SESSION_COOKIE)
            && !old_tok.is_empty()
        {
            let _ = state
                .deployment
                .db
                .revoke_web_session(sha256_hex(old_tok.as_bytes()))
                .await;
        }
        let mut resp_headers = HeaderMap::new();
        issue_web_cookie(&state, &user, &mut resp_headers).await?;
        Ok((
            resp_headers,
            Json(json!({ "user": user, "message": "Email verified. Your workspace is ready." })),
        )
            .into_response())
    }
    .await;
    state.respond(res)
}

async fn forgot_password(
    State(state): State<WebState>,
    ClientIp(ip): ClientIp,
    Json(body): Json<EmailOnlyBody>,
) -> Response {
    let res: ServerResult<Json<Value>> = async {
        if state.deployment.mode() != DeploymentMode::Hosted {
            return Err(ServerError::not_found("Not found"));
        }
        rate_limit_auth(&state, "forgot", ip, Some(&body.email))?;
        let email = normalize_email(&body.email)?;
        state.account_mail.enqueue(email, "reset").await?;
        Ok(Json(json!({ "message": "If an account exists, check your email for a password reset link." })))
    }
    .await;
    state.respond(res)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ResetPasswordBody {
    token: String,
    password: String,
}

async fn reset_password(
    State(state): State<WebState>,
    ClientIp(ip): ClientIp,
    Json(body): Json<ResetPasswordBody>,
) -> Response {
    let res: ServerResult<Response> = async {
        let hosted = state
            .deployment
            .hosted()
            .ok_or_else(|| ServerError::not_found("Not found"))?;
        rate_limit_auth(&state, "reset", ip, None)?;
        check_token(&body.token)?;
        check_new_password(&body.password)?;
        let new_hash = hash_password(&body.password).await?;
        let _ = state
            .deployment
            .db
            .consume_account_token(sha256_hex(body.token.as_bytes()), "reset", Some(new_hash))
            .await?;
        let mut resp_headers = HeaderMap::new();
        clear_session_cookie(&mut resp_headers, hosted.public_url.scheme() == "https");
        Ok((
            resp_headers,
            Json(json!({ "message": "Password reset. Sign in with your new password." })),
        )
            .into_response())
    }
    .await;
    state.respond(res)
}

async fn get_ssh_key(State(state): State<WebState>, headers: HeaderMap) -> Response {
    let res: ServerResult<Json<Value>> = async {
        let hosted = state
            .deployment
            .hosted()
            .ok_or_else(|| ServerError::not_found("Not found"))?;
        let owner = state.deployment.owner_from_headers(&headers).await?;
        let key = hosted.ssh_keys.public_key(&owner.user_id).await?;
        Ok(Json(serde_json::to_value(key)?))
    }
    .await;
    state.respond(res)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProfileBody {
    name: String,
}

async fn update_profile(
    State(state): State<WebState>,
    headers: HeaderMap,
    Json(body): Json<ProfileBody>,
) -> Response {
    let res: ServerResult<Json<Value>> = async {
        if state.deployment.mode() != DeploymentMode::Hosted {
            return Err(ServerError::not_found("Not found"));
        }
        let owner = state.deployment.owner_from_headers(&headers).await?;
        let name = normalize_name(&body.name)?;
        let user = state.deployment.db.update_user_name(owner.user_id, name).await?;
        Ok(Json(json!({ "user": user })))
    }
    .await;
    state.respond(res)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ChangePasswordBody {
    current_password: String,
    password: String,
}

async fn change_password(
    State(state): State<WebState>,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    Json(body): Json<ChangePasswordBody>,
) -> Response {
    let res: ServerResult<Response> = async {
        let hosted = state
            .deployment
            .hosted()
            .ok_or_else(|| ServerError::not_found("Not found"))?;
        rate_limit_auth(&state, "password", ip, None)?;
        check_non_empty_password(&body.current_password)?;
        check_new_password(&body.password)?;
        let owner = state.deployment.owner_from_headers(&headers).await?;
        let stored = state
            .deployment
            .db
            .user_by_id(owner.user_id.clone())
            .await?
            .ok_or_else(|| ServerError::unauthorized("Sign in to continue."))?;
        if !verify_password(&body.current_password, &stored.password_hash).await? {
            return Err(ServerError::bad_request("Current password is incorrect."));
        }
        let new_hash = hash_password(&body.password).await?;
        // Re-check session still active after scrypt work.
        let _ = state.deployment.owner_from_headers(&headers).await?;
        state
            .deployment
            .db
            .change_password(stored.user.id, new_hash, stored.password_hash)
            .await?;
        let mut resp_headers = HeaderMap::new();
        clear_session_cookie(&mut resp_headers, hosted.public_url.scheme() == "https");
        Ok((
            resp_headers,
            Json(json!({ "message": "Password changed. Sign in again with your new password." })),
        )
            .into_response())
    }
    .await;
    state.respond(res)
}
