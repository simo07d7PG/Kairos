//! Windows shows a toast only for an app it knows by an AppUserModelID. An
//! app started from a plain folder has none, so the ID the notification
//! plugin uses is registered under the user's own registry key, with the name
//! shown above each toast. Nothing outside the current user is touched.

use windows_registry::CURRENT_USER;

/// Registers `id` with `display_name`. A failure is logged; toasts may then not appear.
pub fn register(id: &str, display_name: &str) {
    let key = format!(r"Software\Classes\AppUserModelId\{id}");
    let result =
        CURRENT_USER.create(&key).and_then(|key| key.set_string("DisplayName", display_name));
    match result {
        Ok(()) => tracing::info!(id, "toast identity registered"),
        Err(error) => tracing::warn!(%error, id, "cannot register the toast identity"),
    }
}
