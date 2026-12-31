//! Copies of remote files the user asks for. They never touch backup records.

use std::{io, path::PathBuf};

use futures_util::StreamExt;
use opennas_core::{ContentHash, RemotePath, StreamingHasher};
use opennas_protocol::{RemoteEntry, Transport};
use tokio::io::AsyncWriteExt;

use crate::{
    BackupError, CancellationToken, blocking,
    local::open_root,
    restore::{RestoreTemp, local_name},
};

/// Whether a path is inside the collection OpenNAS reserves for its own objects.
pub fn is_internal(path: &RemotePath) -> bool {
    path.segments()
        .first()
        .is_some_and(|segment| segment.as_str().eq_ignore_ascii_case(".opennas"))
}

/// Downloads one file into `dest_root` and returns the path it was published under.
///
/// The file is staged, checked for completeness and synced before it appears under
/// its own name, and it never replaces an existing file. No earlier hash is known
/// for it, so this isn't a verified restore.
pub async fn download_entry<T: Transport>(
    transport: &T,
    entry: &RemoteEntry,
    dest_root: PathBuf,
    cancel: &CancellationToken,
) -> Result<PathBuf, BackupError> {
    if is_internal(&entry.path) {
        return Err(BackupError::Local(io::ErrorKind::InvalidInput));
    }
    // An entry built from an href alone doesn't say whether it is a collection.
    let current = tokio::select! {
        biased;
        () = cancel.cancelled() => return Err(BackupError::Cancelled),
        found = transport.stat_entry(entry) => found?.ok_or(BackupError::ItemUnavailable)?,
    };
    if current.is_dir {
        return Err(BackupError::Local(io::ErrorKind::InvalidInput));
    }
    let root = std::path::absolute(dest_root)?;
    let staging_root = root.clone();
    let (temp, file) = blocking(move || RestoreTemp::new(open_root(&staging_root)?)).await?;
    let hash = fetch(transport, &current, file, cancel).await?;

    let target = RemotePath::parse(&local_name(current.path.file_name()))?;
    let cancel = cancel.clone();
    let (_, name) = blocking(move || temp.persist_noclobber(&target, hash, &cancel)).await?;
    Ok(root.join(name))
}

/// Streams a complete body into a staged file, syncs it and returns its hash.
pub(crate) async fn fetch<T: Transport>(
    transport: &T,
    entry: &RemoteEntry,
    file: std::fs::File,
    cancel: &CancellationToken,
) -> Result<ContentHash, BackupError> {
    let mut file = tokio::fs::File::from_std(file);
    let mut hasher = StreamingHasher::new();
    let mut received = 0_u64;
    let expected = tokio::select! {
        biased;
        () = cancel.cancelled() => return Err(BackupError::Cancelled),
        result = async {
            let (metadata, mut body) = transport.get_entry_stream(entry).await?;
            while let Some(chunk) = body.next().await {
                let chunk = chunk?;
                file.write_all(&chunk).await?;
                hasher.update(&chunk);
                received += chunk.len() as u64;
            }
            Ok::<_, BackupError>(metadata.len)
        } => result?,
    };
    if expected.is_some_and(|expected| expected != received) {
        return Err(BackupError::Integrity);
    }
    file.sync_all().await?;
    Ok(hasher.finalize().0)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::{fs, path::Path, sync::Arc};

    use opennas_core::ErrorKind;

    use super::*;
    use crate::testing::{FakeTransport, Fault, Gate, Operation};

    fn entry(dav: &FakeTransport, href: &str) -> RemoteEntry {
        RemoteEntry::from_href(dav.base_url(), href.into()).unwrap()
    }

    async fn download(dav: &FakeTransport, href: &str, to: &Path) -> Result<PathBuf, BackupError> {
        let token = CancellationToken::new();
        download_entry(dav, &entry(dav, href), to.to_owned(), &token).await
    }

    fn names(folder: &Path) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(folder)
            .unwrap()
            .map(|item| item.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    #[tokio::test]
    async fn saves_a_copy_without_replacing_a_different_file() {
        let dav = FakeTransport::default();
        dav.seed_href("/dav/test/Family/note.txt".into(), &b"from the NAS"[..]);
        let folder = tempfile::tempdir().unwrap();
        fs::write(folder.path().join("note.txt"), b"already here").unwrap();

        let saved = download(&dav, "/dav/test/Family/note.txt", folder.path())
            .await
            .unwrap();
        assert_ne!(saved.file_name().unwrap(), "note.txt");
        assert_eq!(fs::read(&saved).unwrap(), b"from the NAS");
        assert_eq!(
            fs::read(folder.path().join("note.txt")).unwrap(),
            b"already here"
        );
        assert_eq!(names(folder.path()).len(), 2);
    }

    #[tokio::test]
    async fn refuses_collections_internal_objects_and_missing_files() {
        let dav = FakeTransport::default();
        dav.seed_href("/dav/test/Family/note.txt".into(), &b"x"[..]);
        dav.seed_href("/dav/test/.OpenNAS/tmp/part".into(), &b"x"[..]);
        let folder = tempfile::tempdir().unwrap();
        for (href, kind) in [
            ("/dav/test/Family", ErrorKind::InvalidInput),
            ("/dav/test/.OpenNAS/tmp/part", ErrorKind::InvalidInput),
            ("/dav/test/gone.txt", ErrorKind::NotFound),
        ] {
            let error = download(&dav, href, folder.path()).await.unwrap_err();
            assert_eq!(error.kind(), kind, "{href}");
        }
        assert!(dav.calls(Operation::Get).is_empty());
        assert!(names(folder.path()).is_empty());
    }

    #[tokio::test]
    async fn a_short_body_never_appears_as_a_file() {
        let dav = FakeTransport::default();
        dav.seed_href("/dav/test/video.mp4".into(), &b"complete body"[..]);
        dav.inject(Operation::Get, 1, Fault::TruncateBody);
        let folder = tempfile::tempdir().unwrap();
        let error = download(&dav, "/dav/test/video.mp4", folder.path())
            .await
            .unwrap_err();
        assert_eq!(error.kind(), ErrorKind::Integrity);
        assert!(names(folder.path()).is_empty());
    }

    #[tokio::test]
    async fn cancelling_a_transfer_removes_the_staged_file() {
        let dav = FakeTransport::default();
        dav.seed_href("/dav/test/video.mp4".into(), &b"body"[..]);
        let gate = Arc::new(Gate::default());
        dav.inject(Operation::Get, 1, Fault::Block(Arc::clone(&gate)));
        let folder = tempfile::tempdir().unwrap();
        let token = CancellationToken::new();
        let running = tokio::spawn({
            let (dav, token, to) = (dav.clone(), token.clone(), folder.path().to_owned());
            async move {
                let entry = entry(&dav, "/dav/test/video.mp4");
                download_entry(&dav, &entry, to, &token).await
            }
        });
        gate.reached().await;
        token.cancel();
        assert!(matches!(
            running.await.unwrap(),
            Err(BackupError::Cancelled)
        ));
        assert!(names(folder.path()).is_empty());
    }
}
