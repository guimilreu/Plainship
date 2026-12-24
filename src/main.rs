mod apps;
mod auth;
mod db;
mod docker;
mod error;
mod http;
mod monitor;
mod server;

use std::{env, io, path::PathBuf, process::ExitCode, sync::Arc};

use tokio::{
    net::TcpListener,
    signal::unix::{SignalKind, signal},
    sync::watch,
};
use tokio_util::sync::CancellationToken;

use crate::{apps::Apps, auth::Auth, docker::Engine, http::Panel};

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
";

struct Options {
    addr: String,
    data: PathBuf,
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
    };
    let (pairs, rest) = args.as_chunks::<2>();
    for [name, value] in pairs {
        match *name {
            "--addr" => options.addr = (*value).to_owned(),
            "--data" => options.data = value.into(),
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
    let apps = Apps::new(db.clone(), engine.clone());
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

    let closing = CancellationToken::new();
    let panel = Arc::new(Panel {
        auth,
        apps,
        engine,
        overview,
        closing: closing.clone(),
    });
    server::serve(listener, http::router(panel), async move {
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
            &["--addr", "a", "--data"],
        ] {
            assert!(parse(args).is_none(), "{args:?}");
        }
    }
}
