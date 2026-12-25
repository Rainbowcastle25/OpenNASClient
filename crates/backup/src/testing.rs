//! In-memory WebDAV double with operation-indexed faults and synchronization.

#![allow(clippy::unwrap_used)]

use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, Mutex},
};

use bytes::Bytes;
use futures_util::{StreamExt, stream};
use opennas_core::{ErrorKind, RemotePath, StreamingHasher};
use opennas_protocol::{
    ByteStream, ListOutcome, MoveOutcome, OwnedRemoteObject, PutCondition, PutOutcome, RemoteEntry,
    Transport, TransportError,
};
use tokio::sync::Notify;
use url::Url;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Operation {
    Stat,
    List,
    EnsureDirectory,
    Put,
    Get,
    Move,
    Quarantine,
    Delete,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Call {
    pub operation: Operation,
    pub href: String,
    pub destination: Option<String>,
}

#[derive(Debug, Default)]
pub struct Gate {
    reached: Notify,
    proceed: Notify,
}

impl Gate {
    pub async fn reached(&self) {
        self.reached.notified().await;
    }

    pub fn release(&self) {
        self.proceed.notify_one();
    }
}

#[derive(Debug)]
pub enum Fault {
    Error(ErrorKind),
    Block(Arc<Gate>),
    OccupyDestination(Bytes),
    CorruptMovedObject(Bytes),
    ListingLimit(usize),
    LoseMoveResponse,
    BlockMoveResponse(Arc<Gate>),
    BlockStatResponse(Arc<Gate>),
    /// End the download early while still announcing the full length.
    TruncateBody,
}

#[derive(Debug, Clone)]
enum Object {
    Directory,
    File(Bytes),
}

#[derive(Debug, Default)]
struct State {
    objects: BTreeMap<String, Object>,
    calls: Vec<Call>,
    counts: HashMap<Operation, usize>,
    faults: HashMap<(Operation, usize), Fault>,
}

#[derive(Debug, Clone)]
pub struct FakeTransport {
    base: Url,
    state: Arc<Mutex<State>>,
    strong_etags: bool,
}

impl Default for FakeTransport {
    fn default() -> Self {
        Self {
            base: Url::parse("https://127.0.0.1/dav/test/").unwrap(),
            state: Arc::default(),
            strong_etags: true,
        }
    }
}

impl FakeTransport {
    pub fn without_etags(mut self) -> Self {
        self.strong_etags = false;
        self
    }

    pub fn inject(&self, operation: Operation, call: usize, fault: Fault) {
        assert!(call > 0);
        self.state
            .lock()
            .unwrap()
            .faults
            .insert((operation, call), fault);
    }

    pub fn calls(&self, operation: Operation) -> Vec<Call> {
        self.state
            .lock()
            .unwrap()
            .calls
            .iter()
            .filter(|call| call.operation == operation)
            .cloned()
            .collect()
    }

    pub fn seed(&self, path: &RemotePath, bytes: impl Into<Bytes>) {
        self.seed_href(self.href(path), bytes);
    }

    pub fn seed_href(&self, href: String, bytes: impl Into<Bytes>) {
        let mut state = self.state.lock().unwrap();
        let mut parent = href.as_str();
        while let Some((dir, _)) = parent.rsplit_once('/') {
            if !dir.starts_with(self.base.path().trim_end_matches('/')) {
                break;
            }
            state
                .objects
                .entry(dir.to_owned())
                .or_insert(Object::Directory);
            parent = dir;
        }
        state.objects.insert(href, Object::File(bytes.into()));
    }

    /// Someone deleted the object on the NAS.
    pub fn remove(&self, path: &RemotePath) {
        let href = self.href(path);
        self.state.lock().unwrap().objects.remove(&href);
    }

    pub fn bytes(&self, path: &RemotePath) -> Option<Bytes> {
        match self.state.lock().unwrap().objects.get(&self.href(path)) {
            Some(Object::File(bytes)) => Some(bytes.clone()),
            _ => None,
        }
    }

    /// The contents of every file whose href contains `part`.
    pub fn files(&self, part: &str) -> Vec<Bytes> {
        let state = self.state.lock().unwrap();
        state
            .objects
            .iter()
            .filter(|(href, _)| href.contains(part))
            .filter_map(|(_, object)| match object {
                Object::File(bytes) => Some(bytes.clone()),
                Object::Directory => None,
            })
            .collect()
    }

    fn href(&self, path: &RemotePath) -> String {
        path.to_url(&self.base).path().into()
    }

    async fn operation(
        &self,
        operation: Operation,
        href: &str,
        destination: Option<&str>,
    ) -> Result<Option<Fault>, TransportError> {
        let fault = {
            let mut state = self.state.lock().unwrap();
            state.calls.push(Call {
                operation,
                href: href.into(),
                destination: destination.map(str::to_owned),
            });
            let count = state.counts.entry(operation).or_default();
            *count += 1;
            let key = (operation, *count);
            state.faults.remove(&key)
        };
        match fault {
            Some(Fault::Error(kind)) => Err(error(kind, None)),
            Some(Fault::Block(gate)) => {
                gate.reached.notify_one();
                gate.proceed.notified().await;
                Ok(None)
            }
            other => Ok(other),
        }
    }

    fn entry(&self, href: &str, object: &Object) -> Result<RemoteEntry, TransportError> {
        let mut entry = RemoteEntry::from_href(&self.base, href.into())?;
        entry.is_dir = matches!(object, Object::Directory);
        if let Object::File(bytes) = object {
            entry.len = Some(bytes.len() as u64);
            if self.strong_etags {
                entry.etag = Some(content_etag(bytes));
            }
        }
        Ok(entry)
    }

    async fn stat_href(&self, href: &str) -> Result<Option<RemoteEntry>, TransportError> {
        let fault = self.operation(Operation::Stat, href, None).await?;
        let entry = self
            .state
            .lock()
            .unwrap()
            .objects
            .get(href)
            .map(|object| self.entry(href, object))
            .transpose()?;
        if let Some(Fault::BlockStatResponse(gate)) = fault {
            gate.reached.notify_one();
            gate.proceed.notified().await;
        }
        Ok(entry)
    }

    async fn list_href(&self, href: &str, limit: usize) -> Result<ListOutcome, TransportError> {
        let limit = match self.operation(Operation::List, href, None).await? {
            Some(Fault::ListingLimit(max)) => limit.min(max),
            _ => limit,
        };
        let state = self.state.lock().unwrap();
        let dir = href.trim_end_matches('/');
        let entries = state.objects.iter().filter(|(path, _)| {
            path.rsplit_once('/')
                .is_some_and(|(parent, _)| parent == dir)
        });
        let mut entries = entries.map(|(href, object)| self.entry(href, object));
        let page = entries.by_ref().take(limit).collect::<Result<_, _>>()?;
        Ok(ListOutcome {
            entries: page,
            truncated: entries.next().is_some(),
            ..ListOutcome::default()
        })
    }

    async fn move_href(
        &self,
        from: &str,
        to: &str,
        operation: Operation,
        if_match: Option<&str>,
    ) -> Result<MoveOutcome, TransportError> {
        let fault = self.operation(operation, from, Some(to)).await?;
        if let Some(Fault::OccupyDestination(bytes)) = &fault {
            self.seed_href(to.into(), bytes.clone());
        }
        {
            let mut state = self.state.lock().unwrap();
            let source = state
                .objects
                .get(from)
                .ok_or_else(|| error(ErrorKind::Permanent, Some(404)))?;
            if state.objects.contains_key(to)
                || if_match.is_some_and(|etag| {
                    self.entry(from, source).unwrap().etag.as_deref() != Some(etag)
                })
            {
                return Ok(MoveOutcome::DestinationExists);
            }
            let mut object = state.objects.remove(from).unwrap();
            if let Some(Fault::CorruptMovedObject(bytes)) = &fault {
                object = Object::File(bytes.clone());
            }
            state.objects.insert(to.into(), object);
        }
        if let Some(Fault::BlockMoveResponse(gate)) = &fault {
            gate.reached.notify_one();
            gate.proceed.notified().await;
        }
        if matches!(fault, Some(Fault::LoseMoveResponse)) {
            return Err(error(ErrorKind::Transient, None));
        }
        Ok(MoveOutcome::Moved)
    }
}

impl Transport for FakeTransport {
    fn base_url(&self) -> &Url {
        &self.base
    }

    async fn stat(&self, path: &RemotePath) -> Result<Option<RemoteEntry>, TransportError> {
        self.stat_href(&self.href(path)).await
    }

    async fn stat_entry(&self, entry: &RemoteEntry) -> Result<Option<RemoteEntry>, TransportError> {
        self.stat_href(entry.raw_href()).await
    }

    async fn list(&self, dir: &RemotePath, limit: usize) -> Result<ListOutcome, TransportError> {
        self.list_href(&self.href(dir), limit).await
    }

    async fn list_base(&self, limit: usize) -> Result<ListOutcome, TransportError> {
        self.list_href(self.base.path(), limit).await
    }

    async fn list_entry(
        &self,
        entry: &RemoteEntry,
        limit: usize,
    ) -> Result<ListOutcome, TransportError> {
        self.list_href(entry.raw_href(), limit).await
    }

    async fn ensure_dir_all(&self, path: &RemotePath) -> Result<(), TransportError> {
        self.operation(Operation::EnsureDirectory, &self.href(path), None)
            .await?;
        let mut state = self.state.lock().unwrap();
        let mut path = Some(path.clone());
        while let Some(dir) = path {
            if matches!(
                state
                    .objects
                    .entry(self.href(&dir))
                    .or_insert(Object::Directory),
                Object::File(_)
            ) {
                return Err(error(ErrorKind::Conflict, Some(409)));
            }
            path = dir.parent();
        }
        Ok(())
    }

    async fn put_stream(
        &self,
        path: &RemotePath,
        mut body: ByteStream,
        len: u64,
        PutCondition::IfNoneMatch: PutCondition,
    ) -> Result<PutOutcome, TransportError> {
        let href = self.href(path);
        self.operation(Operation::Put, &href, None).await?;
        let mut bytes = Vec::new();
        while let Some(chunk) = body.next().await {
            bytes.extend_from_slice(&chunk?);
        }
        assert_eq!(bytes.len() as u64, len);
        let mut state = self.state.lock().unwrap();
        if state.objects.contains_key(&href) {
            return Err(error(ErrorKind::Conflict, Some(412)));
        }
        let etag = self.strong_etags.then(|| content_etag(&bytes));
        state.objects.insert(href, Object::File(bytes.into()));
        Ok(PutOutcome { etag })
    }

    async fn get_stream(
        &self,
        path: &RemotePath,
    ) -> Result<(RemoteEntry, ByteStream), TransportError> {
        let entry = RemoteEntry::from_href(&self.base, self.href(path))?;
        self.get_entry_stream(&entry).await
    }

    async fn get_entry_stream(
        &self,
        entry: &RemoteEntry,
    ) -> Result<(RemoteEntry, ByteStream), TransportError> {
        let href = entry.raw_href();
        let fault = self.operation(Operation::Get, href, None).await?;
        let state = self.state.lock().unwrap();
        let Some(Object::File(bytes)) = state.objects.get(href) else {
            return Err(error(ErrorKind::Permanent, Some(404)));
        };
        let entry = self.entry(href, &Object::File(bytes.clone()))?;
        let mut body = bytes.clone();
        if matches!(fault, Some(Fault::TruncateBody)) {
            body.truncate(body.len() / 2);
        }
        let chunks = stream::iter(
            (0..body.len())
                .step_by(3)
                .map(move |start| Ok(body.slice(start..(start + 3).min(body.len())))),
        );
        Ok((entry, Box::pin(chunks)))
    }

    async fn move_no_overwrite(
        &self,
        from: &RemotePath,
        to: &RemotePath,
    ) -> Result<MoveOutcome, TransportError> {
        self.move_href(&self.href(from), &self.href(to), Operation::Move, None)
            .await
    }

    async fn quarantine_owned(
        &self,
        object: OwnedRemoteObject,
        entry: &RemoteEntry,
        final_etag: &str,
        to: &RemotePath,
    ) -> Result<MoveOutcome, TransportError> {
        assert_eq!(object.path(), &entry.path);
        assert!(to.to_string().starts_with(".opennas/quarantine/"));
        let etag = opennas_protocol::parse_etag(final_etag)
            .filter(|tag| !tag.starts_with("W/"))
            .ok_or_else(|| error(ErrorKind::InvalidInput, None))?;
        self.move_href(
            entry.raw_href(),
            &self.href(to),
            Operation::Quarantine,
            Some(&etag),
        )
        .await
    }

    async fn delete_owned(&self, object: OwnedRemoteObject) -> Result<(), TransportError> {
        let href = self.href(object.path());
        self.operation(Operation::Delete, &href, None).await?;
        let mut state = self.state.lock().unwrap();
        assert!(!matches!(state.objects.get(&href), Some(Object::Directory)));
        if let Some(obj) = state.objects.get(&href)
            && object
                .temp_etag()
                .is_some_and(|etag| self.entry(&href, obj).unwrap().etag.as_deref() != Some(etag))
        {
            return Err(error(ErrorKind::Conflict, Some(412)));
        }
        state.objects.remove(&href);
        Ok(())
    }
}

fn content_etag(bytes: &[u8]) -> String {
    let mut hash = StreamingHasher::new();
    hash.update(bytes);
    format!("\"{}\"", hash.finalize().0)
}

fn error(kind: ErrorKind, status: Option<u16>) -> TransportError {
    TransportError {
        certificate_change: None,
        kind,
        status,
        ..TransportError::source_read()
    }
}
