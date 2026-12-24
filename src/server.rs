//! The HTTP server behind the panel.

use std::{
    env, fs, future::Future, io, net::SocketAddr, os::unix::net::UnixDatagram, path::Path,
    time::Duration,
};

use axum::Router;
use tokio::{
    net::{TcpListener, UnixListener},
    sync::oneshot,
    time::sleep,
};

pub const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(10);

/// Opens the socket through which the proxy reaches the panel. Nobody else can,
/// because it is inside the data directory.
pub fn socket(dir: &Path, name: &str) -> io::Result<UnixListener> {
    fs::create_dir_all(dir)?;
    let path = dir.join(name);
    match fs::remove_file(&path) {
        Err(err) if err.kind() != io::ErrorKind::NotFound => Err(err),
        _ => UnixListener::bind(path),
    }
}

/// Tells systemd that the start worked, so that an upgrade knows it too.
pub fn notify_ready() -> io::Result<()> {
    if let Some(socket) = env::var_os("NOTIFY_SOCKET") {
        UnixDatagram::unbound()?.send_to(b"READY=1", socket)?;
    }
    Ok(())
}

/// Handles requests until `shutdown` resolves, then waits for in-flight
/// requests to finish.
pub async fn serve(
    listener: TcpListener,
    app: Router,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> io::Result<()> {
    run(listener, app, shutdown, SHUTDOWN_TIMEOUT).await
}

async fn run(
    listener: TcpListener,
    app: Router,
    shutdown: impl Future<Output = ()> + Send + 'static,
    timeout: Duration,
) -> io::Result<()> {
    let (stopping, stopped) = oneshot::channel();
    let app = app.into_make_service_with_connect_info::<SocketAddr>();
    let server = axum::serve(listener, app).with_graceful_shutdown(async move {
        shutdown.await;
        let _ = stopping.send(());
    });

    // axum waits for open connections forever, so one stuck client could
    // otherwise block a restart.
    let deadline = async {
        let _ = stopped.await;
        sleep(timeout).await;
    };

    tokio::select! {
        result = server.into_future() => result,
        () = deadline => Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "requests were still open when the shutdown timeout expired",
        )),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use axum::routing::get;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpStream,
        sync::Notify,
        task::JoinHandle,
    };

    use super::*;

    struct Fixture {
        release: Arc<Notify>,
        shutdown: oneshot::Sender<()>,
        server: JoinHandle<io::Result<()>>,
        client: JoinHandle<String>,
    }

    /// Starts a server and returns once a request is being handled. The request
    /// finishes only after `release` is notified.
    async fn server_with_request_in_flight(timeout: Duration) -> Fixture {
        let started = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let app = Router::new().route(
            "/",
            get({
                let (started, release) = (started.clone(), release.clone());
                move || async move {
                    started.notify_one();
                    release.notified().await;
                    "finished"
                }
            }),
        );

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (shutdown, on_shutdown) = oneshot::channel::<()>();
        let server = tokio::spawn(run(
            listener,
            app,
            async move {
                let _ = on_shutdown.await;
            },
            timeout,
        ));
        let client = tokio::spawn(async move {
            let mut stream = TcpStream::connect(addr).await.unwrap();
            stream
                .write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
                .await
                .unwrap();
            let mut response = String::new();
            let _ = stream.read_to_string(&mut response).await;
            response
        });
        started.notified().await;

        Fixture {
            release,
            shutdown,
            server,
            client,
        }
    }

    #[tokio::test]
    async fn shutdown_waits_for_in_flight_requests() {
        let fixture = server_with_request_in_flight(Duration::from_secs(5)).await;

        fixture.shutdown.send(()).unwrap();
        sleep(Duration::from_millis(50)).await;
        assert!(!fixture.server.is_finished());

        fixture.release.notify_one();
        assert!(fixture.client.await.unwrap().ends_with("finished"));
        fixture.server.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn shutdown_gives_up_on_stuck_requests() {
        let fixture = server_with_request_in_flight(Duration::from_millis(50)).await;

        fixture.shutdown.send(()).unwrap();
        let err = fixture.server.await.unwrap().unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
    }
}
