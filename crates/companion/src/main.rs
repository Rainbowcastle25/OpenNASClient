#[cfg(any(unix, test))]
mod admin;
#[cfg(any(unix, test))]
mod config;
#[cfg(any(unix, test))]
mod security;
#[cfg(any(unix, test))]
mod server;
#[cfg(any(unix, test))]
mod store;

#[cfg(unix)]
mod runtime;
#[cfg(unix)]
mod tls;

#[cfg(unix)]
fn main() -> std::process::ExitCode {
    runtime::main()
}

#[cfg(not(unix))]
fn main() -> std::process::ExitCode {
    eprintln!("OpenNAS Companion runs in the Linux container.");
    std::process::ExitCode::FAILURE
}
