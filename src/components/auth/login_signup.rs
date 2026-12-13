//! Login and signup page. Credential checks run only on explicit submit (the
//! sign-in button or the Enter key); input changes only update live validation
//! state.

use crate::{
    LOGO,
    components::{
        auth::{AdmissionUi, finalize_admission_ui},
        shared::{
            AutoSubmitGate, CenteredPage, RetryButton, apply_form_input, use_form_field_manual,
        },
    },
    platform::deep_link,
    router::AuthRoute,
    session::phase::{SESSION, SessionPhase},
    storage::background_errors::report_nonfatal,
    user::{
        self, AuthOutcome, GatedOutcome, clear_pending_admission_effects, stage_local_auth,
        validation::{password_rule_hint, validate_password_msg, validate_username},
    },
};
use dioxus::{CapturedError, prelude::*};
use std::borrow::Cow;

enum AuthStatus {
    NotFound,
    Incorrect,
    Error(Cow<'static, str>),
}

type AuthAttempt = (String, String, bool);

fn reset_signup_state(
    mut auth_attempt: Action<(AuthAttempt,), ()>,
    mut signup_attempt: Action<(AuthAttempt,), ()>,
    mut signup_error: Signal<Option<String>>,
) {
    auth_attempt.cancel();
    if signup_attempt.pending() {
        signup_attempt.reset();
        clear_pending_admission_effects();
    }
    if signup_error.peek().is_some() {
        signup_error.set(None);
    }
}

/// Shared staleness check for the login submit and the signup click: the
/// captured form snapshot must be unchanged and the session must not have
/// admitted anyone. Superseded *tasks* are dropped by `use_action`'s automatic
/// cancellation, so no manual attempt-id matching is needed here; a superseded
/// attempt never reaches the `SESSION` write. `SessionGuard` inside
/// `finalize_admission_ui`/`admit_user` fences the durable commit itself.
fn snapshot_is_current(
    attempt: &AuthAttempt,
    username_value: &Signal<String>,
    password_value: &Signal<String>,
    remember_me: Signal<bool>,
) -> bool {
    attempt.0 == username_value.read().as_str()
        && attempt.1 == password_value.read().as_str()
        && attempt.2 == *remember_me.peek()
        && !matches!(*SESSION.peek(), SessionPhase::Authenticated(_))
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

    // Login and signup async attempts ride Dioxus `use_action`: calling again
    // auto-cancels the superseded in-flight task and only the latest result is
    // kept; `pending()` replaces manual `busy`. Superseded attempts cannot
    // mutate `SESSION`: `snapshot_is_current` re-checks the captured tuple +
    // session phase before admission, and `finalize_admission_ui` +
    // `SessionGuard` fence the durable commit. `AutoSubmitGate` above still
    // dedups re-firing the same tuple.
    let mut auth_attempt = use_action(move |attempt: AuthAttempt| {
        let username_value = username.value;
        let password_value = password.value;
        let remember_me = remember_me;
        let mut status = status;
        async move {
            let is_current =
                || snapshot_is_current(&attempt, &username_value, &password_value, remember_me);
            let result = user::check_credentials_gated(&attempt.0, &attempt.1).await;
            if !is_current() {
                return Ok(());
            }
            match result {
                Ok(GatedOutcome::Ran(AuthOutcome::Authenticated(user, password_hash))) => {
                    let user = *user;
                    stage_local_auth(&user, Some(password_hash), attempt.2);
                    match finalize_admission_ui(
                        user,
                        is_current(),
                        "auth.login_signup",
                        "Failed to finalize login",
                    )
                    .await
                    {
                        AdmissionUi::Admitted => {}
                        AdmissionUi::Superseded => return Ok(()),
                        AdmissionUi::Failed => status.set(Some(AuthStatus::Error(
                            "Unable to save this login. Please try again.".into(),
                        ))),
                    }
                }
                Ok(GatedOutcome::Ran(AuthOutcome::NotFound)) => {
                    status.set(Some(AuthStatus::NotFound));
                }
                Ok(GatedOutcome::Ran(AuthOutcome::Incorrect)) => {
                    status.set(Some(AuthStatus::Incorrect));
                }
                Ok(GatedOutcome::Locked { until }) => {
                    status.set(Some(AuthStatus::Error(Cow::Owned(format!(
                        "Too many attempts. Try again after {until}."
                    )))));
                }
                Err(err) => {
                    report_nonfatal("auth.login_signup", "Credential check failed", &err);
                    status.set(Some(AuthStatus::Error(
                        "Unable to check credentials right now. Please try again.".into(),
                    )));
                }
            }
            Ok::<(), CapturedError>(())
        }
    });
    let mut signup_attempt = use_action(move |attempt: AuthAttempt| {
        let username_value = username.value;
        let password_value = password.value;
        let remember_me = remember_me;
        let mut signup_error = signup_error;
        async move {
            let is_current =
                || snapshot_is_current(&attempt, &username_value, &password_value, remember_me);
            match user::signup(&attempt.0, &attempt.1).await {
                Ok((user, password_hash)) => {
                    if !is_current() {
                        return Ok(());
                    }
                    stage_local_auth(&user, Some(password_hash), attempt.2);
                    match finalize_admission_ui(
                        user,
                        is_current(),
                        "auth.login_signup",
                        "Failed to finalize signup",
                    )
                    .await
                    {
                        AdmissionUi::Admitted => {}
                        AdmissionUi::Superseded => return Ok(()),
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
            Ok::<(), CapturedError>(())
        }
    });

    // Signup is always reachable from the login form: a fresh user must not
    // have to fail a login first to discover account creation. After a
    // NotFound submit it stays visible; after Incorrect/Error it hides so the
    // retry targets the existing account.
    let show_create = use_memo(move || match *status.read() {
        None | Some(AuthStatus::NotFound) => (username.is_valid)() && (password.is_valid)(),
        _ => false,
    });

    // Explicit submit is the only path that runs credential verification.
    // Typing only updates validation state; nothing here hashes on keystroke.
    let submit_login = Callback::new(move |()| {
        if matches!(*SESSION.peek(), SessionPhase::Authenticated(_)) {
            return;
        }
        if !(username.is_valid)() || !(password.is_valid)() || signup_attempt.pending() {
            return;
        }
        let attempt = ((username.value)(), (password.value)(), remember_me());
        if !auth_gate.claim(attempt.clone()) {
            return;
        }
        if status.peek().is_some() {
            status.set(None);
        }
        auth_attempt.call(attempt);
    });

    use_effect(move || {
        // A pairing payload can arrive two ways: a deep link, or the harness
        // environment seam (a device with no typing channel). Both route to
        // the pairing form.
        if deep_link::has_pending_pairing() || crate::config::e2e::pairing_payload().is_some() {
            nav.replace(AuthRoute::Pairing);
        }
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
                        onkeydown: move |ev: KeyboardEvent| {
                            if ev.key() == Key::Named(NamedKey::Enter) {
                                submit_login.call(());
                            }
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
                            onkeydown: move |ev: KeyboardEvent| {
                                if ev.key() == Key::Named(NamedKey::Enter) {
                                    submit_login.call(());
                                }
                            },
                        }
                        p { class: "validator-hint", {password_rule_hint()} }
                    }
                    button {
                        class: "btn btn-primary btn-square btn-sm join-item",
                        id: "login-submit-button",
                        "aria-label": "Sign in",
                        disabled: auth_attempt.pending() || signup_attempt.pending(),
                        onclick: move |_| submit_login.call(()),
                        span {
                            class: "icon-[line-md--login]",
                            "aria-hidden": "true",
                        }
                    }
                    if show_create() {
                        button {
                            class: "btn btn-secondary btn-square btn-sm join-item",
                            id: "create-account-button",
                            "aria-label": "Create local user",
                            disabled: signup_attempt.pending(),
                            onclick: move |_| {
                                let attempt = ((username.value)(), (password.value)(), remember_me());
                                auth_attempt.cancel();
                                clear_pending_admission_effects();
                                if signup_error.peek().is_some() {
                                    signup_error.set(None);
                                }
                                signup_attempt.call(attempt);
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
                AuthStatusMessage { status, on_retry: move |()| { auth_gate.clear(); submit_login.call(()); } }
                if let Some(ref err) = *signup_error.read() {
                    p { class: "text-error mt-1", "{err}" }
                }
                div { class: "divider opacity-60", "OR" }
                Link {
                    class: "btn btn-ghost w-full btn-sm",
                    to: AuthRoute::Pairing,
                    span { class: "icon-[line-md--link] size-4", "aria-hidden": "true" }
                    "Pair from another device"
                }
            }
        }
    }
}
