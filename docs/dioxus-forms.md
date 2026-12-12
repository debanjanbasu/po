# Dioxus Form Patterns

Authoritative deep dive; linked from AGENTS.md and docs/ui-conventions.md. Binding.

Use the shared form hooks (`components::shared::form`) for validated inputs. There are no shared render wrappers: each field's `input` is written inline at its call site, wired through `apply_form_input`.

## Hook-first pattern

```rust
use components::shared::{apply_form_input, use_form_field_manual};

let handle = use_form_field_manual("", true, |v| {
    if validate(v) { None } else { Some("error hint") }
});
```

`FormFieldHandle` provides: `value: Signal<String>`, `error: Memo<Option<&'static str>>`, `is_valid: Memo<bool>`, `is_dirty: Signal<bool>`. It derives `Copy`, so handlers can capture it by value.

The second argument is `required`; pass `true` for required fields. `error` stays `None` until the field is dirty, so untouched fields show no error. `is_valid` requires a non-empty, dirty, error-free value.

## Inline field wiring

Render the input at the call site and apply changes through `apply_form_input(handle, next, on_change)`, which runs `on_change` (clear stale errors/trackers) before writing the new value and marking the field dirty:

```rust
let error = (handle.error)();
rsx! {
    div { class: "w-full",
        input {
            class: "input input-sm validator w-full",
            class: if error.is_some() { "validator-error" },
            r#type: "password",
            value: "{handle.value}",
            required: true,
            oninput: move |evt: FormEvent| apply_form_input(handle, evt.value(), |_| {}),
            "aria-label": "Password",
            placeholder: "Password",
        }
        if let Some(err) = error {
            p { class: "validator-hint", "{err}" }
        }
    }
}
```

## Validation rule

Validators return `Option<&'static str>` where `None` = valid and `Some("hint")` = the inline error text shown in `validator-hint`. Show the hint row only when an error exists, unless the field deliberately keeps permanent instructional copy (the profile date-of-birth field).

Checkbox/confirm companions read `(handle.is_valid)()` to gate themselves, as in the profile and onboarding flows.

## FormFeedback

`FormFeedback { kind: FeedbackKind::Success, message: "Saved".into() }` renders form-level success/error banners; `compact: true` renders a small inline row without the icon for dense surfaces.

## Auto-submit forms

`AutoSubmitGate` dedupes reactive auto-submit effects: `claim(tuple)` fires once per distinct valid input tuple, `release(Some(&tuple))`/`clear()` lets the same tuple fire again (retry). See `settings::security::change_form` for the canonical wiring.
