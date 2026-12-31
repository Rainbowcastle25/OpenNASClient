use std::{collections::HashMap, fs, path::Path};

use opennas_backup::{BackupError, CancellationToken, RestoreRequest, RestoreSelection};
use opennas_core::{ErrorKind, RemotePath};
use opennas_integration_tests::{Fixture, docker_webdav, hash, hash_file, run, seed};
use opennas_protocol::{MAX_LISTED_ENTRIES, Transport};

use crate::fault_proxy::{Action, FaultProxy, Rule};

#[tokio::test]
async fn folders_with_tens_of_thousands_of_files_are_listed_from_apache() {
    let fixture = Fixture::new("big-folder");
    // (files, complete) on either side of the 50,000 entries an app asks for.
    for (files, complete) in [(12_000, true), (50_000, false)] {
        let name = format!("{}-{files}", fixture.label);
        let script = format!(
            "mkdir -p /srv/dav/test/{name}/Album && cd /srv/dav/test/{name} && seq -f 'IMG_%05g.JPG' {files} | xargs touch"
        );
        let output = docker_webdav(&["sh", "-ec", &script]).unwrap();
        assert!(output.status.success());
        // Making the files can take as long as Apache keeps an idle connection, so a
        // reused one could close just as the request goes out.
        let transport = fixture
            .env
            .transport(fixture.env.base.clone(), &fixture.label, false);
        let listed = transport
            .list(&RemotePath::parse(&name).unwrap(), MAX_LISTED_ENTRIES)
            .await
            .unwrap();
        assert_eq!(listed.entries.len(), (files + 1).min(MAX_LISTED_ENTRIES));
        assert_eq!(listed.truncated, !complete);
        let folders: Vec<_> = listed
            .entries
            .iter()
            .filter(|entry| entry.is_dir)
            .map(|entry| entry.path.to_string())
            .collect();
        assert_eq!(folders, [format!("{name}/Album")]);
        let cleanup = format!("rm -r /srv/dav/test/{name}");
        assert!(
            docker_webdav(&["sh", "-ec", &cleanup])
                .unwrap()
                .status
                .success()
        );
    }
}

#[tokio::test]
async fn r3_4_restores_a_listed_nfd_directory_directly() {
    let fixture = Fixture::new("nfd-directory");
    let raw = fixture.env.raw();
    let name = format!("{}-Cafe\u{301}", fixture.label);
    let file = "original.txt";
    let data = b"only the decomposed remote directory exists";
    raw.seed(&format!("{name}/{file}"), data).await;
    let transport = fixture
        .env
        .transport(fixture.env.base.clone(), &fixture.label, false);
    let directory = transport
        .list_base(10_000)
        .await
        .unwrap()
        .entries
        .into_iter()
        .find(|entry| entry.path.to_string() == format!("{}-Café", fixture.label))
        .unwrap();
    assert!(directory.is_dir);
    assert!(
        directory
            .raw_href()
            .to_ascii_lowercase()
            .contains("cafe%cc%81")
    );
    let children = transport.list_entry(&directory, 10).await.unwrap().entries;
    assert_eq!(children.len(), 1);

    let engine = fixture.engine();
    engine.start().await.unwrap();
    let dest = tempfile::tempdir().unwrap();
    let summary = engine
        .restore(
            RestoreRequest {
                selection: RestoreSelection::RemoteDirectory {
                    directory: directory.clone(),
                    hashes_by_href: HashMap::from([(children[0].raw_href().into(), hash(data))]),
                },
                dest_root: dest.path().to_owned(),
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!((summary.restored, summary.already_present), (1, 0));
    let restored = dest.path().join(directory.path.to_string()).join(file);
    assert_eq!(fs::read(&restored).unwrap(), data);
    assert_eq!(hash_file(&restored), hash(data));
}

#[tokio::test]
async fn malformed_and_foreign_propfind_hrefs_are_omitted_from_listing_and_restore() {
    let fixture = Fixture::new("hrefs");
    let directory = format!("{}/Files", fixture.folder());
    let prefix = format!("/dav/test/{directory}");
    let hrefs = vec![
        format!("{prefix}/../outside.txt"),
        format!("{prefix}/%2e%2e/outside.txt"),
        format!("{prefix}/separator%2Foutside.txt"),
        format!("/dav/other/{}/outside.txt", fixture.label),
        format!("https://localhost:8443{prefix}/foreign-host.txt"),
    ];
    let other = fixture.env.other();
    let foreign_path = format!("{}/outside.txt", fixture.label);
    other.seed(&foreign_path, b"foreign bytes").await;
    let before = other.snapshot(&fixture.label).await;
    let proxy = FaultProxy::start(
        &fixture.env,
        vec![
            Rule::new(
                "PROPFIND",
                format!("{prefix}/"),
                1,
                Action::AppendPropfindResponses(hrefs.clone()),
            ),
            Rule::new(
                "PROPFIND",
                format!("{prefix}/"),
                2,
                Action::AppendPropfindResponses(hrefs),
            ),
        ],
    )
    .await;
    let engine = fixture.engine_to(proxy.url(), false);
    engine.start().await.unwrap();
    let name = "safe.txt";
    let data = b"one legitimate file";
    fixture.seed(name, data);
    let id = fixture.enqueue(&engine, name).await;
    assert_eq!(run(&engine).await.verified, 1);

    let path = RemotePath::parse(&directory).unwrap();
    let transport = fixture.env.transport(proxy.url(), &fixture.label, false);
    let entry = transport
        .list(&path.parent().unwrap(), 10)
        .await
        .unwrap()
        .entries
        .into_iter()
        .find(|entry| entry.path == path)
        .unwrap();
    let listing = transport.list(&path, 10).await.unwrap();
    assert_eq!(listing.skipped_invalid, 5);
    assert!(!listing.truncated);
    assert_eq!(listing.entries.len(), 1);
    assert_eq!(
        listing.entries[0].path.to_string(),
        format!("{directory}/{name}")
    );

    let sandbox = tempfile::tempdir().unwrap();
    let outside = sandbox.path().join("outside.txt");
    fs::write(&outside, b"outside guard").unwrap();
    let dest = sandbox.path().join("restore");
    fs::create_dir(&dest).unwrap();
    let summary = engine
        .restore(
            RestoreRequest {
                selection: RestoreSelection::RemoteDirectory {
                    directory: entry,
                    hashes_by_href: HashMap::new(),
                },
                dest_root: dest.clone(),
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!((summary.restored, summary.already_present), (1, 0));
    let restored = dest.join(directory).join(name);
    assert_eq!(fs::read(&restored).unwrap(), data);
    assert_eq!(hash_file(&restored), hash(data));
    assert_eq!(entries(sandbox.path()), ["outside.txt", "restore"]);
    assert_eq!(entries(&dest), [fixture.folder()]);
    assert_eq!(entries(&dest.join(fixture.folder())), ["Files"]);
    assert_eq!(entries(restored.parent().unwrap()), [name]);
    assert_eq!(fs::read(outside).unwrap(), b"outside guard");
    assert_eq!(proxy.hits().len(), 2);
    assert!(
        proxy
            .hits()
            .iter()
            .all(|hit| hit.upstream_status == Some(207))
    );
    assert_eq!(other.snapshot(&fixture.label).await, before);
    fixture.assert_backups(&[(id, name)]).await;
}

fn entries(root: &Path) -> Vec<String> {
    let mut entries: Vec<_> = fs::read_dir(root)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    entries.sort_unstable();
    entries
}

#[tokio::test]
async fn restore_refuses_a_preplanted_destination_symlink() {
    let fixture = Fixture::new("restore-link");
    let engine = fixture.engine();
    engine.start().await.unwrap();
    let name = "nested/original.txt";
    fixture.seed(name, b"keep inside the restoration root");
    let id = fixture.enqueue(&engine, name).await;
    assert_eq!(run(&engine).await.verified, 1);
    let before = fixture.assert_backups(&[(id, name)]).await;

    let outside = tempfile::tempdir().unwrap();
    seed(
        outside.path(),
        "nested/original.txt",
        b"existing file outside the restore root",
    );
    let dest = tempfile::tempdir().unwrap();
    let folder = dest.path().join(fixture.folder());
    fs::create_dir(&folder).unwrap();
    let link = folder.join("Files");
    symlink_dir(outside.path(), &link).unwrap();
    let result = engine
        .restore(
            RestoreRequest {
                selection: RestoreSelection::Items(vec![id]),
                dest_root: dest.path().to_owned(),
            },
            CancellationToken::new(),
        )
        .await;
    assert!(matches!(result, Err(BackupError::Local(_))), "{result:?}");
    assert_eq!(fs::read_link(&link).unwrap(), outside.path());
    assert_eq!(entries(dest.path()), [fixture.folder()]);
    assert_eq!(entries(&folder), ["Files"]);
    assert_eq!(entries(outside.path()), ["nested"]);
    assert_eq!(entries(&outside.path().join("nested")), ["original.txt"]);
    assert_eq!(
        fs::read(outside.path().join("nested/original.txt")).unwrap(),
        b"existing file outside the restore root"
    );
    assert_eq!(fixture.assert_backups(&[(id, name)]).await, before);
}

#[tokio::test]
async fn enqueue_refuses_parent_traversal_and_source_symlinks() {
    let fixture = Fixture::new("source-links");
    let engine = fixture.engine();
    engine.start().await.unwrap();
    let outside = fixture.source.parent().unwrap().join("outside.txt");
    fs::write(&outside, b"outside source root").unwrap();
    symlink_file(&outside, fixture.source.join("file-link")).unwrap();
    symlink_dir(outside.parent().unwrap(), fixture.source.join("dir-link")).unwrap();
    let bad = engine
        .enqueue_file(&fixture.source, Path::new("../outside.txt"))
        .await
        .unwrap_err();
    assert_eq!(bad.kind(), ErrorKind::InvalidInput);
    for name in ["file-link", "dir-link/outside.txt"] {
        let result = engine.enqueue_file(&fixture.source, Path::new(name)).await;
        assert!(
            matches!(result, Err(BackupError::Local(_))),
            "{name}: {result:?}"
        );
    }
    assert_eq!(
        engine
            .status()
            .await
            .unwrap()
            .counts_by_state
            .values()
            .sum::<u64>(),
        0
    );
    assert_eq!(run(&engine).await.uploaded, 0);
    assert_eq!(fs::read(&outside).unwrap(), b"outside source root");
    assert_eq!(hash_file(&outside), hash(b"outside source root"));
    assert_eq!(
        fs::read_link(fixture.source.join("file-link")).unwrap(),
        outside
    );
    assert_eq!(
        fs::read_link(fixture.source.join("dir-link")).unwrap(),
        outside.parent().unwrap()
    );
    assert!(
        fixture
            .env
            .raw()
            .snapshot(&fixture.folder())
            .await
            .is_empty()
    );
    fixture.assert_no_temps().await;
}

#[cfg(unix)]
use std::os::unix::fs::{symlink as symlink_dir, symlink as symlink_file};
#[cfg(windows)]
use std::os::windows::fs::{symlink_dir, symlink_file};
