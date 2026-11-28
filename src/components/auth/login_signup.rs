//! Login and signup page. Uses a reactive auto-login pattern: credential
//! validation triggers automatically whenever the username/password signals change.

use crate::{
    LOGO,
    components::{
        auth::{
            AdmissionUi, LatestAttemptController, finalize_admission_ui,
            use_latest_attempt_controller,
        },
        shared::{
            AutoSubmitGate, CenteredPage, OrDividerLink, RetryButton, apply_form_input,
            use_form_field_manual,
        },
    },
    platform::deep_link,
    router::AuthRoute,
    session::phase::{SESSION, SessionPhase},
    storage::background_errors::report_nonfatal,
    user::{
        self, AuthOutcome, clear_pending_admission_effects, stage_local_auth,
        validation::{password_rule_hint, validate_password_msg, validate_username},
    },
};
use dioxus::prelude::*;
use std::borrow::Cow;

#[derive(Clone, Debug, PartialEq, Eq)]
enum AuthStatus {
    NotFound,
    Incorrect,
    Error(Cow<'static, str>),
}

type AuthAttempt = (String, String, bool);

fn reset_signup_state(
    auth_attempt: LatestAttemptController,
    signup_attempt: LatestAttemptController,
    mut signup_error: Signal<Option<String>>,
) {
    auth_attempt.cancel();
    if signup_attempt.is_busy() {
        signup_attempt.reset(clear_pending_admission_effects);
    }
    if signup_error.peek().is_some() {
        signup_error.set(None);
    }
}

/// Shared staleness check for the login effect and the signup click: the
/// attempt must still be the latest one and the captured form snapshot must
/// be unchanged.
fn snapshot_is_current(
    controller: LatestAttemptController,
    attempt_id: u64,
    attempt: &AuthAttempt,
    username_value: &Signal<String>,
    password_value: &Signal<String>,
    remember_me: Signal<bool>,
) -> bool {
    controller.matches(attempt_id)
        && attempt.0 == username_value.read().as_str()
        && attempt.1 == password_value.read().as_str()
        && attempt.2 == *remember_me.peek()
        && !matches!(*SESSION.peek(), SessionPhase::Authenticated(_))
}

/// Spawns the credential check for the latest login attempt, replacing any
/// superseded task on the attempt controller.
fn spawn_login_task(
    auth_attempt: LatestAttemptController,
    attempt_id: u64,
    attempt: AuthAttempt,
    username: Signal<String>,
    password: Signal<String>,
    remember_me: Signal<bool>,
    mut status: Signal<Option<AuthStatus>>,
) {
    auth_attempt.replace_task(spawn(async move {
        let is_current = || {
            snapshot_is_current(
                auth_attempt,
                attempt_id,
                &attempt,
                &username,
                &password,
                remember_me,
            )
        };
        let result = user::check_credentials(&attempt.0, &attempt.1).await;
        if !is_current() {
            return;
        }
        match result {
            Ok(AuthOutcome::Authenticated(user)) => {
                let mut user = *user;
                stage_local_auth(&mut user, attempt.2);
                match finalize_admission_ui(
                    user,
                    is_current(),
                    "auth.login_signup",
                    "Failed to finalize login",
                )
                .await
                {
                    AdmissionUi::Admitted => {}
                    AdmissionUi::Superseded => return,
                    AdmissionUi::Failed => status.set(Some(AuthStatus::Error(
                        "Unable to save this login. Please try again.".into(),
                    ))),
                }
            }
            Ok(AuthOutcome::NotFound) => {
                status.set(Some(AuthStatus::NotFound));
            }
            Ok(AuthOutcome::Incorrect) => {
                status.set(Some(AuthStatus::Incorrect));
            }
            Err(err) => {
                report_nonfatal("auth.login_signup", "Credential check failed", &err);
                status.set(Some(AuthStatus::Error(
                    "Unable to check credentials right now. Please try again.".into(),
                )));
            }
        }
        auth_attempt.finish(attempt_id);
    }));
}

/// Spawns the signup task for the latest signup attempt, replacing any
/// superseded task on the attempt controller.
fn spawn_signup_task(
    signup_attempt: LatestAttemptController,
    attempt_id: u64,
    attempt: AuthAttempt,
    mut signup_error: Signal<Option<String>>,
    username: Signal<String>,
    password: Signal<String>,
    remember_me: Signal<bool>,
) {
    signup_attempt.replace_task(spawn(async move {
        let is_current = || {
            snapshot_is_current(
                signup_attempt,
                attempt_id,
                &attempt,
                &username,
                &password,
                remember_me,
            )
        };
        match user::signup(&attempt.0, &attempt.1).await {
            Ok(user) => {
                if !is_current() {
                    return;
                }
                let mut user = user;
                stage_local_auth(&mut user, attempt.2);
                match finalize_admission_ui(
                    user,
                    is_current(),
                    "auth.login_signup",
                    "Failed to finalize signup",
                )
                .await
                {
                    AdmissionUi::Admitted => {}
                    AdmissionUi::Superseded => return,
                    AdmissionUi::Failed => signup_error.set(Some(
                        "Unable to save this account. Please try again.".to_string(),
                    )),
                }
            }
            Err(err) => {
                report_nonfatal(
                    "auth.login_signup",
                    "Signup failed",
                    format!("{}: {err}", attempt.0),
                );
                if is_current() {
                    signup_error.set(Some(
                        "Unable to create account right now. Please try again.".to_string(),
                    ));
                }
            }
        }
        signup_attempt.finish(attempt_id);
    }));
}

/// Status message display for the login/signup flow.
#[component]
fn AuthStatusMessage(
    mut status: Signal<Option<AuthStatus>>,
    on_retry: EventHandler<()>,
) -> Element {
    rsx! {
        div { class: "text-center", "aria-live": "polite",
            match &*status.read() {
                None => rsx! {},
                Some(AuthStatus::NotFound) => rsx! { "No local user found. You should create one." },
                Some(AuthStatus::Incorrect) => rsx! { span { class: "text-error", "Credentials don't match." } },
                Some(AuthStatus::Error(err)) => rsx! { span { class: "text-error", "{err}" } },
            }
            if matches!(*status.read(), Some(AuthStatus::Incorrect | AuthStatus::Error(_))) {
                RetryButton {
                    label: "Try again",
                    class: "btn-sm mt-2",
                    onclick: move |()| on_retry.call(()),
                }
            }
        }
    }
}

#[component]
pub fn LoginSignup() -> Element {
    let nav = use_navigator();
    let username = use_form_field_manual("", true, |v| {
        if validate_username(v) {
            None
        } else {
            Some("3-256 characters")
        }
    });
    let password = use_form_field_manual("", true, validate_password_msg);
    let mut remember_me = use_signal(|| true);
    let mut status = use_signal(|| None::<AuthStatus>);
    let mut signup_error = use_signal(|| None::<String>);
    let auth_gate = AutoSubmitGate::<AuthAttempt>::use_gate();

    let auth_attempt = use_latest_attempt_controller();
    let signup_attempt = use_latest_attempt_controller();

    let show_create = use_memo(move || matches!(*status.read(), Some(AuthStatus::NotFound)));

    use_effect(move || {
        // A pairing payload can arrive two ways: a deep link, or the harness
        // environment seam (a device with no typing channel). Both route to
        // the pairing form.
        if deep_link::has_pending_pairing() || crate::config::e2e::pairing_payload().is_some() {
            nav.replace(AuthRoute::Pairing);
        }
    });

    // Reactive auto-login: whenever username or password changes (and both are
    // valid), spawn a credential check. Superseded auth/signup tasks are
    // actively cancelled on input changes, any staged post-admission effects
    // are cleared before a new attempt can win, and completed results are still
    // discarded by comparing the current signals against the captured snapshot
    // before mutating auth state.
    use_effect(move || {
        if matches!(*SESSION.read(), SessionPhase::Authenticated(_)) {
            if auth_attempt.is_busy() {
                auth_attempt.cancel();
            }
            if signup_attempt.is_busy() {
                signup_attempt.cancel();
            }
            if auth_gate.peek().is_some() {
                auth_gate.clear();
            }
            return;
        }
        if !(username.is_valid)() || !(password.is_valid)() || signup_attempt.is_busy() {
            if auth_attempt.is_busy() {
                auth_attempt.reset(clear_pending_admission_effects);
            }
            if status.peek().is_some() {
                status.set(None);
            }
            if auth_gate.peek().is_some() {
                auth_gate.clear();
            }
            return;
        }
        let attempt = ((username.value)(), (password.value)(), remember_me());
        if !auth_gate.claim(attempt.clone()) {
            return;
        }
        let attempt_id = auth_attempt.begin();
        if status.peek().is_some() {
            status.set(None);
        }
        spawn_login_task(
            auth_attempt,
            attempt_id,
            attempt,
            username.value,
            password.value,
            remember_me,
            status,
        );
    });

    rsx! {
        CenteredPage {
            fieldset {
                class: "fieldset w-full max-w-xs mx-auto gap-2",
                img {
                    src: LOGO,
                    alt: "po",
                    class: "w-12 mx-auto mb-4",
                }
                div {
                    input {
                        r#type: "text",
                        class: "input input-sm validator w-full",
                        id: "login-username-input",
                        value: "{username.value}",
                        name: "username",
                        autocomplete: "username",
                        "aria-label": "Login username",
                        placeholder: "Username",
                        required: true,
                        minlength: 3,
                        maxlength: 256,
                        oninput: move |ev: FormEvent| {
                            apply_form_input(username, ev.value(), |_| {
                                reset_signup_state(auth_attempt, signup_attempt, signup_error);
                            });
                        },
                    }
                    p { class: "validator-hint", "3-256 characters" }
                }
                div { class: "join w-full",
                    div { class: "grow relative",
                        input {
                            r#type: "password",
                            class: "input input-sm validator w-full",
                            id: "login-password-input",
                            value: "{password.value}",
                            name: "password",
                            autocomplete: "current-password",
                            "aria-label": "Login password",
                            placeholder: "Password",
                            required: true,
                            minlength: 8,
                            maxlength: 256,
                            pattern: r"(?=.*[0-9])(?=.*[a-z])(?=.*[A-Z])(?=.*[!@#$%\^&\*\(\)_\+\-]).{{8,256}}",
                            oninput: move |ev: FormEvent| {
                                apply_form_input(password, ev.value(), |_| {
                                    reset_signup_state(auth_attempt, signup_attempt, signup_error);
                                });
                            },
                        }
                        p { class: "validator-hint", {password_rule_hint()} }
                    }
                    if show_create() {
                        button {
                            class: "btn btn-secondary btn-square btn-sm join-item",
                            id: "create-account-button",
                            "aria-label": "Create local user",
                            disabled: signup_attempt.is_busy(),
                            onclick: move |_| {
                                let attempt = ((username.value)(), (password.value)(), remember_me());
                                if auth_attempt.is_busy() {
                                    auth_attempt.cancel();
                                }
                                clear_pending_admission_effects();
                                if signup_error.peek().is_some() {
                                    signup_error.set(None);
                                }
                                let attempt_id = signup_attempt.begin();
                                spawn_signup_task(
                                    signup_attempt,
                                    attempt_id,
                                    attempt,
                                    signup_error,
                                    username.value,
                                    password.value,
                                    remember_me,
                                );
                            },
                            span {
                                class: "icon-[line-md--person-add-twotone]",
                                "aria-hidden": "true",
                            }
                        }
                    }
                }
                if (username.is_valid)() && (password.is_valid)() {
                    label { class: "label cursor-pointer gap-4 justify-center my-4",
                        input {
                            r#type: "checkbox",
                            class: "checkbox checkbox-xs",
                            id: "auth-remember-me-checkbox",
                            checked: remember_me,
                            "aria-label": "Remember on this device",
                            oninput: move |ev: FormEvent| {
                                reset_signup_state(auth_attempt, signup_attempt, signup_error);
                                remember_me.set(ev.checked());
                            },
                        }
                        "Remember on this device"
                    }
                }
                AuthStatusMessage { status, on_retry: move |()| auth_gate.clear() }
                if let Some(ref err) = *signup_error.read() {
                    p { class: "text-error mt-1", "{err}" }
                }
                OrDividerLink {
                    href: "/pair",
                    label: "Pair from another device",
                    icon_class: "icon-[line-md--link]",
                }
            }
        }
    }
}
