use std::sync::{Arc, Mutex};

use opennas_core::StreamingHasher;

use crate::{FfiError, FfiHashResult};

#[derive(Debug, uniffi::Object)]
pub struct AssetHasher(Mutex<Option<StreamingHasher>>);

impl AssetHasher {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self(Mutex::new(Some(StreamingHasher::new()))))
    }
}

#[uniffi::export]
impl AssetHasher {
    pub fn update(&self, chunk: Vec<u8>) -> Result<(), FfiError> {
        let mut hasher = self.0.lock().map_err(|_| FfiError::runtime())?;
        hasher
            .as_mut()
            .ok_or(FfiError::HashFinished)?
            .update(&chunk);
        Ok(())
    }

    pub fn finish(&self) -> Result<FfiHashResult, FfiError> {
        let hasher = self.0.lock().map_err(|_| FfiError::runtime())?.take();
        let (hash, size) = hasher.ok_or(FfiError::HashFinished)?.finalize();
        Ok(FfiHashResult {
            sha256_hex: hash.to_string(),
            size,
        })
    }
}
