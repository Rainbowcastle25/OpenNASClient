//! Takes over the files that earlier links to this companion left waiting.

use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use opennas_backup::{CarriedOver, EarlierAccounts, Engine, SameCompanion, same_companion};
use opennas_core::{Clock, ContentHash, JitterRng};
use opennas_protocol::Transport;
use opennas_storage::{Companion, ItemRecord, Store, StoreError};

/// An earlier account's database.
#[derive(Debug, PartialEq, Eq)]
struct Account {
    id: ContentHash,
    database: PathBuf,
}

#[derive(Debug, Default)]
struct EarlierLinks {
    /// Accounts on this same companion.
    same: Vec<Account>,
    /// Accounts that name this companion but were pinned to another certificate.
    /// Only the user can say whether it is the same NAS.
    unconfirmed: Vec<Account>,
    /// The same, but the user said it isn't, or wasn't sure.
    declined: Vec<Account>,
    /// Accounts on this companion whose database can't be opened. Only the
    /// certificate saved with their login can still identify them.
    damaged: Vec<ContentHash>,
}

/// What a new link took over.
#[derive(Debug, Default)]
pub struct Relinked {
    /// Files that are now queued under this link.
    pub queued: usize,
    /// Private copies whose file is verified on this NAS. The app can remove them.
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub covered: Vec<ItemRecord>,
    /// An earlier account of this companion can't be read. Set only once per account.
    pub damaged: bool,
    /// Something went wrong. The next connection tries again.
    pub failed: bool,
}

impl Relinked {
    /// Adds what one move did and returns the databases it couldn't read.
    fn add(&mut self, carried: CarriedOver) -> Vec<PathBuf> {
        self.queued += carried.queued;
        self.covered.extend(carried.covered);
        carried.unreadable
    }
}

/// This account and the others on the device.
#[derive(Debug)]
pub struct Device<'a> {
    pub app_dir: &'a Path,
    pub account: ContentHash,
    pub records: &'a Arc<Mutex<Store>>,
    /// Where Android keeps its private copies of picked files.
    pub copies: Option<PathBuf>,
}

impl Device<'_> {
    pub async fn read<R: Send + 'static>(
        &self,
        work: impl FnOnce(&Store) -> Result<R, StoreError> + Send + 'static,
    ) -> Option<R> {
        let records = Arc::clone(self.records);
        tokio::task::spawn_blocking(move || work(&*records.lock().ok()?).ok())
            .await
            .ok()?
    }

    /// Queues the files that earlier links to `companion` left waiting. `ask` gets
    /// the number of files that depend on the user's answer, and returns nothing if
    /// the user dismissed the question.
    pub async fn carry_over<T, C, J, F>(
        &self,
        engine: &Engine<T, C, J>,
        companion: Companion,
        saved_pin: impl Fn(ContentHash) -> Option<ContentHash> + Send + 'static,
        ask: impl Fn(usize) -> F,
    ) -> Relinked
    where
        T: Transport,
        C: Clock,
        J: JitterRng,
        F: Future<Output = Option<bool>>,
    {
        let mut relinked = Relinked::default();
        if self
            .take_over(engine, companion, saved_pin, ask, &mut relinked)
            .await
            .is_none()
        {
            relinked.failed = true;
        }
        relinked
    }

    async fn take_over<T, C, J, F>(
        &self,
        engine: &Engine<T, C, J>,
        companion: Companion,
        saved_pin: impl Fn(ContentHash) -> Option<ContentHash> + Send + 'static,
        ask: impl Fn(usize) -> F,
        relinked: &mut Relinked,
    ) -> Option<()>
    where
        T: Transport,
        C: Clock,
        J: JitterRng,
        F: Future<Output = Option<bool>>,
    {
        let (app_dir, account) = (self.app_dir.to_owned(), self.account);
        let links = self
            .read(move |records| {
                records.record_companion(companion)?;
                Ok(find(&app_dir, account, records, companion, saved_pin))
            })
            .await?
            .ok()?;
        let copies = self.copies.as_deref();
        let accounts: Vec<_> = [&links.same, &links.unconfirmed, &links.declined]
            .into_iter()
            .flatten()
            .map(|account| (account.database.clone(), account.id))
            .collect();
        // What any of them settled stays settled, even if the user never confirmed it.
        let evidence: Vec<_> = accounts.iter().map(|(path, _)| path.clone()).collect();
        let from = |from| EarlierAccounts {
            from,
            evidence: evidence.clone(),
        };
        let same = links.same.into_iter().map(|link| link.database).collect();
        let mut unreadable = relinked.add(engine.carry_over(from(same), copies).await.ok()?);
        for account in links.unconfirmed {
            let source = vec![account.database];
            let waiting = engine
                .count_carry_over(from(source.clone()), copies)
                .await
                .ok()?;
            unreadable.extend(waiting.unreadable);
            if waiting.files == 0 {
                continue;
            }
            // A dismissed question isn't an answer. Ask again at the next connection,
            // and don't follow it with another question now.
            let Some(same) = ask(waiting.files).await else {
                break;
            };
            self.read(move |records| records.record_earlier_link(account.id, same))
                .await?;
            if same {
                unreadable
                    .extend(relinked.add(engine.carry_over(from(source), copies).await.ok()?));
            }
        }
        let damaged = accounts
            .into_iter()
            .filter(|(path, _)| unreadable.contains(path))
            .map(|(_, id)| id)
            .chain(links.damaged);
        for id in damaged {
            // Say it once. There is nothing more the app can do about it.
            relinked.damaged |= self.read(move |records| records.report_damage(id)).await?;
        }
        Some(())
    }
}

/// Looks at every other account on this device. `saved_pin` returns the companion
/// certificate that an account's saved login is pinned to. It identifies accounts
/// from before the database recorded their companion.
fn find(
    app_dir: &Path,
    account: ContentHash,
    records: &Store,
    companion: Companion,
    saved_pin: impl Fn(ContentHash) -> Option<ContentHash>,
) -> io::Result<EarlierLinks> {
    let mut found = EarlierLinks::default();
    for entry in fs::read_dir(app_dir)? {
        let entry = entry?;
        let database = entry.path();
        let Some(id) = database
            .file_name()
            .and_then(|name| name.to_str()?.strip_suffix(".sqlite3"))
            .and_then(|id| id.parse::<ContentHash>().ok())
        else {
            continue;
        };
        if id == account || !entry.file_type()?.is_file() {
            continue;
        }
        let from_login = || saved_pin(id).map(|pin| Companion { id: None, pin });
        let stored = Store::open(&database).and_then(|store| store.companion());
        // A busy database isn't damaged. Going on without it could bring back a file
        // that was settled there.
        let stored = match stored {
            Err(error) if error.is_temporary() => return Err(io::Error::other(error)),
            stored => stored,
        };
        let damaged = stored.is_err();
        let Some(earlier) = stored.unwrap_or_default().or_else(from_login) else {
            continue;
        };
        let earlier_account = Account { id, database };
        match same_companion(companion, earlier) {
            SameCompanion::No => {}
            _ if damaged => found.damaged.push(id),
            SameCompanion::Proven => found.same.push(earlier_account),
            SameCompanion::Claimed => match records.earlier_link(id) {
                Ok(Some(true)) => found.same.push(earlier_account),
                Ok(Some(false)) => found.declined.push(earlier_account),
                _ => found.unconfirmed.push(earlier_account),
            },
        }
    }
    Ok(found)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::cell::RefCell;

    use opennas_backup::{CancellationToken, EngineConfig, ItemId, testing::FakeTransport};
    use opennas_core::{RandomJitter, SystemClock, state::BackupState};
    use uuid::Uuid;

    use super::*;

    const HERE: Companion = Companion {
        id: Some(Uuid::from_u128(1)),
        pin: ContentHash::from_bytes([1; 32]),
    };
    const OTHER_PIN: ContentHash = ContentHash::from_bytes([2; 32]);

    fn account(index: u8) -> ContentHash {
        ContentHash::from_bytes([index; 32])
    }

    fn database(dir: &Path, index: u8) -> PathBuf {
        dir.join(format!("{}.sqlite3", account(index)))
    }

    fn add(dir: &Path, index: u8, companion: Option<Companion>) -> Store {
        let store = Store::open(database(dir, index)).unwrap();
        if let Some(companion) = companion {
            store.record_companion(companion).unwrap();
        }
        store
    }

    fn ids(accounts: &[Account]) -> Vec<ContentHash> {
        let mut ids: Vec<_> = accounts.iter().map(|account| account.id).collect();
        ids.sort_by_key(ContentHash::to_string);
        ids
    }

    #[test]
    fn earlier_accounts_are_sorted_by_what_proves_their_companion() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let current = add(dir, 10, Some(HERE));
        add(dir, 11, Some(HERE));
        // Linked by a version that only saved the certificate with the login.
        add(dir, 12, None);
        // The same companion ID behind another certificate.
        let replaced = Companion {
            pin: OTHER_PIN,
            ..HERE
        };
        add(dir, 13, Some(replaced));
        // Another NAS, by ID and by certificate.
        let elsewhere = Companion {
            id: Some(Uuid::from_u128(2)),
            pin: OTHER_PIN,
        };
        add(dir, 14, Some(elsewhere));
        add(dir, 15, None);
        // A manual WebDAV account has no companion at all.
        add(dir, 16, None);
        fs::write(database(dir, 17), b"not a database").unwrap();
        fs::write(database(dir, 18), b"not a database").unwrap();
        fs::write(dir.join("notes.sqlite3"), b"unrelated").unwrap();
        let saved_pin = |id| {
            [
                (account(12), HERE.pin),
                (account(15), OTHER_PIN),
                (account(17), HERE.pin),
            ]
            .into_iter()
            .find_map(|(known, pin)| (known == id).then_some(pin))
        };

        let find = || find(dir, account(10), &current, HERE, saved_pin).unwrap();
        let found = find();
        assert_eq!(ids(&found.same), [account(11), account(12)]);
        assert_eq!(ids(&found.unconfirmed), [account(13)]);
        // Nothing says which NAS account 18 was for, so it isn't reported.
        assert_eq!(found.damaged, [account(17)]);

        // The answer is remembered.
        current.record_earlier_link(account(13), true).unwrap();
        assert_eq!(ids(&find().same), [account(11), account(12), account(13)]);
        current.record_earlier_link(account(13), false).unwrap();
        let found = find();
        assert_eq!(ids(&found.same), [account(11), account(12)]);
        assert!(found.unconfirmed.is_empty());
        assert_eq!(ids(&found.declined), [account(13)]);
    }

    type TestEngine = Engine<FakeTransport, SystemClock, RandomJitter>;

    /// The same companion after its certificate was replaced.
    const RENEWED: Companion = Companion {
        pin: OTHER_PIN,
        ..HERE
    };

    /// One device and its NAS.
    struct World {
        dir: tempfile::TempDir,
        files: tempfile::TempDir,
        dav: FakeTransport,
    }

    /// An open link and what its last connection did.
    struct Link {
        engine: TestEngine,
        records: Arc<Mutex<Store>>,
        relinked: Relinked,
        /// The file counts the user was asked about.
        asked: Vec<usize>,
    }

    impl Link {
        async fn run(&self) {
            self.engine
                .run_until_idle(CancellationToken::new())
                .await
                .unwrap();
        }

        fn state(&self, id: ItemId) -> Option<BackupState> {
            let records = self.records.lock().unwrap();
            records.get(id).unwrap().map(|item| item.state)
        }

        fn answer(&self, index: u8) -> Option<bool> {
            let records = self.records.lock().unwrap();
            records.earlier_link(account(index)).unwrap()
        }
    }

    impl World {
        fn new() -> Self {
            Self {
                dir: tempfile::tempdir().unwrap(),
                files: tempfile::tempdir().unwrap(),
                dav: FakeTransport::default(),
            }
        }

        async fn connect(
            &self,
            index: u8,
            companion: Companion,
            copies: Option<PathBuf>,
            answer: impl Fn(usize) -> Option<bool>,
        ) -> Link {
            let link = self.try_connect(index, companion, copies, answer).await;
            assert!(!link.relinked.failed);
            link
        }

        /// Connects like the session does. `answer` gets the number of files.
        async fn try_connect(
            &self,
            index: u8,
            companion: Companion,
            copies: Option<PathBuf>,
            answer: impl Fn(usize) -> Option<bool>,
        ) -> Link {
            let store = Store::open(database(self.dir.path(), index)).unwrap();
            let config = EngineConfig {
                device_id: store.device_id(),
                ..EngineConfig::default()
            };
            let engine = Engine::new(store, self.dav.clone(), SystemClock, RandomJitter, config);
            engine.start().await.unwrap();
            let records = Store::open(database(self.dir.path(), index)).unwrap();
            let records = Arc::new(Mutex::new(records));
            let asked = RefCell::new(Vec::new());
            let device = Device {
                app_dir: self.dir.path(),
                account: account(index),
                records: &records,
                copies,
            };
            let relinked = device
                .carry_over(
                    &engine,
                    companion,
                    |_| None,
                    |count| {
                        RefCell::borrow_mut(&asked).push(count);
                        std::future::ready(answer(count))
                    },
                )
                .await;
            Link {
                engine,
                records,
                relinked,
                asked: asked.into_inner(),
            }
        }

        async fn add(&self, link: &Link, folder: &str, name: &str) -> ItemId {
            let root = self.files.path().join(folder);
            fs::create_dir_all(&root).unwrap();
            fs::write(root.join(name), name).unwrap();
            link.engine
                .enqueue_file(&root, Path::new(name))
                .await
                .unwrap()
        }

        fn remove_from_nas(&self, link: &Link, id: ItemId) {
            let records = link.records.lock().unwrap();
            let path = records.get(id).unwrap().unwrap().remote_path.unwrap();
            assert!(self.dav.bytes(&path).is_some());
            self.dav.remove(&path);
        }

        fn stored(&self) -> Vec<Vec<u8>> {
            let mut files: Vec<_> = self.dav.files("/Files/");
            files.sort();
            files.into_iter().map(Vec::from).collect()
        }
    }

    fn never(count: usize) -> Option<bool> {
        panic!("asked about {count} files")
    }

    /// A file waits under link 1. Link 2 takes it over and settles it. Then the
    /// certificate is replaced, and link 3 finds both accounts unconfirmed.
    async fn settled_file_stays_settled(cancelled: bool, declined: bool) {
        let case = format!("cancelled: {cancelled}, declined: {declined}");
        let world = World::new();
        let first = world.connect(1, HERE, None, never).await;
        let id = world.add(&first, "docs", "x.txt").await;
        drop(first);

        // The second link takes the file over and settles it.
        let second = world.connect(2, HERE, None, never).await;
        assert_eq!(second.relinked.queued, 1);
        if cancelled {
            second.engine.cancel_item(id).await.unwrap();
        } else {
            second.run().await;
            assert_eq!(second.state(id), Some(BackupState::Verified));
            world.remove_from_nas(&second, id);
        }
        if declined {
            world.add(&second, "docs", "y.txt").await;
            world.add(&second, "docs", "z.txt").await;
        }
        drop(second);

        // The certificate is replaced. Only the second link's two new files are
        // still open, and the user keeps those on the device.
        let answer = |count| Some(count == 1);
        for _ in 0..2 {
            let third = world.connect(3, RENEWED, None, answer).await;
            assert_eq!(third.relinked.queued, 0, "{case}");
            assert_eq!(third.state(id), None, "{case}");
            third.run().await;
        }
        let third = world.connect(3, RENEWED, None, never).await;
        assert_eq!(third.answer(1), None, "{case}");
        assert_eq!(third.answer(2), declined.then_some(false), "{case}");
        assert!(world.stored().is_empty(), "{case}");
    }

    #[tokio::test]
    async fn a_backup_deleted_from_the_nas_stays_deleted_after_a_new_certificate() {
        settled_file_stays_settled(false, false).await;
    }

    #[tokio::test]
    async fn a_cancelled_file_stays_cancelled_after_a_new_certificate() {
        settled_file_stays_settled(true, false).await;
    }

    #[tokio::test]
    async fn a_deleted_backup_stays_deleted_when_its_account_is_declined() {
        settled_file_stays_settled(false, true).await;
    }

    #[tokio::test]
    async fn a_cancelled_file_stays_cancelled_when_its_account_is_declined() {
        settled_file_stays_settled(true, true).await;
    }

    /// Link 1 settles a file. Under link 2 the user adds it again, and it still waits
    /// there when the device is linked twice more.
    async fn file_added_again_moves_until_it_is_settled(cancelled: bool) {
        let world = World::new();
        let first = world.connect(1, HERE, None, never).await;
        let id = world.add(&first, "docs", "x.txt").await;
        if cancelled {
            first.engine.cancel_item(id).await.unwrap();
        } else {
            first.run().await;
            world.remove_from_nas(&first, id);
        }
        drop(first);
        let second = world.connect(2, HERE, None, never).await;
        let again = world.add(&second, "docs", "x.txt").await;
        assert_ne!(again, id);
        drop(second);

        let third = world.connect(3, HERE, None, never).await;
        assert_eq!(third.relinked.queued, 1, "cancelled: {cancelled}");
        third.run().await;
        assert_eq!(world.stored(), [b"x.txt"]);
        // Deleting this backup too settles the second request.
        world.remove_from_nas(&third, again);
        drop(third);
        let fourth = world.connect(4, HERE, None, never).await;
        assert_eq!(fourth.relinked.queued, 0, "cancelled: {cancelled}");
    }

    #[tokio::test]
    async fn a_deleted_backup_that_was_added_again_moves_to_a_new_link() {
        file_added_again_moves_until_it_is_settled(false).await;
    }

    #[tokio::test]
    async fn a_cancelled_file_that_was_added_again_moves_to_a_new_link() {
        file_added_again_moves_until_it_is_settled(true).await;
    }

    /// Link 1 has a file waiting that was backed up, deleted from the NAS and added
    /// again, so its record is a repeat.
    async fn waiting_repeat(world: &World) {
        let first = world.connect(1, HERE, None, never).await;
        let id = world.add(&first, "docs", "x.txt").await;
        first.run().await;
        world.remove_from_nas(&first, id);
        assert_ne!(world.add(&first, "docs", "x.txt").await, id);
    }

    /// The user leaves the question about link 1 open and adds the same file under
    /// link 2, where its record is not a repeat.
    async fn add_under_second_link(world: &World, run: bool, delete: bool) {
        let second = world.connect(2, RENEWED, None, |_| None).await;
        assert_eq!(second.asked, [1]);
        let id = world.add(&second, "docs", "x.txt").await;
        if run {
            second.run().await;
        }
        if delete {
            world.remove_from_nas(&second, id);
        }
    }

    #[tokio::test]
    async fn a_repeat_does_not_move_to_a_link_that_already_has_the_file() {
        for (run, delete) in [(false, false), (true, false), (true, true)] {
            let world = World::new();
            waiting_repeat(&world).await;
            add_under_second_link(&world, run, delete).await;
            let second = world.connect(2, RENEWED, None, never).await;
            assert_eq!(second.relinked.queued, 0, "run: {run}, delete: {delete}");
            second.run().await;
            let stored = world.stored().len();
            assert_eq!(stored, usize::from(!delete), "run: {run}, delete: {delete}");
        }
    }

    #[tokio::test]
    async fn a_repeat_and_the_same_file_under_a_later_link_move_as_one() {
        for deleted in [false, true] {
            let world = World::new();
            waiting_repeat(&world).await;
            add_under_second_link(&world, deleted, deleted).await;
            let third = world.connect(3, RENEWED, None, |_| Some(true)).await;
            let moved = usize::from(!deleted);
            assert_eq!(third.relinked.queued, moved, "deleted: {deleted}");
            third.run().await;
            assert_eq!(world.stored().len(), moved, "deleted: {deleted}");
        }
    }

    #[tokio::test]
    async fn a_repeat_in_a_busy_account_does_not_move_after_the_file_was_added_here() {
        let world = World::new();
        waiting_repeat(&world).await;
        let busy = rusqlite::Connection::open(database(world.dir.path(), 1)).unwrap();
        busy.execute_batch("BEGIN IMMEDIATE").unwrap();
        let second = world.try_connect(2, HERE, None, never).await;
        assert!(second.relinked.failed);
        world.add(&second, "docs", "x.txt").await;
        second.run().await;
        drop(second);
        busy.execute_batch("ROLLBACK").unwrap();
        let second = world.connect(2, HERE, None, never).await;
        assert_eq!(second.relinked.queued, 0);
        second.run().await;
        assert_eq!(world.stored(), [b"x.txt"]);
    }

    #[tokio::test]
    async fn a_repeat_and_the_same_file_on_one_certificate_move_as_one() {
        let world = World::new();
        waiting_repeat(&world).await;
        // Link 2 can't read link 1, so the file is added there as well.
        let busy = rusqlite::Connection::open(database(world.dir.path(), 1)).unwrap();
        busy.execute_batch("BEGIN IMMEDIATE").unwrap();
        let second = world.try_connect(2, HERE, None, never).await;
        assert!(second.relinked.failed);
        world.add(&second, "docs", "x.txt").await;
        drop(second);
        busy.execute_batch("ROLLBACK").unwrap();
        let third = world.connect(3, HERE, None, never).await;
        assert_eq!(third.relinked.queued, 1);
        third.run().await;
        assert_eq!(world.stored(), [b"x.txt"]);
    }

    #[tokio::test]
    async fn a_repeat_moves_even_if_the_clock_was_ahead_at_the_first_backup() {
        let world = World::new();
        waiting_repeat(&world).await;
        let raw = rusqlite::Connection::open(database(world.dir.path(), 1)).unwrap();
        let changed = raw
            .execute(
                "UPDATE items SET verified_at = '2999' || substr(verified_at, 5)
                 WHERE state = 'verified'",
                [],
            )
            .unwrap();
        assert_eq!(changed, 1);
        let second = world.connect(2, HERE, None, never).await;
        assert!(!second.relinked.damaged);
        assert_eq!(second.relinked.queued, 1);
    }

    /// Link 1 has a repeat waiting. Under link 2 the user adds the file and edits it
    /// before it uploads, so only the edited version is backed up.
    async fn edited_under_second_link(world: &World) -> PathBuf {
        waiting_repeat(world).await;
        let second = world.connect(2, RENEWED, None, |_| None).await;
        world.add(&second, "docs", "x.txt").await;
        let path = world.files.path().join("docs/x.txt");
        fs::write(&path, b"edited").unwrap();
        second.run().await;
        second.run().await;
        assert_eq!(world.stored(), [b"edited"]);
        path
    }

    #[tokio::test]
    async fn a_waiting_version_moves_if_it_was_only_replaced_under_the_new_link() {
        let world = World::new();
        let path = edited_under_second_link(&world).await;
        fs::write(path, b"x.txt").unwrap();
        let second = world.connect(2, RENEWED, None, |_| Some(true)).await;
        assert_eq!(second.relinked.queued, 1);
        second.run().await;
        assert_eq!(world.stored(), [&b"edited"[..], b"x.txt"]);
    }

    #[tokio::test]
    async fn a_moved_file_that_was_edited_is_not_uploaded_again_after_a_new_certificate() {
        let world = World::new();
        let first = world.connect(1, HERE, None, never).await;
        world.add(&first, "docs", "x.txt").await;
        drop(first);
        let second = world.connect(2, HERE, None, never).await;
        assert_eq!(second.relinked.queued, 1);
        fs::write(world.files.path().join("docs/x.txt"), b"edited").unwrap();
        second.run().await;
        second.run().await;
        assert_eq!(world.stored(), [b"edited"]);
        drop(second);
        // Link 1 still lists the first version as waiting.
        let third = world.connect(3, RENEWED, None, never).await;
        assert_eq!(third.relinked.queued, 0);
    }

    #[tokio::test]
    async fn an_edited_file_is_not_uploaded_again_when_its_old_version_still_waits() {
        for index in [2, 3] {
            let world = World::new();
            edited_under_second_link(&world).await;
            let link = world.connect(index, RENEWED, None, |_| Some(true)).await;
            link.run().await;
            link.run().await;
            assert_eq!(world.stored(), [b"edited"], "link {index}");
            let unfinished = link.engine.unfinished(None).await.unwrap();
            assert_eq!(unfinished.total, 0, "link {index}");
        }
    }

    /// Repeats, moved items and a cancelled one along a chain of links.
    #[tokio::test]
    async fn a_file_added_again_and_again_moves_only_while_it_waits() {
        let world = World::new();
        waiting_repeat(&world).await;
        let second = world.connect(2, HERE, None, never).await;
        assert_eq!(second.relinked.queued, 1);
        second.run().await;
        let id = world.add(&second, "docs", "x.txt").await;
        world.remove_from_nas(&second, id);
        let again = world.add(&second, "docs", "x.txt").await;
        assert_ne!(again, id);
        drop(second);
        let third = world.connect(3, HERE, None, never).await;
        assert_eq!(third.relinked.queued, 1);
        assert_eq!(third.state(again), Some(BackupState::Queued));
        third.engine.cancel_item(again).await.unwrap();
        drop(third);
        let fourth = world.connect(4, HERE, None, never).await;
        assert_eq!(fourth.relinked.queued, 0);
        let last = world.add(&fourth, "docs", "x.txt").await;
        drop(fourth);
        let fifth = world.connect(5, HERE, None, never).await;
        assert_eq!(fifth.relinked.queued, 1);
        assert_eq!(fifth.state(last), Some(BackupState::Queued));
        fifth.run().await;
        assert_eq!(world.stored(), [b"x.txt"]);
    }

    #[tokio::test]
    async fn a_busy_account_is_tried_again_and_not_called_damaged() {
        let world = World::new();
        let first = world.connect(1, HERE, None, never).await;
        let id = world.add(&first, "docs", "x.txt").await;
        drop(first);
        let second = world.connect(2, HERE, None, never).await;
        second.run().await;
        world.remove_from_nas(&second, id);
        drop(second);

        // Only this account knows that the file was backed up.
        let busy = rusqlite::Connection::open(database(world.dir.path(), 2)).unwrap();
        busy.execute_batch("BEGIN IMMEDIATE").unwrap();
        let third = world.try_connect(3, HERE, None, never).await;
        assert!(third.relinked.failed);
        assert!(!third.relinked.damaged);
        assert_eq!(third.relinked.queued, 0);
        drop(third);
        busy.execute_batch("ROLLBACK").unwrap();
        let third = world.connect(3, HERE, None, never).await;
        assert!(!third.relinked.damaged);
        assert_eq!(third.relinked.queued, 0);
    }

    #[tokio::test]
    async fn a_dismissed_question_is_asked_again_at_the_next_connection_only() {
        let world = World::new();
        for index in [1, 2] {
            let link = world.connect(index, HERE, None, never).await;
            world.add(&link, "docs", &format!("{index}.txt")).await;
        }
        let dismiss = |_| None;
        for _ in 0..2 {
            let third = world.connect(3, RENEWED, None, dismiss).await;
            assert_eq!(third.asked.len(), 1);
            assert_eq!(third.relinked.queued, 0);
            assert_eq!((third.answer(1), third.answer(2)), (None, None));
        }
        let third = world.connect(3, RENEWED, None, |_| Some(true)).await;
        assert_eq!(third.relinked.queued, 2);
        third.run().await;
        assert_eq!(world.stored(), [b"1.txt", b"2.txt"]);
    }

    #[tokio::test]
    async fn a_server_that_repeats_the_companion_id_causes_no_upload_or_deletion() {
        let world = World::new();
        let copies = || Some(world.files.path().to_owned());
        let genuine = world.connect(1, HERE, copies(), never).await;
        let sent = world.add(&genuine, "copy-1", "sent.mp4").await;
        drop(genuine);
        // The other server got the same video, and has a file of its own waiting.
        let impostor = Companion {
            pin: OTHER_PIN,
            ..HERE
        };
        let link = world.connect(2, impostor, copies(), |_| Some(false)).await;
        world.add(&link, "copy-2", "sent.mp4").await;
        link.run().await;
        let theirs = world.add(&link, "copy-3", "theirs.mp4").await;
        drop(link);

        for answer in [None, Some(false), None] {
            let back = world.connect(3, HERE, copies(), |_| answer).await;
            assert_eq!(back.relinked.queued, 0);
            assert!(back.relinked.covered.is_empty());
            assert_eq!((back.state(sent), back.state(theirs)), (None, None));
        }
        assert!(world.files.path().join("copy-1/sent.mp4").exists());
        // The user can still pick the file again and back it up here.
        let back = world.connect(3, HERE, copies(), never).await;
        let again = world.add(&back, "copy-4", "sent.mp4").await;
        back.run().await;
        assert_eq!(back.state(again), Some(BackupState::Verified));
    }

    #[tokio::test]
    async fn a_damaged_account_is_reported_once_and_keeps_its_answer() {
        let world = World::new();
        for index in [1, 2] {
            let link = world.connect(index, HERE, None, never).await;
            world.add(&link, "docs", &format!("{index}.txt")).await;
        }
        let third = world.connect(3, RENEWED, None, |_| Some(true)).await;
        assert!(!third.relinked.damaged);
        drop(third);
        let damage = |index| {
            let raw = rusqlite::Connection::open(database(world.dir.path(), index)).unwrap();
            raw.execute("UPDATE items SET source_mtime = 'damaged'", [])
                .unwrap();
        };
        // Its certificate differs from this link's, and it still opens.
        damage(1);
        for reported in [true, false] {
            let third = world.connect(3, RENEWED, None, never).await;
            assert_eq!(third.relinked.damaged, reported);
            assert_eq!(third.answer(1), Some(true));
        }
        damage(2);
        let third = world.connect(3, RENEWED, None, never).await;
        assert!(third.relinked.damaged);
    }
}
