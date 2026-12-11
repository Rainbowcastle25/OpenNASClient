use opennas_core::Secret;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use tauri::{
    Runtime,
    plugin::{PluginApi, PluginHandle},
};

use crate::{Error, validate_key};

/// Blocking native calls. Use from a Rust worker or a blocking task.
#[derive(Debug)]
pub struct OpennasAndroid<R: Runtime>(PluginHandle<R>);

pub(super) fn init<R: Runtime>(api: PluginApi<R, ()>) -> Result<OpennasAndroid<R>, Error> {
    api.register_android_plugin("org.opennas.android", "OpennasAndroidPlugin")
        .map(OpennasAndroid)
        .map_err(Error::unavailable)
}

#[derive(Serialize)]
struct Key<'a> {
    key: &'a str,
}

#[derive(Serialize)]
struct SecretWrite<'a> {
    key: &'a str,
    #[serde(serialize_with = "serialize_secret")]
    value: &'a Secret<String>,
}

fn serialize_secret<S: Serializer>(
    value: &Secret<String>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(value.expose())
}

#[derive(Deserialize)]
struct SecretRead {
    #[serde(deserialize_with = "deserialize_secret")]
    value: Option<Secret<String>>,
}

fn deserialize_secret<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Secret<String>>, D::Error> {
    Option::<String>::deserialize(deserializer).map(|value| value.map(Secret::new))
}

impl<R: Runtime> OpennasAndroid<R> {
    pub fn secret_get(&self, key: &str) -> Result<Option<Secret<String>>, Error> {
        validate_key(key)?;
        self.0
            .run_mobile_plugin::<SecretRead>("secretGet", Key { key })
            .map(|response| response.value)
            .map_err(Error::unavailable)
    }

    pub fn secret_set(&self, key: &str, value: &Secret<String>) -> Result<(), Error> {
        validate_key(key)?;
        self.0
            .run_mobile_plugin("secretSet", SecretWrite { key, value })
            .map_err(Error::unavailable)
    }

    pub fn secret_delete(&self, key: &str) -> Result<(), Error> {
        validate_key(key)?;
        self.0
            .run_mobile_plugin("secretDelete", Key { key })
            .map_err(Error::unavailable)
    }

    pub fn clipboard_text(&self) -> Result<Option<Secret<String>>, Error> {
        self.0
            .run_mobile_plugin::<SecretRead>("clipboardText", ())
            .map(|response| response.value)
            .map_err(Error::unavailable)
    }
}
