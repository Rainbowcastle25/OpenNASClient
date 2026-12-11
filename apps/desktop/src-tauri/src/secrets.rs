use opennas_core::Secret;

pub const KEYRING_ERROR: &str = "NAS credentials are unavailable in the system credential store.";

type Result<T> = std::result::Result<T, &'static str>;

#[cfg(not(target_os = "android"))]
mod native {
    use super::*;

    fn entry(service: &str, account: &str) -> Result<keyring::Entry> {
        keyring::Entry::new(service, account).map_err(|_| KEYRING_ERROR)
    }

    pub fn get(service: &str, account: &str) -> Result<Option<Secret<String>>> {
        read(&entry(service, account)?)
    }

    pub(crate) fn read(entry: &keyring::Entry) -> Result<Option<Secret<String>>> {
        match entry.get_password() {
            Ok(value) => Ok(Some(Secret::new(value))),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(_) => Err(KEYRING_ERROR),
        }
    }

    pub fn set(service: &str, account: &str, value: &Secret<String>) -> Result<()> {
        entry(service, account)?
            .set_password(value.expose())
            .map_err(|_| KEYRING_ERROR)
    }

    pub fn delete(service: &str, account: &str) -> Result<()> {
        match entry(service, account)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(_) => Err(KEYRING_ERROR),
        }
    }
}

#[cfg(target_os = "android")]
mod native {
    use std::sync::OnceLock;

    use tauri::{AppHandle, Wry};
    use tauri_plugin_opennas_android::OpennasAndroidExt;

    use super::*;

    static APP: OnceLock<AppHandle<Wry>> = OnceLock::new();

    /// Called once from the Tauri setup hook, before any command can run.
    pub fn install(app: AppHandle<Wry>) {
        let _ = APP.set(app);
    }

    fn app() -> Result<&'static AppHandle<Wry>> {
        APP.get().ok_or(KEYRING_ERROR)
    }

    fn key(service: &str, account: &str) -> String {
        format!("{service}:{account}")
    }

    // The Keystore bridge blocks until Kotlin answers on its own executor.
    // Callers run on Tauri's async runtime, never on the Android UI thread.
    pub fn get(service: &str, account: &str) -> Result<Option<Secret<String>>> {
        app()?
            .opennas_android()
            .secret_get(&key(service, account))
            .map_err(|_| KEYRING_ERROR)
    }

    pub fn set(service: &str, account: &str, value: &Secret<String>) -> Result<()> {
        app()?
            .opennas_android()
            .secret_set(&key(service, account), value)
            .map_err(|_| KEYRING_ERROR)
    }

    pub fn delete(service: &str, account: &str) -> Result<()> {
        app()?
            .opennas_android()
            .secret_delete(&key(service, account))
            .map_err(|_| KEYRING_ERROR)
    }
}

#[cfg(target_os = "android")]
pub use native::install;
pub use native::{delete, get, set};

#[cfg(all(test, not(target_os = "android")))]
pub(crate) use native::read;
