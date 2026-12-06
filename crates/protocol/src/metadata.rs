use opennas_core::RemotePath;
use time::OffsetDateTime;
use url::Url;

use crate::{TransportError, validated_href};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteEntry {
    pub path: RemotePath,
    pub is_dir: bool,
    pub len: Option<u64>,
    pub etag: Option<String>,
    pub modified: Option<OffsetDateTime>,
    raw_href: String,
}

impl RemoteEntry {
    /// Creates an entry with a validated server href and no optional metadata.
    pub fn from_href(base: &Url, raw_href: String) -> Result<Self, TransportError> {
        let (path, _) = validated_href(base, &raw_href)?;
        let path = path.ok_or_else(TransportError::invalid_href)?;
        Ok(Metadata::default().into_entry(path, raw_href))
    }

    pub fn raw_href(&self) -> &str {
        &self.raw_href
    }
}

#[derive(Debug, Default)]
pub(crate) struct Metadata {
    pub(crate) is_dir: Option<bool>,
    pub(crate) len: Option<u64>,
    pub(crate) etag: Option<String>,
    pub(crate) modified: Option<OffsetDateTime>,
}

impl Metadata {
    pub(crate) fn merge(&mut self, other: Self) {
        self.is_dir = self.is_dir.or(other.is_dir);
        self.len = self.len.or(other.len);
        self.etag = self.etag.take().or(other.etag);
        self.modified = self.modified.or(other.modified);
    }

    pub(crate) fn into_entry(self, path: RemotePath, raw_href: String) -> RemoteEntry {
        RemoteEntry {
            path,
            raw_href,
            is_dir: self.is_dir.unwrap_or(false),
            len: self.len,
            etag: self.etag,
            modified: self.modified,
        }
    }
}

pub(crate) fn parse_length(text: &str) -> Option<u64> {
    let text = text.trim_ascii();
    if !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit()) {
        text.parse().ok()
    } else {
        None
    }
}

/// Accepts a WebDAV entity tag that is safe to use as an HTTP header value.
pub fn parse_etag(text: &str) -> Option<String> {
    let text = text.trim_ascii();
    let tag = text.strip_prefix("W/").unwrap_or(text);
    let value = tag.strip_prefix('"')?.strip_suffix('"')?;
    // RFC 9110 etagc. Keep only the visible ASCII subset usable as a header.
    value
        .bytes()
        .all(|byte| byte == b'!' || (b'#'..=b'~').contains(&byte))
        .then(|| text.to_owned())
}

pub(crate) fn parse_modified(text: &str) -> Option<OffsetDateTime> {
    httpdate::parse_http_date(text.trim_ascii())
        .ok()
        .map(OffsetDateTime::from)
}
