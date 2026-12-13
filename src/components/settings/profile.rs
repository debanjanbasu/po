//! User profile settings page.
//! Minimal UI focusing on personal information.

use crate::{
    components::{
        settings::shell::{SettingsCard, SettingsHeader, SettingsPage},
        shared::{
            FeedbackKind, FormFeedback, apply_form_input, use_form_field_manual,
            use_transient_message,
        },
    },
    config::ui::SUCCESS_TOAST_MS,
    helpers::spawn,
    session::{epoch::SessionGuard, phase::SESSION},
    storage::background_errors::report_nonfatal,
    user::{
        self,
        validation::{input_to_yyyymmdd, validate_dob, yyyymmdd_to_input},
    },
};
use dioxus::prelude::*;

#[component]
pub fn Profile() -> Element {
    // Interaction state for the save flow.
    #[derive(Clone, PartialEq, Eq)]
    enum SavePhase {
        Idle,
        Saving,
        Failed(String),
    }
    let username_memo = use_memo(|| {
        SESSION
            .read()
            .authenticated_user()
            .map(user::User::username_arc)
    });
    let current_dob = use_memo(|| {
        SESSION
            .read()
            .authenticated_user()
            .map(user::User::dob_yyyymmdd)
    });
    // All hooks instantiate unconditionally; the signed-out branch below
    // only chooses the rendered output, never hook order.
    let initial_input = current_dob().map_or_default(yyyymmdd_to_input);
    let mut dob = use_form_field_manual(&initial_input, true, |v: &str| {
        input_to_yyyymmdd(v).map_or(Some("Date of birth is required"), validate_dob)
    });
    let mut confirmed = use_signal(|| current_dob().is_some_and(|d| d != 0));
    let mut save_phase = use_signal(|| SavePhase::Idle);
    let mut dob_conflict = use_signal(|| false);
    let (saved_message, mut saved_set) = use_transient_message(SUCCESS_TOAST_MS);
    let mut observed_dob = use_signal(|| current_dob());
    let Some(username) = username_memo() else {
        return rsx! { "No user found" };
    };
    use_effect(move || {
        let latest_dob = current_dob();
        let latest_input = dob.value.read().clone();
        let remote_input = latest_dob.map(yyyymmdd_to_input);
        if remote_input.as_ref() == Some(&latest_input) {
            dob_conflict.set(false);
        } else if *confirmed.peek() {
            // Editing the date invalidates confirmation of a different committed value.
            confirmed.set(false);
        }
        if latest_dob != *observed_dob.peek() {
            observed_dob.set(latest_dob);
            if (dob.is_dirty)() && remote_input.as_ref() != Some(&latest_input) {
                dob_conflict.set(true);
            } else if let Some(current_dob) = latest_dob {
                let current_input = yyyymmdd_to_input(current_dob);
                dob.value.set(current_input);
                dob.is_dirty.set(false);
                confirmed.set(current_dob != 0);
                dob_conflict.set(false);
            }
        }
    });

    let dob_error = (dob.error)();

    rsx! {
        SettingsPage {
            SettingsHeader { icon: "icon-[line-md--account]", title: "Profile Information" }

            // ── Username (Read-only) ──
            SettingsCard {
                li { class: "list-row",
                    div { class: "list-col-grow",
                        div { "Username" }
                        div { "{username}" }
                    }
                }
            }

            // ── Date of Birth ──
            SettingsCard {
                li { class: "list-row",
                    fieldset { class: "fieldset list-col-grow", disabled: matches!(save_phase(), SavePhase::Saving),
                        legend { class: "fieldset-legend", "Date of Birth" }
                        div { class: "w-full",
                            label {
                                class: "input input-sm validator w-full",
                                class: if dob_error.is_some() { "validator-error" },
                                span { class: "label-text opacity-60", "Date of Birth" }
                                input {
                                    r#type: "date",
                                    value: "{dob.value}",
                                    required: true,
                                    oninput: move |evt: FormEvent| apply_form_input(dob, evt.value(), |_| {}),
                                }
                            }
                            if let Some(err) = dob_error {
                                p { class: "validator-hint", "{err}" }
                            } else {
                                p { class: "validator-hint", "Date of birth (must be at least 13 years old)" }
                            }
                        }
                        if dob_conflict() {
                            p { class: "text-warning text-xs", role: "status", "Your date of birth changed on another device. Your unsaved edit is preserved; review it before saving." }
                        }

                        div { class: "w-full",
                            label { class: "label cursor-pointer gap-4 mt-3 validator",
                                input {
                                    r#type: "checkbox",
                                    class: "checkbox checkbox-xs",
                                    required: true,
                                    checked: confirmed,
                                    disabled: !(dob.is_valid)() || matches!(save_phase(), SavePhase::Saving),
                                    oninput: move |ev| {
                                        let checked = ev.checked();
                                        confirmed.set(checked);
                                        if !checked || matches!(save_phase(), SavePhase::Saving) {
                                            return;
                                        }
                                        let Some(dob_value) = input_to_yyyymmdd(&(dob.value)())
                                        else {
                                            confirmed.set(false);
                                            return;
                                        };

                                        save_phase.set(SavePhase::Idle);
                                        save_phase.set(SavePhase::Saving);

                                        let uname = username.clone();
                                        let guard = SessionGuard::capture();
                                        spawn(async move {
                                            match user::update_dob(&uname, dob_value).await {
                                                Ok(()) => {
                                                    if !guard.is_current() {
                                                        return;
                                                    }
                                                    // user::update_dob already mutates SESSION via mutate_user
                                                    save_phase.set(SavePhase::Idle);
                                                    saved_set.set("Date of birth saved.");
                                                }
                                                Err(e) => {
                                                    if !guard.is_current() {
                                                        return;
                                                    }
                                                    confirmed.set(false);
                                                    save_phase.set(SavePhase::Failed(format!("Failed to save: {e}")));
                                                    report_nonfatal(
                                                        "settings.profile",
                                                        "Failed to persist DOB update",
                                                        format!("{uname}: {e}"),
                                                    );
                                                }
                                            }
                                        });
                                    },
                                }
                                "I confirm this is my true date of birth"
                            }
                            p { class: "validator-hint", "Please confirm" }
                            if let SavePhase::Failed(err) = save_phase() {
                                p { class: "text-error mt-1", "{err}" }
                            }
                            if let Some(msg) = saved_message() {
                                FormFeedback {
                                    kind: FeedbackKind::Success,
                                    message: msg,
                                    compact: true,
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
