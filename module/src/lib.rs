#![cfg_attr(test, allow(dead_code, unused_imports))]

mod backend;
mod server;

use std::net::TcpListener;
use std::sync::Mutex;
use std::thread::{self, JoinHandle};
use std::time::Duration;
use tokio::sync::watch;
use valkey_module::alloc::ValkeyAlloc;
use valkey_module::{valkey_module, Context, Status, ValkeyString};

struct ServerHandle {
    shutdown: watch::Sender<bool>,
    thread: JoinHandle<()>,
}

static SERVER: Mutex<Option<ServerHandle>> = Mutex::new(None);

fn init(ctx: &Context, args: &[ValkeyString]) -> Status {
    let config = match server::Config::parse(args) {
        Ok(config) => config,
        Err(error) => {
            ctx.log_warning(&format!("FalkorGremlin configuration error: {error}"));
            return Status::Err;
        }
    };
    let port = config.port;

    match start_server(config) {
        Ok(handle) => {
            *SERVER.lock().unwrap_or_else(|e| e.into_inner()) = Some(handle);
            ctx.log_notice(&format!("FalkorGremlin is listening on 127.0.0.1:{port}"));
            Status::Ok
        }
        Err(error) => {
            ctx.log_warning(&format!("FalkorGremlin failed to start: {error}"));
            Status::Err
        }
    }
}

fn start_server(config: server::Config) -> Result<ServerHandle, String> {
    let address = format!("127.0.0.1:{}", config.port);
    let listener = TcpListener::bind(&address)
        .map_err(|error| format!("could not bind {address}: {error}"))?;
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
            runtime.block_on(server::serve(listener, config, shutdown_rx));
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
