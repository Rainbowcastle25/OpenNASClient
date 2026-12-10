use std::{borrow::Cow, fmt, path::PathBuf, str::FromStr};

use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};
use unicode_normalization::UnicodeNormalization;
use url::Url;

const MAX_SEGMENT_BYTES: usize = 255;
const MAX_PATH_BYTES: usize = 4096;
const WINDOWS_RESERVED: [char; 7] = ['<', '>', ':', '"', '|', '?', '*'];

// RFC 3986 pchar, excluding percent escapes supplied by the input itself.
const SEGMENT_ENCODE_SET: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~')
    .remove(b'!')
    .remove(b'$')
    .remove(b'&')
    .remove(b'\'')
    .remove(b'(')
    .remove(b')')
    .remove(b'*')
    .remove(b'+')
    .remove(b',')
    .remove(b';')
    .remove(b'=')
    .remove(b':')
    .remove(b'@');

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum PathError {
    #[error("path contains an empty or dot segment")]
    EmptyOrDotSegment,
    #[error("segment contains a path separator or control character")]
    InvalidCharacter,
    #[error("segment ends in a dot or space")]
    TrailingDotOrSpace,
    #[error("segment exceeds 255 UTF-8 bytes")]
    SegmentTooLong,
    #[error("path exceeds 4096 UTF-8 bytes")]
    PathTooLong,
    #[error("href is not a valid absolute URL or path")]
    InvalidHref,
    #[error("href path contains an invalid escape or invalid UTF-8")]
    InvalidEncoding,
    #[error("href is outside the configured base")]
    OutsideBase,
    #[error("segment cannot be used for a local restore")]
    InvalidRestoreName,
}

/// One UTF-8 remote path segment in Unicode NFC.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PathSegment(String);

impl PathSegment {
    pub fn parse(segment: &str) -> Result<Self, PathError> {
        if segment.len() > MAX_SEGMENT_BYTES {
            return Err(PathError::SegmentTooLong);
        }
        let normalized: String = segment.nfc().collect();
        if normalized.len() > MAX_SEGMENT_BYTES {
            return Err(PathError::SegmentTooLong);
        }
        validate_segment_structure(&normalized)?;
        if normalized.ends_with(['.', ' ']) {
            return Err(PathError::TrailingDotOrSpace);
        }
        Ok(Self(normalized))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Maps a validated remote segment to a filename usable on Windows.
    pub fn portable_restore_name(&self) -> String {
        let mut name = self.0.replace(WINDOWS_RESERVED, "_");
        if is_windows_device(&name) {
            let end_of_stem = name.find('.').unwrap_or(name.len());
            name.insert(end_of_stem, '_');
            name.truncate(name.floor_char_boundary(MAX_SEGMENT_BYTES));
            name.truncate(name.trim_end_matches(['.', ' ']).len());
        }
        name
    }
}

impl FromStr for PathSegment {
    type Err = PathError;

    fn from_str(segment: &str) -> Result<Self, Self::Err> {
        Self::parse(segment)
    }
}

impl fmt::Display for PathSegment {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A nonempty sequence of validated segments relative to the configured base.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RemotePath(Vec<PathSegment>);

impl RemotePath {
    pub fn parse(path: &str) -> Result<Self, PathError> {
        if path.len() > MAX_PATH_BYTES {
            return Err(PathError::PathTooLong);
        }
        let segments = path
            .split('/')
            .map(PathSegment::parse)
            .collect::<Result<_, _>>()?;
        Self::from_segments(segments)
    }

    pub fn segments(&self) -> &[PathSegment] {
        &self.0
    }

    pub fn parent(&self) -> Option<Self> {
        let (_, parent) = self.0.split_last()?;
        (!parent.is_empty()).then(|| Self(parent.to_vec()))
    }

    pub fn join(&self, segment: &PathSegment) -> Result<Self, PathError> {
        let mut segments = self.0.clone();
        segments.push(segment.clone());
        Self::from_segments(segments)
    }

    pub fn file_name(&self) -> &PathSegment {
        // Every constructor creates at least one segment.
        &self.0[self.0.len() - 1]
    }

    pub fn with_conflict_suffix(&self, n: u32) -> Result<Self, PathError> {
        let name = self.file_name().as_str();
        let suffixed = match name.rsplit_once('.') {
            Some((stem, ext)) if !stem.is_empty() => format!("{stem} ({n}).{ext}"),
            _ => format!("{name} ({n})"),
        };
        let mut segments = self.0.clone();
        let name_index = segments.len() - 1;
        segments[name_index] = PathSegment::parse(&suffixed)?;
        Self::from_segments(segments)
    }

    /// Appends this path to a base URL validated by `ServerConfig`.
    pub fn to_url(&self, base: &Url) -> Url {
        let base_path = base.path();
        let mut path = base_path.strip_suffix('/').unwrap_or(base_path).to_owned();
        for segment in &self.0 {
            path.push('/');
            path.extend(utf8_percent_encode(segment.as_str(), SEGMENT_ENCODE_SET));
        }
        let mut url = base.clone();
        url.set_path(&path);
        url
    }

    /// Decodes a WebDAV href relative to a validated base. The base itself has no relative path.
    pub fn from_href(base: &Url, href: &str) -> Result<Option<Self>, PathError> {
        if base.scheme() != "https" || !base.has_host() {
            return Err(PathError::InvalidHref);
        }
        let raw_path = href_path(base, href)?;
        let mut href_segments = decoded_segments(raw_path)?;
        for base_segment in decoded_segments(base.path())? {
            let base_segment = base_segment?;
            let href_segment = href_segments.next().transpose()?;
            // Compare decoded bytes before NFC so a differently named base never aliases ours.
            if href_segment.as_deref() != Some(base_segment.as_ref()) {
                return Err(PathError::OutsideBase);
            }
        }

        let mut relative = Vec::new();
        let mut remaining = MAX_PATH_BYTES;
        for segment in href_segments {
            let segment = segment?;
            let bytes = segment.len() + usize::from(!relative.is_empty());
            remaining = remaining.checked_sub(bytes).ok_or(PathError::PathTooLong)?;
            relative.push(PathSegment::parse(&segment)?);
        }
        if relative.is_empty() {
            Ok(None)
        } else {
            Self::from_segments(relative).map(Some)
        }
    }

    /// Builds a portable local restore path. The restore caller must enforce symlink safety.
    pub fn to_local_relative(&self) -> Result<PathBuf, PathError> {
        let mut relative = PathBuf::new();
        for segment in &self.0 {
            let name = segment.as_str();
            if name.contains(WINDOWS_RESERVED) || is_windows_device(name) {
                return Err(PathError::InvalidRestoreName);
            }
            relative.push(name);
        }
        Ok(relative)
    }

    fn from_segments(segments: Vec<PathSegment>) -> Result<Self, PathError> {
        if segments.is_empty() {
            return Err(PathError::EmptyOrDotSegment);
        }
        let len = segments.iter().map(|s| s.as_str().len()).sum::<usize>() + segments.len() - 1;
        if len > MAX_PATH_BYTES {
            return Err(PathError::PathTooLong);
        }
        Ok(Self(segments))
    }
}

impl FromStr for RemotePath {
    type Err = PathError;

    fn from_str(path: &str) -> Result<Self, Self::Err> {
        Self::parse(path)
    }
}

impl fmt::Display for RemotePath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut segments = self.0.iter();
        if let Some(first) = segments.next() {
            first.fmt(f)?;
        }
        for segment in segments {
            write!(f, "/{segment}")?;
        }
        Ok(())
    }
}

fn validate_segment_structure(segment: &str) -> Result<(), PathError> {
    if matches!(segment, "" | "." | "..") {
        return Err(PathError::EmptyOrDotSegment);
    }
    if segment.contains(['/', '\\']) || segment.chars().any(char::is_control) {
        return Err(PathError::InvalidCharacter);
    }
    Ok(())
}

fn href_path<'a>(base: &Url, href: &'a str) -> Result<&'a str, PathError> {
    if href.contains([' ', '\\', '?', '#']) || href.chars().any(char::is_control) {
        return Err(PathError::InvalidHref);
    }
    if href.starts_with('/') {
        return Ok(href);
    }

    // The URL parser normalizes dot segments. Keep the original path and parse just the origin.
    let (scheme, authority_and_path) = href.split_once("://").ok_or(PathError::InvalidHref)?;
    if !scheme.eq_ignore_ascii_case(base.scheme()) {
        return Err(PathError::OutsideBase);
    }
    let authority_end = authority_and_path
        .find('/')
        .unwrap_or(authority_and_path.len());
    let (authority, path) = authority_and_path.split_at(authority_end);
    if authority.is_empty() || authority.contains('@') {
        return Err(PathError::InvalidHref);
    }
    let origin_url =
        Url::parse(&href[..href.len() - path.len()]).map_err(|_| PathError::InvalidHref)?;
    if origin_url.origin() != base.origin() {
        return Err(PathError::OutsideBase);
    }
    Ok(if path.is_empty() { "/" } else { path })
}

fn decoded_segments(
    path: &str,
) -> Result<impl Iterator<Item = Result<Cow<'_, str>, PathError>>, PathError> {
    let body = path.strip_prefix('/').ok_or(PathError::InvalidHref)?;
    // A single trailing slash is the WebDAV collection delimiter.
    Ok(body.split_terminator('/').map(decode_segment))
}

fn decode_segment(segment: &str) -> Result<Cow<'_, str>, PathError> {
    for (index, _) in segment.match_indices('%') {
        let hex = segment
            .as_bytes()
            .get(index + 1..index + 3)
            .ok_or(PathError::InvalidEncoding)?;
        if !hex.iter().all(u8::is_ascii_hexdigit) {
            return Err(PathError::InvalidEncoding);
        }
    }
    let decoded = percent_decode_str(segment)
        .decode_utf8()
        .map_err(|_| PathError::InvalidEncoding)?;
    validate_segment_structure(&decoded)?;
    Ok(decoded)
}

pub(crate) fn validate_base_path(path: &str) -> Result<(), PathError> {
    decoded_segments(path)?.try_for_each(|segment| segment.map(|_| ()))
}

fn is_windows_device(name: &str) -> bool {
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end_matches(' ')
        .to_ascii_uppercase();
    if matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) {
        return true;
    }
    let number = stem
        .strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"));
    matches!(
        number,
        Some("1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³")
    )
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use proptest::{collection, prelude::*, test_runner::RngSeed};

    use super::*;

    fn base() -> Url {
        Url::parse("https://nas.test/dav/test").unwrap()
    }

    #[test]
    fn rejects_invalid_remote_paths_and_segments() {
        for path in [
            "", "/a", "a/", "a//b", ".", "..", "a/./b", "a/../b", "a\\b", "a/ /b", "a /b", "a./b",
        ] {
            assert!(RemotePath::parse(path).is_err(), "{path:?}");
        }
        assert!(PathSegment::parse("a/b").is_err());
        for control in ('\0'..='\u{1f}').chain('\u{7f}'..='\u{9f}') {
            let path = format!("first{control}last");
            assert_eq!(PathSegment::parse(&path), Err(PathError::InvalidCharacter));
            assert_eq!(RemotePath::parse(&path), Err(PathError::InvalidCharacter));
        }
    }

    #[test]
    fn checks_utf8_byte_limits_before_and_after_normalization() {
        let longest_segment = "a".repeat(255);
        assert!(PathSegment::parse(&longest_segment).is_ok());
        assert_eq!(
            PathSegment::parse(&"é".repeat(128)),
            Err(PathError::SegmentTooLong)
        );
        // U+0344 expands from two bytes to four under NFC.
        assert_eq!(
            PathSegment::parse(&"\u{0344}".repeat(64)),
            Err(PathError::SegmentTooLong)
        );
        assert_eq!(
            PathSegment::parse(&"e\u{301}".repeat(86)),
            Err(PathError::SegmentTooLong)
        );
        let maximum = format!(
            "{}/{}/a",
            vec![longest_segment.clone(); 15].join("/"),
            "b".repeat(254)
        );
        assert_eq!(maximum.len(), 4096);
        let path = RemotePath::parse(&maximum).unwrap();
        assert_eq!(
            RemotePath::parse(&(maximum + "a")),
            Err(PathError::PathTooLong)
        );
        assert_eq!(
            RemotePath::parse(&vec!["\u{0344}".repeat(63); 17].join("/")),
            Err(PathError::PathTooLong)
        );
        assert_eq!(
            path.join(&PathSegment::parse("a").unwrap()),
            Err(PathError::PathTooLong)
        );
        assert_eq!(path.with_conflict_suffix(2), Err(PathError::PathTooLong));
        assert_eq!(
            RemotePath::parse(&longest_segment)
                .unwrap()
                .with_conflict_suffix(2),
            Err(PathError::SegmentTooLong)
        );
    }

    #[test]
    fn normalizes_nfc_and_preserves_valid_dot_names() {
        let path = RemotePath::parse("Cafe\u{301}/.opennas/a..b").unwrap();
        assert_eq!(path.to_string(), "Café/.opennas/a..b");
        assert_eq!(path.segments().len(), 3);
        assert_eq!(path.file_name().as_str(), "a..b");
        assert_eq!(path.parent().unwrap().join(path.file_name()), Ok(path));
        assert_eq!(RemotePath::parse(".opennas").unwrap().parent(), None);
    }

    #[test]
    fn inserts_conflict_suffix_before_the_last_extension() {
        for (name, expected) in [
            ("photos/IMG_1.HEIC", "photos/IMG_1 (2).HEIC"),
            ("archive.tar.gz", "archive.tar (2).gz"),
            (".env", ".env (2)"),
            (".config.json", ".config (2).json"),
            ("notes", "notes (2)"),
        ] {
            let path = RemotePath::parse(name).unwrap();
            assert_eq!(path.with_conflict_suffix(2).unwrap().to_string(), expected);
        }
    }

    #[test]
    fn encodes_segments_without_affecting_origin_or_url_components() {
        let base = Url::parse("https://nas.test:8443/dav%20root/").unwrap();
        let path = RemotePath::parse("Café/!$&'()*+,;=:@ -._~%?#[]|^").unwrap();
        let url = path.to_url(&base);
        assert_eq!(
            url.as_str(),
            "https://nas.test:8443/dav%20root/Caf%C3%A9/!$&'()*+,;=:@%20-._~%25%3F%23%5B%5D%7C%5E"
        );
        assert_eq!(RemotePath::from_href(&base, url.as_str()), Ok(Some(path)));
    }

    #[test]
    fn href_matches_decoded_base_by_segment_and_decodes_only_once() {
        let base = base();
        for href in [
            "/dav/test",
            "/dav/test/",
            "/d%61v/t%65st/",
            "HTTPS://NAS.TEST:443/dav/test/",
        ] {
            assert_eq!(RemotePath::from_href(&base, href), Ok(None), "{href}");
        }
        let expected = RemotePath::parse("Café/%2F/%2e%2e/a+b").unwrap();
        for href in [
            "/dav/test/Cafe%CC%81/%252F/%252e%252e/a+b/",
            "https://nas.test/dav/test/Caf%C3%A9/%252F/%252e%252e/a%2Bb",
        ] {
            assert_eq!(
                RemotePath::from_href(&base, href),
                Ok(Some(expected.clone())),
                "{href}"
            );
        }
        let nfd_base = Url::parse("https://nas.test/dav/Cafe%CC%81/").unwrap();
        assert_eq!(
            RemotePath::from_href(&nfd_base, "/dav/Caf%C3%A9/file"),
            Err(PathError::OutsideBase)
        );
        let root = Url::parse("https://nas.test/").unwrap();
        assert_eq!(RemotePath::from_href(&root, "https://nas.test"), Ok(None));
        assert_eq!(
            RemotePath::from_href(&root, "/file"),
            Ok(Some(RemotePath::parse("file").unwrap()))
        );
    }

    #[test]
    fn rejects_untrusted_hrefs_before_url_normalization() {
        let base = base();
        for href in [
            "",
            "file",
            "dav/test/a",
            "/",
            "/dav",
            "/dav/test2/x",
            "/dav/TEST/x",
            "/dav/test//",
            "/dav/test//file",
            "//nas.test/dav/test/file",
            "https://nas.test//dav/test/file",
            "https://nas.test/dav/test/a/../file",
            "https://nas.test/dav/test/a/%2e%2E/file",
            "https://nas.test/dav/test/%2e/file",
            "https://nas.test/dav/test/./file",
            "/dav/test/%2e./file",
            "/dav/test/.%2E/file",
            "/dav/%74est%2Fx",
            "/dav/test/a%2fb",
            "/dav/test/a%2Fb",
            "/dav/test/a%5Cb",
            "/dav/test/a%00b",
            "/dav/test/a%1Fb",
            "/dav/test/%C2%85",
            "/dav/test/%7f",
            "/dav/test/%C0%AF",
            "/dav/test/%FF",
            "/dav/test/a%",
            "/dav/test/a%0",
            "/dav/test/a%GG",
            "/dav/test/ends%20",
            "/dav/test/ends%2e",
            "/dav/test/a?",
            "/dav/test/a#",
            "/dav/test/a\\b",
            "/dav/test/a\tb",
            "/dav/test/a b",
            "http://nas.test/dav/test/x",
            "blob:https://nas.test/dav/test/x",
            "https://other.test/dav/test/x",
            "https://nas.test:8443/dav/test/x",
            "https:///nas.test/dav/test/x",
            "https:/nas.test/dav/test/x",
            " https://nas.test/dav/test/x",
            "https://@nas.test/dav/test/x",
            "https://user:password@nas.test/dav/test/x",
        ] {
            assert!(RemotePath::from_href(&base, href).is_err(), "{href:?}");
        }
        let oversized = format!("/dav/test/{}", "%C3%A9".repeat(128));
        assert_eq!(
            RemotePath::from_href(&base, &oversized),
            Err(PathError::SegmentTooLong)
        );
        let oversized = format!("/dav/test/{}", vec!["a".repeat(255); 17].join("/"));
        assert_eq!(
            RemotePath::from_href(&base, &oversized),
            Err(PathError::PathTooLong)
        );
    }

    #[test]
    fn windows_device_names_and_drive_prefixes_are_rejected_for_restore() {
        let mut reserved = [
            "CON",
            "prn",
            "Aux.jpg",
            "NUL.tar.gz",
            "LPT¹",
            "COM².txt",
            "com³",
            "CON .txt",
            "CONIN$",
            "CONOUT$",
            "C:local",
            "file:stream",
            "bad?name",
            "a<b",
            "a>b",
            "a\"b",
            "a|b",
            "a*b",
        ]
        .map(str::to_owned)
        .to_vec();
        for number in 1..=9 {
            reserved.push(format!("CoM{number}"));
            reserved.push(format!("lPt{number}.jpg"));
        }
        for name in reserved {
            let path = RemotePath::parse(&format!("{name}/file")).unwrap();
            assert_eq!(
                path.to_local_relative(),
                Err(PathError::InvalidRestoreName),
                "{name:?}"
            );
        }
        for name in ["a/COM10.jpg", "a/.NUL", "a/LPT0", "a/NUL-folder", "a/Café"] {
            let path = RemotePath::parse(name).unwrap();
            let expected: PathBuf = name.split('/').collect();
            assert_eq!(path.to_local_relative(), Ok(expected));
        }
    }

    fn path_strategy() -> impl Strategy<Value = String> {
        let char_in_segment = any::<char>().prop_filter("valid segment character", |c| {
            !c.is_control() && !matches!(c, '/' | '\\')
        });
        let segment = prop_oneof![
            collection::vec(char_in_segment, 1..24)
                .prop_map(|chars| chars.into_iter().collect::<String>()),
            prop::sample::select(vec![
                "Cafe\u{301}",
                "!$&'()*+,;=:@",
                ".env",
                "%2F",
                "%2e%2e",
                "a..b",
                "x?#[a]",
                "space in name"
            ])
            .prop_map(str::to_owned),
        ];
        collection::vec(
            segment.prop_filter("valid segment ending", |s| !s.ends_with(['.', ' '])),
            1..8,
        )
        .prop_map(|segments| segments.join("/"))
    }

    fn assert_segments_safe(path: &RemotePath) -> Result<(), TestCaseError> {
        for segment in path.segments() {
            let segment = segment.as_str();
            prop_assert!(!matches!(segment, "" | "." | ".."));
            prop_assert!(!segment.contains(['/', '\\']));
            prop_assert!(!segment.chars().any(char::is_control));
            prop_assert!(!segment.ends_with(['.', ' ']));
        }
        Ok(())
    }

    proptest! {
        #![proptest_config(ProptestConfig {
            cases: 512,
            rng_seed: RngSeed::Fixed(0x3813_9826),
            ..ProptestConfig::default()
        })]

        #[test]
        fn display_and_href_round_trip(input in path_strategy(), suffix in any::<u32>()) {
            let path = RemotePath::parse(&input).unwrap();
            assert_segments_safe(&path)?;
            prop_assert_eq!(RemotePath::parse(&path.to_string()), Ok(path.clone()));
            if let Some(parent) = path.parent() {
                assert_segments_safe(&parent)?;
                prop_assert_eq!(parent.join(path.file_name()), Ok(path.clone()));
            }
            assert_segments_safe(&path.with_conflict_suffix(suffix).unwrap())?;
            for base in [base(), Url::parse("https://[::1]:8443/").unwrap(), Url::parse("https://nas.test/d%61v/%E7%85%A7%E7%89%87/").unwrap()] {
                let url = path.to_url(&base);
                prop_assert_eq!(url.origin(), base.origin());
                prop_assert!(!url.path().split('/').any(|s| matches!(s, "." | "..")));
                prop_assert_eq!(RemotePath::from_href(&base, url.as_str()), Ok(Some(path.clone())));
                prop_assert_eq!(RemotePath::from_href(&base, url.path()), Ok(Some(path.clone())));
            }
        }

        #[test]
        fn any_accepted_untrusted_input_has_safe_segments(input in any::<String>()) {
            if let Ok(path) = RemotePath::parse(&input) {
                assert_segments_safe(&path)?;
            }
            let href = format!("https://nas.test/dav/test/{input}");
            if let Ok(Some(path)) = RemotePath::from_href(&base(), &href) {
                assert_segments_safe(&path)?;
            }
        }
    }
}
