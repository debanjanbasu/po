# Dioxus Form Patterns

Authoritative deep dive; linked from AGENTS.md and docs/ui-conventions.md. Binding.

Use the shared form module (`components::shared::form`) for validated text inputs. All form inputs MUST follow this pattern unless the field has complex rendering requirements (join layouts, inline buttons) that don't fit the render functions.

## Hook-first pattern

```rust
use components::shared::{use_form_field_manual, render_validated_password};

let handle = use_form_field_manual("", true, |v| {
    if validate(v) { None } else { Some("error hint") }
});
```

`FormFieldHandle` provides: `value: Signal<String>`, `error: Memo<Option<&'static str>>`, `is_valid: Memo<bool>`, `is_dirty: Signal<bool>`. Derives `Copy` — a handle can be passed by value, and the render functions below borrow it instead (`&handle`).

The second argument is `required`; pass `true` for required fields.

Access via `(handle.value)()`, `(handle.is_valid)()`, `(handle.error)()`. Setters: `handle.value.set(...)`, `handle.is_dirty.set(...)`.

## Render functions

- `render_validated_pin(&handle, label, id)` — numeric PIN input with an accessible name and placeholder from `label`, the input's DOM `id` from `id` (`Option<&str>`), and inline hint text hidden until an error exists. The helper applies `PIN_MIN_LEN` internally; callers do not pass a minimum length.
- `render_validated_password(&handle, label, autocomplete, id)` — password input with an accessible name and placeholder from `label`, the input's DOM `id` from `id` (`Option<&str>`), `autocomplete` passed through, and inline hint text that stays hidden until an error exists
- `render_validated_date(handle, label, hint)` — date picker input that keeps its instructional hint row visible when there is no validation error

Password/PIN wrappers render a plain `input.input-sm.validator.w-full` plus an optional `p.validator-hint`. The date wrapper still uses the structured label shell because its existing profile flow still depends on the always-visible instructional copy.

## FormFeedback

Use `FormFeedback` component for form-level feedback (success/error):

```rust
FormFeedback { kind: FeedbackKind::Success, message: "Saved".into() }
```

For dense surfaces that should avoid the full DaisyUI alert banner, pass `compact: true` to render a small inline text row without the icon:

```rust
FormFeedback { kind: FeedbackKind::Success, message: "Saved".into(), compact: true }
```

## Validation rule

Validators return `Option<&'static str>` where `None` = valid and `Some("hint")` = the inline error text shown in `validator-hint`. Password/PIN wrappers suppress the row until a real error exists; the date wrapper keeps the idle instructional hint.
