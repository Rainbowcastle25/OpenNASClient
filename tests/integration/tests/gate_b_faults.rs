#![allow(clippy::unwrap_used)]

#[path = "gate_b/gate_b_concurrency.rs"]
mod concurrency;
#[path = "gate_b/gate_b_crash.rs"]
mod crash;
#[path = "../src/fault_proxy.rs"]
mod fault_proxy;
#[path = "gate_b/gate_b_paths.rs"]
mod paths;
#[path = "gate_b/gate_b_transfer.rs"]
mod transfer;
