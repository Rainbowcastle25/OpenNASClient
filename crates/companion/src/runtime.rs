use std::{
    env, fs,
    io::{self, BufRead, BufReader, Read, Write},
    net::{SocketAddr, TcpStream},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    process::{ExitCode, ExitStatus},
    sync::Arc,
    time::Duration,
};

use opennas_core::{Clock, SystemClock};
use rand::{
    SeedableRng,
    rngs::{StdRng, SysRng},
};
use rustix::process::{Pid, Signal, geteuid, kill_process};
use tokio::{
    net::TcpListener,
    process::{Child, Command},
    signal::unix::{SignalKind, signal},
    time::timeout,
};

use crate::{
    config::Identity,
    server::{self, App},
    store::{Store, StoreError},
    tls::{self, TlsError},
};

const STATE_DEFAULT: &str = "/state";
const DATA_DEFAULT: &str = "/data";
const LISTEN_DEFAULT: &str = "127.0.0.1:8081";

#[derive(Debug, thiserror::Error)]
enum RunError {
    #[error("invalid OPENNAS_NAME or OPENNAS_PUBLIC_URL")]
    Identity,
    #[error("OPENNAS_INTERNAL_LISTEN must be a loopback address and a nonzero port")]
    ListenAddress,
    #[error("invalid directory path in {0}")]
    Directory(&'static str),
    #[error("directory is not writable; match the Compose user: setting to its owner")]
    NotWritable(PathBuf),
    #[error("the data and state directories must be separate and must not contain one another")]
    Overlap,
    #[error("the state directory is in use or cannot be locked")]
    Lock,
    #[error("run this container as a non-root user")]
    RootUser,
    #[error("could not access system randomness")]
    Random,
    #[error(transparent)]
    Tls(#[from] TlsError),
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error("could not start the internal listener")]
    Bind(#[source] io::Error),
    #[error("could not register the shutdown signals")]
    Signal(#[source] io::Error),
    #[error("could not start Apache")]
    StartApache(#[source] io::Error),
    #[error("Apache exited unexpectedly ({0})")]
    ApacheExit(ExitStatus),
    #[error("could not wait for Apache")]
    WaitApache(#[source] io::Error),
    #[error("internal admin listener stopped")]
    ServerStopped,
}

pub(crate) fn main() -> ExitCode {
    let mut args = env::args_os().skip(1);
    match args.next() {
        Some(command) if command == "healthcheck" && args.next().is_none() => {
            if listen_address().is_ok_and(|address| healthcheck(address).is_ok()) {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            }
        }
        Some(_) => {
            eprintln!("Usage: opennas-companion [healthcheck]");
            ExitCode::FAILURE
        }
        None => {
            tracing_subscriber::fmt()
                .with_target(false)
                .with_ansi(false)
                .with_writer(io::stderr)
                .init();
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build();
            let runtime = match runtime {
                Ok(runtime) => runtime,
                Err(_) => {
                    tracing::error!("could not initialize the companion runtime");
                    return ExitCode::FAILURE;
                }
            };
            match runtime.block_on(run()) {
                Ok(()) => ExitCode::SUCCESS,
                Err(RunError::NotWritable(path)) => {
                    tracing::error!(path = %path.display(), "directory is not writable; match the Compose user: setting to its owner");
                    ExitCode::FAILURE
                }
                Err(error) => {
                    tracing::error!(%error);
                    ExitCode::FAILURE
                }
            }
        }
    }
}

async fn run() -> Result<(), RunError> {
    if geteuid().is_root() {
        return Err(RunError::RootUser);
    }
    let address = listen_address()?;
    let name = env::var("OPENNAS_NAME")
        .or_else(|error| default_if_unset(error, "OpenNAS"))
        .map_err(|_| RunError::Identity)?;
    let public_url = match env::var("OPENNAS_PUBLIC_URL") {
        Ok(value) => Some(value),
        Err(env::VarError::NotPresent) => None,
        Err(env::VarError::NotUnicode(_)) => return Err(RunError::Identity),
    };
    let identity = Identity::new(name, public_url.as_deref()).ok_or(RunError::Identity)?;
    let data = directory("OPENNAS_DATA_DIR", DATA_DEFAULT)?;
    let state = directory("OPENNAS_STATE_DIR", STATE_DEFAULT)?;
    if data.starts_with(&state) || state.starts_with(&data) {
        return Err(RunError::Overlap);
    }
    let _lock = lock_state(&state)?;
    fs::create_dir_all(state.join("dav-locks"))
        .map_err(|_| RunError::NotWritable(state.clone()))?;
    let fingerprint = tls::load_or_create(&state, &identity, SystemClock.now())?;
    let rng = StdRng::try_from_rng(&mut SysRng).map_err(|_| RunError::Random)?;
    let app = Arc::new(App::new(
        identity,
        fingerprint,
        Arc::new(SystemClock),
        rng,
        Store::new(state.clone()),
    )?);
    let listener = TcpListener::bind(address).await.map_err(RunError::Bind)?;

    let mut terminate = signal(SignalKind::terminate()).map_err(RunError::Signal)?;
    let mut interrupt = signal(SignalKind::interrupt()).map_err(RunError::Signal)?;
    let mut apache = Command::new("httpd")
        .args(["-DFOREGROUND", "-f", "/etc/opennas/httpd.conf"])
        .env("OPENNAS_STATE_DIR", &state)
        .env("OPENNAS_DATA_DIR", &data)
        .env("OPENNAS_INTERNAL_LISTEN", address.to_string())
        .kill_on_drop(true)
        .spawn()
        .map_err(RunError::StartApache)?;

    tokio::select! {
        result = apache.wait() => Err(RunError::ApacheExit(result.map_err(RunError::WaitApache)?)),
        _ = terminate.recv() => stop_apache(&mut apache, Signal::TERM).await,
        _ = interrupt.recv() => stop_apache(&mut apache, Signal::INT).await,
        _ = app.storage_lost.notified() => {
            stop_apache(&mut apache, Signal::TERM).await?;
            Err(StoreError::Uncertain.into())
        }
        _ = axum::serve(listener, server::router(Arc::clone(&app))) => {
            stop_apache(&mut apache, Signal::TERM).await?;
            Err(RunError::ServerStopped)
        }
    }
}

fn default_if_unset(error: env::VarError, default: &str) -> Result<String, env::VarError> {
    match error {
        env::VarError::NotPresent => Ok(default.to_owned()),
        other => Err(other),
    }
}

fn listen_address() -> Result<SocketAddr, RunError> {
    let value = env::var("OPENNAS_INTERNAL_LISTEN")
        .or_else(|error| default_if_unset(error, LISTEN_DEFAULT))
        .map_err(|_| RunError::ListenAddress)?;
    let address: SocketAddr = value.parse().map_err(|_| RunError::ListenAddress)?;
    if !address.ip().is_loopback() || address.port() == 0 {
        return Err(RunError::ListenAddress);
    }
    Ok(address)
}

fn directory(variable: &'static str, default: &str) -> Result<PathBuf, RunError> {
    let path = PathBuf::from(env::var_os(variable).unwrap_or_else(|| default.into()));
    if !path.is_absolute() {
        return Err(RunError::Directory(variable));
    }
    let resolved = path
        .canonicalize()
        .map_err(|_| RunError::NotWritable(path))?;
    // Apache interpolates these paths into quoted directive arguments.
    if resolved
        .to_str()
        .is_none_or(|path| path.contains(['"', '\\', '$']) || path.chars().any(char::is_control))
    {
        return Err(RunError::Directory(variable));
    }
    tempfile::NamedTempFile::new_in(&resolved)
        .map_err(|_| RunError::NotWritable(resolved.clone()))?;
    Ok(resolved)
}

fn lock_state(state: &Path) -> Result<fs::File, RunError> {
    let lock = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(state.join(".companion.lock"))
        .map_err(|_| RunError::Lock)?;
    lock.try_lock().map_err(|_| RunError::Lock)?;
    Ok(lock)
}

async fn stop_apache(apache: &mut Child, signal: Signal) -> Result<(), RunError> {
    if let Some(pid) = apache
        .id()
        .and_then(|pid| i32::try_from(pid).ok())
        .and_then(Pid::from_raw)
    {
        // A concurrently exited child may no longer be signalable; wait still reaps it.
        let _ = kill_process(pid, signal);
    }
    if let Ok(result) = timeout(Duration::from_secs(5), apache.wait()).await {
        result.map_err(RunError::WaitApache)?;
    } else {
        apache.kill().await.map_err(RunError::WaitApache)?;
    }
    Ok(())
}

fn healthcheck(address: SocketAddr) -> io::Result<()> {
    let limit = Some(Duration::from_secs(2));
    let mut stream = TcpStream::connect_timeout(&address, Duration::from_secs(2))?;
    stream.set_read_timeout(limit)?;
    stream.set_write_timeout(limit)?;
    stream.write_all(b"GET /pair/v1/info HTTP/1.1\r\nHost: localhost\r\nX-OpenNAS-Client-IP: 127.0.0.1\r\nConnection: close\r\n\r\n")?;
    let mut status = String::new();
    BufReader::new(stream.take(128)).read_line(&mut status)?;
    if status.starts_with("HTTP/1.1 200 ") {
        Ok(())
    } else {
        Err(io::Error::other("companion internal healthcheck failed"))
    }
}
