use std::{fmt, io, str::FromStr};

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sha2::{Digest, Sha256};

const BUFFER_SIZE: usize = 256 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ContentHash([u8; 32]);

impl ContentHash {
    pub const fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("expected a 64-digit hexadecimal SHA-256 hash")]
pub struct ContentHashError;

impl FromStr for ContentHash {
    type Err = ContentHashError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let mut bytes = [0; 32];
        hex::decode_to_slice(value, &mut bytes).map_err(|_| ContentHashError)?;
        Ok(Self(bytes))
    }
}

impl fmt::Display for ContentHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&hex::encode(self.0))
    }
}

impl Serialize for ContentHash {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for ContentHash {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer)?
            .parse()
            .map_err(serde::de::Error::custom)
    }
}

#[derive(Debug, Default)]
pub struct StreamingHasher {
    sha256: Sha256,
    bytes: u64,
}

impl StreamingHasher {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn update(&mut self, bytes: &[u8]) {
        self.sha256.update(bytes);
        self.bytes += bytes.len() as u64;
    }

    pub fn finalize(self) -> (ContentHash, u64) {
        (ContentHash(self.sha256.finalize().into()), self.bytes)
    }
}

/// Hashes a stream with a fixed 256 KiB buffer. `buf_size` limits the size of each read.
pub fn hash_reader<R: io::Read>(mut reader: R, buf_size: usize) -> io::Result<(ContentHash, u64)> {
    if buf_size == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "read buffer size must be nonzero",
        ));
    }
    let mut buffer = vec![0; BUFFER_SIZE];
    let buffer = &mut buffer[..buf_size.min(BUFFER_SIZE)];
    let mut hasher = StreamingHasher::new();
    loop {
        match reader.read(buffer) {
            Ok(0) => return Ok(hasher.finalize()),
            Ok(n) => hasher.update(&buffer[..n]),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }
}

/// Hashes an async stream with a fixed 256 KiB buffer.
#[cfg(feature = "tokio")]
pub async fn hash_async_reader<R: tokio::io::AsyncRead + Unpin>(
    mut reader: R,
) -> io::Result<(ContentHash, u64)> {
    use tokio::io::AsyncReadExt;

    let mut buffer = vec![0; BUFFER_SIZE];
    let mut hasher = StreamingHasher::new();
    loop {
        match reader.read(&mut buffer).await {
            Ok(0) => return Ok(hasher.finalize()),
            Ok(n) => hasher.update(&buffer[..n]),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    const EMPTY: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
    const ABC: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
    const PATTERN: &str = "fbbab289f7f94b25736c58be46a994c441fd02552cc6022352e3d86d2fab7c83";

    fn assert_hash(result: (ContentHash, u64), expected: &str, bytes: u64) {
        let (hash, count) = result;
        assert_eq!((hash.to_string().as_str(), count), (expected, bytes));
    }

    #[test]
    fn content_hash_uses_hex_in_display_and_serde() {
        let hash: ContentHash = ABC.to_uppercase().parse().unwrap();
        assert_eq!(hash.to_string(), ABC);
        assert_eq!(ContentHash::from_bytes(*hash.as_bytes()), hash);
        let json = serde_json::to_string(&hash).unwrap();
        assert_eq!(json, format!("\"{ABC}\""));
        assert_eq!(serde_json::from_str::<ContentHash>(&json).unwrap(), hash);
        for invalid in [
            "",
            "a",
            &ABC[..63],
            &format!("{ABC}00"),
            &"xy".repeat(32),
            &"é".repeat(32),
        ] {
            assert_eq!(invalid.parse::<ContentHash>(), Err(ContentHashError));
        }
        assert!(serde_json::from_str::<ContentHash>("[1,2,3]").is_err());
    }

    #[test]
    fn streaming_hasher_matches_known_vectors() {
        assert_hash(StreamingHasher::new().finalize(), EMPTY, 0);
        let mut hasher = StreamingHasher::new();
        hasher.update(b"a");
        hasher.update(b"");
        hasher.update(b"bc");
        assert_hash(hasher.finalize(), ABC, 3);

        let mut hasher = StreamingHasher::new();
        let pattern: Vec<u8> = (0..=255).collect();
        for _ in 0..4096 {
            hasher.update(&pattern);
        }
        assert_hash(hasher.finalize(), PATTERN, 1_048_576);
    }

    #[test]
    fn hash_reader_bounds_reads_and_hashes_known_vectors() {
        assert_hash(hash_reader(&b""[..], BUFFER_SIZE).unwrap(), EMPTY, 0);
        assert_hash(hash_reader(&b"abc"[..], 1).unwrap(), ABC, 3);

        struct PatternReader(usize);

        impl io::Read for PatternReader {
            fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
                assert_eq!(buffer.len(), BUFFER_SIZE);
                let len = buffer.len().min(1_048_576 - self.0);
                for (offset, byte) in buffer[..len].iter_mut().enumerate() {
                    *byte = (self.0 + offset) as u8;
                }
                self.0 += len;
                Ok(len)
            }
        }

        assert_hash(
            hash_reader(PatternReader(0), usize::MAX).unwrap(),
            PATTERN,
            1_048_576,
        );
    }

    #[test]
    fn reader_retries_interruption_and_propagates_other_errors() {
        use io::Read;

        struct ErrorOnce(Option<io::ErrorKind>);

        impl Read for ErrorOnce {
            fn read(&mut self, _buffer: &mut [u8]) -> io::Result<usize> {
                self.0.take().map_or(Ok(0), |kind| Err(kind.into()))
            }
        }

        let reader = ErrorOnce(Some(io::ErrorKind::Interrupted)).chain(b"abc".as_slice());
        assert_hash(hash_reader(reader, 3).unwrap(), ABC, 3);
        let reader = ErrorOnce(Some(io::ErrorKind::PermissionDenied));
        assert_eq!(
            hash_reader(reader, 3).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        assert_eq!(
            hash_reader(&b"abc"[..], 0).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
    }

    #[cfg(feature = "tokio")]
    #[test]
    fn async_reader_matches_known_vectors() {
        use std::{
            future::Future,
            pin::pin,
            task::{Context, Poll, Waker},
        };

        let pattern: Vec<u8> = (0..=255).cycle().take(1_048_576).collect();
        for (data, expected) in [
            (b"".as_slice(), EMPTY),
            (b"abc".as_slice(), ABC),
            (pattern.as_slice(), PATTERN),
        ] {
            let mut task = pin!(hash_async_reader(data));
            let Poll::Ready(result) = task.as_mut().poll(&mut Context::from_waker(Waker::noop()))
            else {
                panic!("in-memory reader unexpectedly suspended");
            };
            assert_hash(result.unwrap(), expected, data.len() as u64);
        }
    }
}
