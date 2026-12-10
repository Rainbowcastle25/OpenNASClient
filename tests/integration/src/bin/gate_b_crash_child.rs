//! The parent owns the SQLite path and kills this fixture after reading stdout.

#![allow(clippy::unwrap_used)]

use std::{
    env,
    io::{self, Read, Write},
    sync::atomic::{AtomicBool, Ordering},
};

use futures_util::{StreamExt, stream};
use opennas_backup::CancellationToken;
use opennas_core::RemotePath;
use opennas_integration_tests::{Environment, TestClock, make_engine};
use opennas_protocol::{
    ByteStream, ListOutcome, MoveOutcome, OwnedRemoteObject, PutCondition, PutOutcome, RemoteEntry,
    Transport, TransportError, WebDavTransport,
};
use opennas_storage::Store;
use reqwest::Url;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stop {
    Put,
    Move,
    Verify,
}

impl Stop {
    fn parse(name: &str) -> Self {
        match name {
            "put" => Self::Put,
            "move" => Self::Move,
            "verify" => Self::Verify,
            _ => panic!("unknown crash checkpoint"),
        }
    }

    fn signal_and_wait(self) -> ! {
        let name = match self {
            Self::Put => "put",
            Self::Move => "move",
            Self::Verify => "verify",
        };
        let mut stdout = io::stdout().lock();
        writeln!(stdout, "{name}").unwrap();
        stdout.flush().unwrap();
        drop(stdout);
        let _ = io::stdin().lock().read(&mut [0u8]);
        panic!("parent closed or wrote to the checkpoint pipe before killing the child")
    }
}

#[derive(Debug)]
struct CheckpointTransport {
    inner: WebDavTransport,
    stop: Stop,
    final_move_completed: AtomicBool,
}

impl Transport for CheckpointTransport {
    fn base_url(&self) -> &Url {
        self.inner.base_url()
    }

    async fn stat(&self, path: &RemotePath) -> Result<Option<RemoteEntry>, TransportError> {
        self.inner.stat(path).await
    }

    async fn stat_entry(&self, entry: &RemoteEntry) -> Result<Option<RemoteEntry>, TransportError> {
        self.inner.stat_entry(entry).await
    }

    async fn list(&self, dir: &RemotePath, limit: usize) -> Result<ListOutcome, TransportError> {
        self.inner.list(dir, limit).await
    }

    async fn list_base(&self, limit: usize) -> Result<ListOutcome, TransportError> {
        self.inner.list_base(limit).await
    }

    async fn list_entry(
        &self,
        entry: &RemoteEntry,
        limit: usize,
    ) -> Result<ListOutcome, TransportError> {
        self.inner.list_entry(entry, limit).await
    }

    async fn ensure_dir_all(&self, dir: &RemotePath) -> Result<(), TransportError> {
        self.inner.ensure_dir_all(dir).await
    }

    async fn put_stream(
        &self,
        path: &RemotePath,
        body: ByteStream,
        len: u64,
        condition: PutCondition,
    ) -> Result<PutOutcome, TransportError> {
        let result = self.inner.put_stream(path, body, len, condition).await?;
        if self.stop == Stop::Put {
            self.stop.signal_and_wait();
        }
        Ok(result)
    }

    async fn get_stream(
        &self,
        path: &RemotePath,
    ) -> Result<(RemoteEntry, ByteStream), TransportError> {
        self.inner.get_stream(path).await
    }

    async fn get_entry_stream(
        &self,
        entry: &RemoteEntry,
    ) -> Result<(RemoteEntry, ByteStream), TransportError> {
        let (metadata, mut body) = self.inner.get_entry_stream(entry).await?;
        if self.stop == Stop::Verify && self.final_move_completed.load(Ordering::Relaxed) {
            let first = body.next().await.unwrap()?;
            assert!(!first.is_empty());
            assert!(metadata.len.is_some_and(|n| n > first.len() as u64));
            // The engine must consume the first real GET chunk before it polls the checkpoint.
            let checkpoint = self.stop;
            let body = stream::once(async { Ok(first) })
                .chain(stream::once(async move { checkpoint.signal_and_wait() }))
                .chain(body);
            return Ok((metadata, Box::pin(body)));
        }
        Ok((metadata, body))
    }

    async fn move_no_overwrite(
        &self,
        from: &RemotePath,
        to: &RemotePath,
    ) -> Result<MoveOutcome, TransportError> {
        let result = self.inner.move_no_overwrite(from, to).await?;
        if result == MoveOutcome::Moved {
            self.final_move_completed.store(true, Ordering::Relaxed);
            if self.stop == Stop::Move {
                self.stop.signal_and_wait();
            }
        }
        Ok(result)
    }

    async fn quarantine_owned(
        &self,
        object: OwnedRemoteObject,
        entry: &RemoteEntry,
        final_etag: &str,
        to: &RemotePath,
    ) -> Result<MoveOutcome, TransportError> {
        self.inner
            .quarantine_owned(object, entry, final_etag, to)
            .await
    }

    async fn delete_owned(&self, object: OwnedRemoteObject) -> Result<(), TransportError> {
        self.inner.delete_owned(object).await
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let mut args = env::args_os().skip(1);
    let db = args.next().unwrap();
    let label = args.next().unwrap().into_string().unwrap();
    let stop = Stop::parse(&args.next().unwrap().into_string().unwrap());
    assert!(args.next().is_none());
    let env = Environment::load();
    let transport = CheckpointTransport {
        inner: env.transport(env.base.clone(), &label, false),
        stop,
        final_move_completed: AtomicBool::new(false),
    };
    let engine = make_engine(
        Store::open(db).unwrap(),
        transport,
        TestClock::default(),
        &label,
    );
    engine.start().await.unwrap();
    let summary = engine
        .run_until_idle(CancellationToken::new())
        .await
        .unwrap();
    panic!("child finished before the {stop:?} checkpoint: {summary:?}");
}
