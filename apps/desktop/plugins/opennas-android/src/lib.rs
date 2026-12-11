//! Android credential storage, clipboard access, and document I/O for the Rust host.
//!
//! The plugin registers zero IPC commands and defines no permissions. The app
//! grants the WebView no capability for the Kotlin methods, so Tauri's ACL
//! rejects WebView calls before native dispatch. Rust calls them through
//! `PluginHandle::run_mobile_plugin`.
//!
//! If the Android Keystore alias is missing, the store clears the orphaned
//! ciphertext. Reads return no credential, and the next write creates a new key
//! so the user can pair again. Other decryption failures remain errors.

#[cfg(not(target_os = "android"))]
mod desktop;
#[cfg(target_os = "android")]
mod mobile;

#[cfg(not(target_os = "android"))]
use desktop as platform;
#[cfg(target_os = "android")]
use mobile as platform;
pub use platform::OpennasAndroid;
use tauri::{
    Manager, Runtime,
    plugin::{Builder, TauriPlugin},
};

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("Android platform services are unsupported on this platform")]
    Unsupported,
    #[error("Android platform service is unavailable")]
    Unavailable,
}

impl Error {
    #[cfg(any(target_os = "android", test))]
    fn unavailable<T>(_: T) -> Self {
        Self::Unavailable
    }
}

/// Initializes native platform services without exporting commands to the WebView.
pub fn init<R: Runtime>() -> TauriPlugin<R> {
    Builder::new("opennas-android")
        .setup(|app, api| {
            app.manage(platform::init(api)?);
            Ok(())
        })
        .build()
}

pub trait OpennasAndroidExt<R: Runtime> {
    /// Returns the platform services after the plugin has been initialized.
    fn opennas_android(&self) -> &OpennasAndroid<R>;
}

impl<R: Runtime, T: Manager<R>> OpennasAndroidExt<R> for T {
    fn opennas_android(&self) -> &OpennasAndroid<R> {
        self.state::<OpennasAndroid<R>>().inner()
    }
}

#[cfg(any(target_os = "android", test))]
fn validate_key(key: &str) -> Result<(), Error> {
    if (1..=200).contains(&key.len())
        && key
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b" ._:-".contains(&byte))
    {
        Ok(())
    } else {
        Err(Error::Unavailable)
    }
}

#[cfg(test)]
mod tests {
    use super::{Error, validate_key};

    #[test]
    fn validates_key_length_and_alphabet() {
        assert_eq!(validate_key("A"), Ok(()));
        assert_eq!(
            validate_key("ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789 ._:-"),
            Ok(())
        );
        assert_eq!(validate_key(&"a".repeat(200)), Ok(()));

        assert_eq!(validate_key(""), Err(Error::Unavailable));
        assert_eq!(validate_key(&"a".repeat(201)), Err(Error::Unavailable));
        for key in ["a\0b", "a\nb", "café", "a/b", "a\\b", "a+b"] {
            assert_eq!(validate_key(key), Err(Error::Unavailable));
        }
    }

    #[test]
    fn native_error_mapping_discards_messages() {
        let response = Err::<(), _>(String::from("synthetic native message with password"));
        let mapped = response.map_err(Error::unavailable);
        assert_eq!(mapped, Err(Error::Unavailable));
        assert_eq!(format!("{mapped:?}"), "Err(Unavailable)");
        assert_eq!(
            mapped.map_err(|error| error.to_string()),
            Err("Android platform service is unavailable".into())
        );
    }
}
