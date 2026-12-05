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
use crate::service::auth::two_factor::TwoFactorService;
use base::error::AppError;

use super::auth_extractor::WebUser;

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
    let status = TwoFactorService::new(state.repos.clone())
        .status(user.user_id)
        .await?;

    let ctx = crate::ui::ctx::build_page_ctx(state, user).await?;
    // `status` already carries the two-factor state; reuse it rather than asking
    // `user_2fa` again from the shared navigation.
    let nav = super::settings::build_nav_with_two_fa(
        state,
        user,
        super::settings::SettingsNav::SECURITY,
        status.enabled,
    )
    .await?;
    let tpl = TwoFactorTemplate {
        urls: ctx.urls,
        t: ctx.t,
        user_email: ctx.user_email,
        is_admin: ctx.is_admin,
        active_page: super::settings::SettingsNav::SECURITY,
        nav,
        enabled: status.enabled,
        setup_pending: status.setup_pending,
        secret: status.secret,
        backup_codes,
        error,
        success,
        codes_left: status.codes_left,
        codes_total: status.codes_total,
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
    let service = TwoFactorService::new(state.repos.clone());
    if service.is_enabled(user.user_id).await? {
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
    if !service
        .verify_account_password(
            user.user_id,
            form.password.clone(),
            state.config().auth.password_hash_iterations,
        )
        .await?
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

    // Creates a fresh secret when none is pending; keeps an existing pending
    // secret otherwise (idempotent against double submission). A stale pending
    // setup is rotated rather than reused.
    service.begin_setup(user.user_id).await?;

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

    let fresh_codes = TwoFactorService::new(state.repos.clone())
        .verify_and_enable(
            user.user_id,
            &user.email,
            &form.code,
            &state.token_manager,
            Some(user.session_token.as_str()),
        )
        .await?;

    match fresh_codes {
        Some(fresh_codes) => render_page(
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
        .map(|html| (StatusCode::OK, html).into_response()),
        None => render_page(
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
        .map(|html| (StatusCode::OK, html).into_response()),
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

    let service = TwoFactorService::new(state.repos.clone());
    if !service
        .verify_account_password(
            user.user_id,
            form.password.clone(),
            state.config().auth.password_hash_iterations,
        )
        .await?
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
    service.disable(user.user_id).await?;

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
    let url = TwoFactorService::new(state.repos.clone())
        .pending_otpauth_url(user.user_id, &user.email)
        .await?
        .ok_or_else(|| AppError::NotFound("2FA setup is not pending.".into()))?;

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
