#![cfg_attr(test, allow(dead_code, unused_imports))]

mod backend;
mod limits;
mod metrics;
mod resp;
mod server;
mod valkey;

use std::net::{SocketAddr, TcpListener};
use std::sync::Mutex;
use std::thread::{self, JoinHandle};
use std::time::Duration;
use tokio::sync::watch;
use valkey_module::alloc::ValkeyAlloc;
use valkey_module::{valkey_module, Context, Status, ValkeyString, ValkeyValue};

struct ServerHandle {
    shutdown: watch::Sender<bool>,
    thread: JoinHandle<()>,
}

static SERVER: Mutex<Option<ServerHandle>> = Mutex::new(None);

/// The oldest supported version, 6.4.0. FalkorDB 6.0 returns too few results when a traversal revisits an
/// edge, and version 4 rounds doubles and alters control characters.
const MIN_FALKORDB_VERSION: i64 = 60_400;

/// Finds the version of the loaded FalkorDB module, which is named `graph`, in a `MODULE LIST` reply.
fn falkordb_version(modules: &ValkeyValue) -> Option<i64> {
    let text = |value: &ValkeyValue| match value {
        ValkeyValue::SimpleString(text) | ValkeyValue::BulkString(text) => Some(text.clone()),
        ValkeyValue::SimpleStringStatic(text) => Some((*text).to_owned()),
        ValkeyValue::BulkValkeyString(text) => Some(text.to_string_lossy()),
        ValkeyValue::StringBuffer(text) => String::from_utf8(text.clone()).ok(),
        _ => None,
    };
    let ValkeyValue::Array(modules) = modules else {
        return None;
    };
    modules.iter().find_map(|module| {
        let ValkeyValue::Array(fields) = module else {
            return None;
        };
        let field = |name: &str| {
            fields
                .as_chunks::<2>()
                .0
                .iter()
                .find(|[key, _]| text(key).as_deref() == Some(name))
                .map(|[_, value]| value)
        };
        match (field("name").and_then(text), field("ver")) {
            (Some(name), Some(ValkeyValue::Integer(version))) if name == "graph" => Some(*version),
            _ => None,
        }
    })
}

fn check_falkordb(modules: &ValkeyValue) -> Result<(), String> {
    match falkordb_version(modules) {
        Some(version) if version >= MIN_FALKORDB_VERSION => Ok(()),
        Some(version) => Err(format!(
            "FalkorDB 6.4 or later is required, but version {}.{}.{} is loaded",
            version / 10_000,
            version / 100 % 100,
            version % 100
        )),
        None => Err("load FalkorDB 6.4 or later before FalkorGremlin".into()),
    }
}

fn init(ctx: &Context, args: &[ValkeyString]) -> Status {
    let config = match server::Config::parse(args) {
        Ok(config) => config,
        Err(error) => {
            ctx.log_warning(&format!("FalkorGremlin configuration error: {error}"));
            return Status::Err;
        }
    };
    let supported = ctx
        .call("MODULE", &["LIST"])
        .map_err(|error| format!("could not list the loaded modules: {error}"))
        .and_then(|modules| check_falkordb(&modules));
    if let Err(error) = supported {
        ctx.log_warning(&format!("FalkorGremlin failed to start: {error}"));
        return Status::Err;
    }
    let address = SocketAddr::new(config.bind, config.port);

    metrics::reset();
    match start_server(config) {
        Ok(handle) => {
            *SERVER.lock().unwrap_or_else(|e| e.into_inner()) = Some(handle);
            ctx.log_notice(&format!("FalkorGremlin is listening on {address}"));
            Status::Ok
        }
        Err(error) => {
            ctx.log_warning(&format!("FalkorGremlin failed to start: {error}"));
            Status::Err
        }
    }
}

fn start_server(config: server::Config) -> Result<ServerHandle, String> {
    let tls = config
        .tls
        .as_ref()
        .map(server::TlsFiles::acceptor)
        .transpose()?;
    let valkey = config.valkey()?;
    let address = SocketAddr::new(config.bind, config.port);
    let listener =
        TcpListener::bind(address).map_err(|error| format!("could not bind {address}: {error}"))?;
    listener
        .set_nonblocking(true)
        .map_err(|error| format!("could not configure listener: {error}"))?;

    let (shutdown, shutdown_rx) = watch::channel(false);
    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    let thread = thread::Builder::new()
        .name("falkorgremlin-listener".into())
        .spawn(move || {
            let runtime = match tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
            {
                Ok(runtime) => runtime,
                Err(error) => {
                    let _ = ready_tx.send(Err(format!("could not start Tokio: {error}")));
                    return;
                }
            };

            let listener = match runtime
                .block_on(async { tokio::net::TcpListener::from_std(listener) })
            {
                Ok(listener) => listener,
                Err(error) => {
                    let _ = ready_tx.send(Err(format!("could not start TCP listener: {error}")));
                    return;
                }
            };

            let _ = ready_tx.send(Ok(()));
            runtime.block_on(server::serve(listener, config, tls, valkey, shutdown_rx));
        })
        .map_err(|error| format!("could not create listener thread: {error}"))?;

    match ready_rx.recv_timeout(Duration::from_secs(5)) {
        Ok(Ok(())) => Ok(ServerHandle { shutdown, thread }),
        Ok(Err(error)) => {
            let _ = thread.join();
            Err(error)
        }
        Err(error) => {
            let _ = shutdown.send(true);
            let _ = thread.join();
            Err(format!("listener startup timed out: {error}"))
        }
    }
}

fn deinit(ctx: &Context) -> Status {
    let handle = SERVER
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .take();
    if let Some(handle) = handle {
        let _ = handle.shutdown.send(true);
        if handle.thread.join().is_err() {
            ctx.log_warning("FalkorGremlin listener thread stopped unexpectedly");
            return Status::Err;
        }
    }
    Status::Ok
}

#[cfg(not(test))]
valkey_module! {
    name: "falkorgremlin",
    version: 1,
    allocator: (ValkeyAlloc, ValkeyAlloc),
    data_types: [],
    init: init,
    deinit: deinit,
    commands: [],
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requires_a_supported_falkordb() {
        let module = |name: &str, version: i64| {
            ValkeyValue::Array(vec![
                ValkeyValue::SimpleString("name".into()),
                ValkeyValue::BulkString(name.into()),
                ValkeyValue::SimpleString("ver".into()),
                ValkeyValue::Integer(version),
            ])
        };
        let check = |modules| check_falkordb(&ValkeyValue::Array(modules));
        assert!(check(vec![module("lua", 1), module("graph", 60_400)]).is_ok());
        assert!(check(vec![module("graph", 999_999)]).is_ok());
        for (version, name) in [(60_201, "6.2.1"), (42_401, "4.24.1")] {
            let error = check(vec![module("graph", version)]).unwrap_err();
            assert!(
                error.contains(&format!("version {name} is loaded")),
                "{error}"
            );
        }
        assert!(check(vec![module("lua", 60_400)])
            .unwrap_err()
            .contains("before FalkorGremlin"));
    }
}
