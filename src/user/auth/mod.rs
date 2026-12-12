//! Authentication flows: signup and credential checks, second-factor
//! admission, onboarding/profile updates, remembered sessions, keypair
//! crypto, and logout/account-deletion lifecycle.
//!
//! Owns: none — see docs/concurrency.md for session-phase ownership.

mod keypair_crypto;
mod lifecycle;
mod login_signup;
mod onboarding;
mod remember;

pub use keypair_crypto::encrypt_keypair;
pub use keypair_crypto::verify_backup_keypair;
pub use lifecycle::{admit_user, delete_current_account, log_out};
pub(super) use login_signup::login_with_password;
pub use login_signup::{
    AuthOutcome, GatedOutcome, check_credentials_gated, hydrate_remembered_user, signup,
    verify_password,
};
pub use onboarding::{SecurityUpdateError, update_dob, update_onboarding, update_security};
pub use remember::stage_local_auth;
pub(super) use remember::{
    StagedAdmission, StagedDeviceLogin, apply_pending_local_auth, apply_remembered_session_effect,
    build_remembered_session_effect, clear_staged_admission, stage_admission,
    take_staged_admission,
};
