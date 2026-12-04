//! Web UI two-factor authentication handlers.
use askama::Template;
use axum::{
    Form,
    extract::State,
    http::StatusCode,
    response::{Html, IntoResponse},
};
use serde::Deserialize;
use std::sync::Arc;

use crate::AppState;
use crate::i18n::I18n;
use crate::service::auth::password::verify_password_async;
use crate::service::auth::totp::TotpManager;
use base::error::AppError;

use super::auth_extractor::WebUser;

/// How long an unverified TOTP setup stays valid. Long enough to scan the
/// QR/secret, short enough that a session that started a setup and walked away
/// does not leave a password-equivalent seed on the account indefinitely (the
/// seed can be read back from the settings page while it is pending).
const PENDING_SETUP_TTL_SECS: i64 = 10 * 60;

/// Whether a pending setup is older than the TTL. Legacy rows predate the
/// timestamp and are left alone rather than expired by guesswork.
fn pending_setup_expired(pending_since: Option<i64>, now: i64) -> bool {
    pending_since.is_some_and(|started| now.saturating_sub(started) > PENDING_SETUP_TTL_SECS)
}

#[derive(Template)]
#[template(path = "settings/two_factor.html")]
pub struct TwoFactorTemplate {
    pub urls: &'static crate::static_assets::TemplateUrls,
    pub t: &'static I18n,
    pub user_email: String,
    pub is_admin: bool,
    pub active_page: &'static str,
    pub enabled: bool,
    /// Whether setup is in progress (secret exists but not yet verified).
    pub setup_pending: bool,
    pub secret: Option<String>,
    /// Raw backup codes (shown once after generation).
    pub backup_codes: Option<Vec<String>>,
    pub error: Option<String>,
    pub success: Option<String>,
    /// Unused and total backup codes, for the enabled state's summary.
    pub codes_left: usize,
    pub codes_total: usize,
    /// CSRF token for the disable form.
    pub csrf_token: Option<String>,
    pub left_panel_repos: Vec<crate::service::repo::service::LeftPanelRepo>,
    pub sharing_enabled: bool,
    pub current_repo_id: Option<String>,
    /// The shared settings navigation.
    pub nav: super::settings::SettingsNav,
}

#[derive(Deserialize)]
pub struct VerifyForm {
    pub code: String,
    pub csrf_token: Option<String>,
}

#[derive(Deserialize)]
pub struct SetupForm {
    /// Current account password: starting a second factor is an account-security
    /// boundary, and a stolen session alone must not be able to bind an attacker's
    /// authenticator.
    pub password: String,
    pub csrf_token: Option<String>,
}

#[derive(Deserialize)]
pub struct DisableForm {
    pub password: String,
    pub csrf_token: Option<String>,
}

async fn render_page(
    user: &WebUser,
    state: &Arc<AppState>,
    error: Option<String>,
    success: Option<String>,
    backup_codes: Option<Vec<String>>,
) -> Result<Html<String>, AppError> {
    let mut two_fa = state.repos.user_2fa.find_by_user_id(user.user_id).await?;
    if let Some(tf) = two_fa.as_ref()
        && !tf.enabled
        && pending_setup_expired(tf.pending_since, chrono::Utc::now().timestamp())
    {
        // An abandoned setup expires: its seed must not stay readable on the page.
        let _ = state.repos.user_2fa.delete_by_user_id(user.user_id).await;
        two_fa = None;
    }
    let enabled = two_fa.as_ref().map(|tf| tf.enabled).unwrap_or(false);
    let setup_pending = two_fa.is_some() && !enabled;

    let secret = if setup_pending {
        let tf = two_fa.as_ref().unwrap();
        Some(tf.totp_secret.clone())
    } else {
        None
    };

    // Only the enabled state has codes to account for.
    let (codes_left, codes_total) = if enabled {
        let stored = state
            .repos
            .user_2fa_backup_code
            .find_by_user(user.user_id)
            .await?;
        let left = stored.iter().filter(|code| !code.used).count();
        (left, stored.len())
    } else {
        (0, 0)
    };

    let ctx = crate::ui::ctx::build_page_ctx(state, user).await?;
    let nav =
        super::settings::build_nav(state, user, super::settings::SettingsNav::SECURITY).await?;
    let tpl = TwoFactorTemplate {
        urls: ctx.urls,
        t: ctx.t,
        user_email: ctx.user_email,
        is_admin: ctx.is_admin,
        active_page: super::settings::SettingsNav::SECURITY,
        nav,
        enabled,
        setup_pending,
        secret,
        backup_codes,
        error,
        success,
        codes_left,
        codes_total,
        csrf_token: Some(ctx.csrf_token),
        left_panel_repos: ctx.left_panel_repos,
        sharing_enabled: ctx.sharing_enabled,
        current_repo_id: None,
    };

    let html = tpl
        .render()
        .map_err(|e| AppError::internal(e.to_string()))?;
    Ok(Html(html))
}

/// GET /settings/two-factor/ — show the 2FA management page.
///
/// Read-only: a GET must never mutate state. A pending secret is shown
/// as-is, and a brand-new setup is started from the POST form below.
pub async fn setup_page(
    user: WebUser,
    State(state): State<Arc<AppState>>,
) -> Result<Html<String>, AppError> {
    render_page(&user, &state, None, None, None).await
}

/// POST /settings/two-factor/setup — start setup: create/persist a pending
/// TOTP secret and render the QR + verification form.
///
/// Backup codes are deliberately **not** generated here: they are created only
/// once verification succeeds, so an unfinished setup never rotates codes.
pub async fn setup_2fa(
    user: WebUser,
    State(state): State<Arc<AppState>>,
    Form(form): Form<SetupForm>,
) -> Result<impl IntoResponse, AppError> {
    crate::middleware::csrf::check_form_csrf(
        &state,
        &user.session_token,
        form.csrf_token.as_deref(),
    )?;

    // Already enabled: never leak or rotate the existing secret/codes. Checked
    // before the password so the page's normal "already enabled" answer does not
    // depend on a password prompt.
    if state
        .repos
        .user_2fa
        .find_by_user_id(user.user_id)
        .await?
        .is_some_and(|tf| tf.enabled)
    {
        let msg = I18n::get(user.language.as_deref())
            .tr("twofactor.already_enabled")
            .to_string();
        return render_page(&user, &state, Some(msg), None, None)
            .await
            .map(|html| (StatusCode::OK, html).into_response());
    }

    // Enabling a second factor is an account-security boundary: require the current
    // password, not just the session. A session stolen before 2FA was on could
    // otherwise bind the attacker's authenticator, locking the owner out even after
    // a password reset. The attempt goes through the same budget the disable form
    // uses, so this form is not a free password oracle.
    let rate_key = format!("2fa_setup:{}", user.user_id);
    if !state.auth_limiters.disable_2fa.check_and_record(&rate_key) {
        return Err(AppError::TooManyRequests);
    }
    let user_record = state
        .repos
        .user
        .find_by_id(user.user_id)
        .await?
        .ok_or(AppError::Unauthorized)?;
    if !verify_password_async(
        form.password.clone(),
        user_record.password_hash.clone(),
        state.config().auth.password_hash_iterations,
    )
    .await
    {
        return render_page(
            &user,
            &state,
            Some(
                I18n::get(user.language.as_deref())
                    .tr("twofactor.incorrect_password")
                    .to_string(),
            ),
            None,
            None,
        )
        .await
        .map(|html| (StatusCode::OK, html).into_response());
    }
    state.auth_limiters.disable_2fa.clear(&rate_key);

    // A stale pending setup is rotated, not reused: the previous seed may have
    // been exposed for longer than the TTL allows.
    if let Some(tf) = state.repos.user_2fa.find_by_user_id(user.user_id).await?
        && !tf.enabled
        && pending_setup_expired(tf.pending_since, chrono::Utc::now().timestamp())
    {
        state.repos.user_2fa.delete_by_user_id(user.user_id).await?;
    }
    // Creates a fresh secret when none is pending; keeps an existing pending
    // secret otherwise (idempotent against double submission).
    TotpManager::get_or_create_2fa(&state.repos, user.user_id).await?;

    render_page(&user, &state, None, None, None)
        .await
        .map(|html| (StatusCode::OK, html).into_response())
}

/// POST /settings/two-factor/verify — verify TOTP code and enable 2FA.
pub async fn verify_2fa(
    user: WebUser,
    State(state): State<Arc<AppState>>,
    Form(form): Form<VerifyForm>,
) -> Result<impl IntoResponse, AppError> {
    crate::middleware::csrf::check_form_csrf(
        &state,
        &user.session_token,
        form.csrf_token.as_deref(),
    )?;

    let two_fa = state
        .repos
        .user_2fa
        .find_by_user_id(user.user_id)
        .await?
        .ok_or_else(|| AppError::BadRequest("2FA not set up. Click 'Set Up' first.".into()))?;
    if !two_fa.enabled
        && pending_setup_expired(two_fa.pending_since, chrono::Utc::now().timestamp())
    {
        let _ = state.repos.user_2fa.delete_by_user_id(user.user_id).await;
        return Err(AppError::BadRequest(
            "the two-factor setup expired; start it again".into(),
        ));
    }

    let totp = TotpManager::create_totp(&two_fa.totp_secret, &user.email, "Nanofile")
        .map_err(|e| AppError::internal(e.to_string()))?;

    let code_valid =
        TotpManager::verify_and_consume(&state.repos, user.user_id, &totp, &form.code).await;
    let backup_valid = if !code_valid {
        crate::service::auth::backup_codes::BackupCodeManager::verify_code(
            &state.repos,
            user.user_id,
            &form.code,
        )
        .await
        .unwrap_or(false)
    } else {
        false
    };

    if code_valid || backup_valid {
        state.repos.user_2fa.set_enabled(user.user_id, true).await?;

        crate::service::auth::backup_codes::BackupCodeManager::delete_all_for_user(
            &state.repos,
            user.user_id,
        )
        .await?;
        let fresh_codes = crate::service::auth::backup_codes::BackupCodeManager::generate_codes(10);
        crate::service::auth::backup_codes::BackupCodeManager::store_codes(
            &state.repos,
            user.user_id,
            &fresh_codes,
        )
        .await?;

        // Enabling a second factor is an account-security boundary: every
        // credential minted before it — other sessions, API tokens, keys, sync
        // tokens and 2FA device trusts — must not survive it. The acting session
        // stays alive, as on a password change, so the user is not logged out of
        // the page that just enabled 2FA.
        state.repos.s2fa_token.delete_by_user(user.user_id).await?;
        crate::service::auth::token::revoke_all_credentials(
            &state.repos,
            Some(&state.token_manager),
            user.user_id,
            Some(user.session_token.as_str()),
        )
        .await?;

        render_page(
            &user,
            &state,
            None,
            Some(
                I18n::get(user.language.as_deref())
                    .tr("twofactor.enabled_save_codes")
                    .to_string(),
            ),
            Some(fresh_codes),
        )
        .await
        .map(|html| (StatusCode::OK, html).into_response())
    } else {
        render_page(
            &user,
            &state,
            Some(
                I18n::get(user.language.as_deref())
                    .tr("auth.invalid_code")
                    .to_string(),
            ),
            None,
            None,
        )
        .await
        .map(|html| (StatusCode::OK, html).into_response())
    }
}

/// POST /settings/two-factor/disable — disable 2FA (requires password).
pub async fn disable_2fa(
    user: WebUser,
    State(state): State<Arc<AppState>>,
    Form(form): Form<DisableForm>,
) -> Result<impl IntoResponse, AppError> {
    crate::middleware::csrf::check_form_csrf(
        &state,
        &user.session_token,
        form.csrf_token.as_deref(),
    )?;

    // Rate-limit password attempts, checked before the password hashes.
    let rate_key = format!("2fa_disable:{}", user.user_id);
    if !state.auth_limiters.disable_2fa.check_and_record(&rate_key) {
        return Err(AppError::TooManyRequests);
    }

    let user_record = state
        .repos
        .user
        .find_by_id(user.user_id)
        .await?
        .ok_or(AppError::Unauthorized)?;

    if !verify_password_async(
        form.password.clone(),
        user_record.password_hash.clone(),
        state.config().auth.password_hash_iterations,
    )
    .await
    {
        return render_page(
            &user,
            &state,
            Some(
                I18n::get(user.language.as_deref())
                    .tr("twofactor.incorrect_password")
                    .to_string(),
            ),
            None,
            None,
        )
        .await
        .map(|html| (StatusCode::OK, html).into_response());
    }

    // Verify 2FA is set up before deleting the secret for a fresh setup.
    state
        .repos
        .user_2fa
        .find_by_user_id(user.user_id)
        .await?
        .ok_or_else(|| AppError::BadRequest("2FA is not set up.".into()))?;

    state.repos.user_2fa.delete_by_user_id(user.user_id).await?;

    crate::service::auth::backup_codes::BackupCodeManager::delete_all_for_user(
        &state.repos,
        user.user_id,
    )
    .await?;

    // A device-trust token ("skip 2FA on this device") is proof of the second
    // factor that was just removed; keeping it would let a stolen one mark a
    // future 2FA setup as trusted without any code.
    state.repos.s2fa_token.delete_by_user(user.user_id).await?;

    // Successful disable clears the attempt counter.
    state.auth_limiters.disable_2fa.clear(&rate_key);

    Ok((StatusCode::FOUND, [("Location", "/settings/")]).into_response())
}

/// GET /settings/two-factor/qr-code/ — serve the setup QR code, generated locally.
///
/// Only a **pending** setup may fetch the seed. Once 2FA is enabled the seed is
/// the account's second factor, and a session alone (no password) must not be
/// able to read it back out of a QR image. Both "not configured" and "already
/// enabled" therefore answer `404`: the endpoint does not reveal which state it
/// refused.
pub async fn qr_code_image(
    user: WebUser,
    State(state): State<Arc<AppState>>,
) -> Result<impl IntoResponse, AppError> {
    let two_fa = state
        .repos
        .user_2fa
        .find_by_user_id(user.user_id)
        .await?
        .ok_or_else(|| AppError::NotFound("2FA setup is not pending.".into()))?;
    if two_fa.enabled || pending_setup_expired(two_fa.pending_since, chrono::Utc::now().timestamp())
    {
        return Err(AppError::NotFound("2FA setup is not pending.".into()));
    }

    let totp = TotpManager::create_totp(&two_fa.totp_secret, &user.email, "Nanofile")
        .map_err(|e| AppError::internal(e.to_string()))?;
    let url = TotpManager::get_otpauth_url(&totp);

    let qr = qrcode::QrCode::new(url.as_bytes()).map_err(|e| AppError::internal(e.to_string()))?;
    let svg = qr
        .render::<qrcode::render::svg::Color>()
        .min_dimensions(200, 200)
        .dark_color(qrcode::render::svg::Color("#000000"))
        .light_color(qrcode::render::svg::Color("#ffffff"))
        .build();

    Ok((
        [
            ("Content-Type", "image/svg+xml; charset=utf-8"),
            // The QR encodes the current user's TOTP seed at a shared URL; a
            // shared cache keyed on that URL must not hand it to anyone else.
            ("Cache-Control", "private, no-store"),
            ("Pragma", "no-cache"),
        ],
        svg,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_abandoned_setup_expires() {
        let now = 1_700_000_000;
        assert!(pending_setup_expired(
            Some(now - PENDING_SETUP_TTL_SECS - 1),
            now
        ));
        assert!(!pending_setup_expired(Some(now - 1), now));
        // A row written before the timestamp existed stays pending rather than
        // being expired by guesswork.
        assert!(!pending_setup_expired(None, now));
    }
}
