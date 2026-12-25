//! Finds the accounts an earlier link to this companion left behind.

use std::{
    fs, io,
    path::{Path, PathBuf},
};

use opennas_backup::{SameCompanion, same_companion};
use opennas_core::ContentHash;
use opennas_storage::{Companion, Store};

/// An earlier account's database.
#[derive(Debug, PartialEq, Eq)]
pub struct Account {
    pub id: ContentHash,
    pub database: PathBuf,
}

#[derive(Debug, Default)]
pub struct EarlierLinks {
    /// Accounts on this same companion.
    pub same: Vec<Account>,
    /// Accounts that name this companion but were pinned to another certificate.
    /// Only the user can say whether it is the same NAS.
    pub unconfirmed: Vec<Account>,
    /// Accounts on this companion whose database can't be read.
    pub damaged: Vec<ContentHash>,
}

/// Looks at every other account on this device. `saved_pin` returns the companion
/// certificate that an account's saved login is pinned to. It identifies accounts
/// from before the database recorded their companion.
pub fn find(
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
                Ok(Some(false)) => {}
                _ => found.unconfirmed.push(earlier_account),
            },
        }
    }
    Ok(found)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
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
    }
}
