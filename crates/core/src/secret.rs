use std::fmt;

use zeroize::{Zeroize, Zeroizing};

/// Redacts ordinary formatting and zeroizes the wrapped value on drop.
///
/// ```compile_fail
/// use opennas_core::Secret;
///
/// let secret = Secret::new(String::from("synthetic"));
/// let _ = serde_json::to_string(&secret);
/// ```
#[derive(Clone)]
pub struct Secret<T: Zeroize>(Zeroizing<T>);

impl<T: Zeroize> Secret<T> {
    pub fn new(value: T) -> Self {
        Self(Zeroizing::new(value))
    }

    pub fn expose(&self) -> &T {
        &self.0
    }
}

impl<T: Zeroize> fmt::Debug for Secret<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(***)")
    }
}

impl<T: Zeroize> fmt::Display for Secret<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(***)")
    }
}

#[derive(Clone)]
pub struct Credentials {
    pub username: String,
    pub password: Secret<String>,
}

impl fmt::Debug for Credentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Credentials")
            .field("username", &self.username)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::Cell, rc::Rc};

    use super::*;

    #[test]
    fn formatting_redacts_secret_and_credentials() {
        let password = Secret::new(String::from("synthetic-secret"));
        assert_eq!(format!("{password}"), "Secret(***)");
        assert_eq!(format!("{password:?}"), "Secret(***)");
        assert_eq!(format!("{password:#?}"), "Secret(***)");
        assert_eq!(password.clone().expose(), "synthetic-secret");
        let credentials = Credentials {
            username: "nas-user".into(),
            password,
        };
        assert_eq!(
            format!("{credentials:?}"),
            "Credentials { username: \"nas-user\" }"
        );
        assert!(!format!("{credentials:#?}").contains("synthetic-secret"));
    }

    #[test]
    fn dropping_a_secret_zeroizes_even_a_nonclone_value() {
        struct Probe(Rc<Cell<bool>>);

        impl Zeroize for Probe {
            fn zeroize(&mut self) {
                self.0.set(true);
            }
        }

        let zeroized = Rc::new(Cell::new(false));
        let secret = Secret::new(Probe(Rc::clone(&zeroized)));
        assert!(!zeroized.get());
        drop(secret);
        assert!(zeroized.get());
    }
}
