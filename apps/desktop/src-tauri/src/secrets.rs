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
    use super::*;

    // AND-1 integration point
    pub fn get(_service: &str, _account: &str) -> Result<Option<Secret<String>>> {
        Err(KEYRING_ERROR)
    }

    pub fn set(_service: &str, _account: &str, _value: &Secret<String>) -> Result<()> {
        Err(KEYRING_ERROR)
    }

    pub fn delete(_service: &str, _account: &str) -> Result<()> {
        Err(KEYRING_ERROR)
    }
}

pub use native::{delete, get, set};

#[cfg(all(test, not(target_os = "android")))]
pub(crate) use native::read;
