use std::{marker::PhantomData, path::Path};

use opennas_core::Secret;
use tauri::{Runtime, plugin::PluginApi};

use crate::Error;

#[derive(Debug)]
pub struct OpennasAndroid<R: Runtime>(PhantomData<fn() -> R>);

pub(super) fn init<R: Runtime>(_api: PluginApi<R, ()>) -> Result<OpennasAndroid<R>, Error> {
    Ok(OpennasAndroid(PhantomData))
}

impl<R: Runtime> OpennasAndroid<R> {
    pub fn secret_get(&self, _key: &str) -> Result<Option<Secret<String>>, Error> {
        Err(Error::Unsupported)
    }

    pub fn secret_set(&self, _key: &str, _value: &Secret<String>) -> Result<(), Error> {
        Err(Error::Unsupported)
    }

    pub fn secret_delete(&self, _key: &str) -> Result<(), Error> {
        Err(Error::Unsupported)
    }

    pub fn clipboard_text(&self) -> Result<Option<Secret<String>>, Error> {
        Err(Error::Unsupported)
    }

    pub fn import_document(&self, _uri: &str, _destination: &Path) -> Result<u64, Error> {
        Err(Error::Unsupported)
    }

    pub fn open_document(&self, _source: &Path) -> Result<bool, Error> {
        Err(Error::Unsupported)
    }

    pub fn export_document(&self, _source: &Path, _uri: &str) -> Result<(), Error> {
        Err(Error::Unsupported)
    }
}
