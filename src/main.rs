mod apps;
mod auth;
mod builder;
mod db;
mod docker;
mod error;
mod github;
mod http;
mod journal;
mod monitor;
mod proxy;
mod secrets;
mod server;
mod settings;

use std::{env, io, path::PathBuf, process::ExitCode, sync::Arc};

use tokio::{
    net::TcpListener,
    signal::unix::{SignalKind, signal},
    sync::watch,
};
use tokio_util::sync::CancellationToken;

use crate::{
    apps::Apps,
    auth::Auth,
    docker::Engine,
    github::GitHub,
    http::Panel,
    journal::Journals,
    proxy::{Proxy, SOCKET_FILE},
    secrets::Secrets,
    settings::Sealed,
};

// Loopback by default: exposing the panel must be an explicit choice.
const DEFAULT_ADDR: &str = "127.0.0.1:4600";
const DEFAULT_DATA: &str = "data";

const USAGE: &str = "\
Usage: plainship <command>

Commands:
  serve      Start the panel
  version    Print the version

Options for serve:
  --addr <host:port>   Where to listen (default: 127.0.0.1:4600)
  --data <directory>   Where to keep everything (default: ./data)
  --http-port <port>   Where domains answer without HTTPS (default: 80)
  --https-port <port>  Where domains answer (default: 443)
";

struct Options {
    addr: String,
    data: PathBuf,
    http_port: u16,
    https_port: u16,
}

#[tokio::main]
async fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();

    let result = match args[..] {
        ["serve", ref options @ ..] => match parse(options) {
            Some(options) => serve(options).await,
            None => return usage(),
        },
        ["version"] => {
            println!("{}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        _ => return usage(),
    };

    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}

fn usage() -> ExitCode {
    eprint!("{USAGE}");
    ExitCode::from(2)
}

fn parse(args: &[&str]) -> Option<Options> {
    let mut options = Options {
        addr: DEFAULT_ADDR.to_owned(),
        data: DEFAULT_DATA.into(),
        http_port: 80,
        https_port: 443,
    };
    let (pairs, rest) = args.as_chunks::<2>();
    for [name, value] in pairs {
        match *name {
            "--addr" => options.addr = (*value).to_owned(),
            "--data" => options.data = value.into(),
            "--http-port" => options.http_port = value.parse().ok()?,
            "--https-port" => options.https_port = value.parse().ok()?,
            _ => return None,
        }
    }
    rest.is_empty().then_some(options)
}

async fn serve(options: Options) -> io::Result<()> {
    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut terminate = signal(SignalKind::terminate())?;

    let db = db::open(&options.data).await?;
    let instance = auth::token().map_err(io::Error::other)?;
    let instance = db::setting_or(&db, "instance", &instance[..16])
        .await
        .map_err(io::Error::other)?;
    let engine = Engine::connect(instance).map_err(io::Error::other)?;
    let secrets = Secrets::open(&options.data)?;
    // Docker needs a full path to share the directory with the proxy.
    let sockets = options.data.canonicalize()?.join("run");
    let proxy = Proxy::new(
        db.clone(),
        engine.clone(),
        (options.http_port, options.https_port),
        sockets.clone(),
    );
    let github = GitHub::new(Sealed::new(db.clone(), secrets.clone())).map_err(io::Error::other)?;
    let apps = Apps::new(
        db.clone(),
        engine.clone(),
        secrets,
        proxy.clone(),
        github,
        Journals::open(options.data.join("deploys"))?,
    );
    let auth = Auth::new(db).await.map_err(io::Error::other)?;

    let listener = TcpListener::bind(&options.addr).await?;
    let addr = listener.local_addr()?;
    match auth.setup_token() {
        // After the #, so it never reaches a server log or another site.
        Some(token) => eprintln!("Create your account at http://{addr}/#setup={token}"),
        None => eprintln!("Plainship is at http://{addr}"),
    }

    let (overview_tx, overview) = watch::channel(monitor::Overview::default());
    tokio::spawn(monitor::watch(engine.clone(), apps.clone(), overview_tx));
    tokio::spawn(proxy.watch());

    let closing = CancellationToken::new();
    let panel = Arc::new(Panel {
        auth,
        apps,
        engine,
        overview,
        closing: closing.clone(),
    });
    let router = http::router(panel);
    tokio::spawn(
        axum::serve(
            server::socket(&sockets, SOCKET_FILE)?,
            http::behind_proxy(router.clone()),
        )
        .with_graceful_shutdown(closing.clone().cancelled_owned())
        .into_future(),
    );
    server::serve(listener, router, async move {
        tokio::select! {
            _ = interrupt.recv() => {}
            _ = terminate.recv() => {}
        }
        closing.cancel();
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_have_defaults_and_refuse_mistakes() {
        assert_eq!(parse(&[]).unwrap().addr, DEFAULT_ADDR);
        let options = parse(&["--data", "/srv/plainship", "--addr", "0.0.0.0:80"]).unwrap();
        assert_eq!(options.addr, "0.0.0.0:80");
        assert_eq!(options.data, PathBuf::from("/srv/plainship"));
        for args in [
            &["--addr"][..],
            &["--port", "80"],
            &["--http-port", "http"],
            &["--addr", "a", "--data"],
        ] {
            assert!(parse(args).is_none(), "{args:?}");
        }
    }
}
