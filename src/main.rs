mod activity;
mod address;
mod alerts;
mod apps;
mod assistant;
mod auth;
mod backups;
mod builder;
mod catalog;
mod cron;
mod db;
mod disk;
mod docker;
mod error;
mod files;
mod github;
mod history;
mod http;
mod install;
mod journal;
mod logs;
mod metrics;
mod monitor;
mod panel_backup;
mod programs;
mod proxy;
mod recovery;
mod secrets;
mod server;
mod settings;
mod space;
mod storage;
mod tasks;
mod terminals;
mod upgrade;

use std::{
    env, io,
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command, ExitCode},
    sync::Arc,
};

use tokio::{
    net::TcpListener,
    signal::unix::{SignalKind, signal},
    sync::{Semaphore, watch},
    time::timeout,
};
use tokio_util::sync::CancellationToken;

use crate::{
    activity::Activity,
    alerts::Alerts,
    apps::Apps,
    assistant::Assistant,
    auth::Auth,
    backups::Backups,
    catalog::Catalog,
    disk::Disk,
    docker::Engine,
    files::Files,
    github::GitHub,
    history::History,
    http::Panel,
    journal::Journals,
    logs::Logs,
    metrics::Metrics,
    monitor::Monitor,
    panel_backup::PanelBackups,
    programs::Programs,
    proxy::{Proxy, SOCKET_FILE},
    recovery::Recovery,
    secrets::Secrets,
    settings::Sealed,
    tasks::Tasks,
    terminals::Terminals,
    upgrade::Upgrades,
};

// Loopback by default: exposing the panel must be an explicit choice.
const DEFAULT_ADDR: &str = "127.0.0.1:4600";
const DEFAULT_DATA: &str = "data";

/// Commands that run at the same time, for whoever asks through the API.
const MAX_COMMANDS: usize = 8;

const USAGE: &str = "\
Usage: plainship <command>

Commands:
  serve                Start the panel
  version              Print the version

Commands for the service, which need root:
  install              Install this version as a service, or upgrade to it
  upgrade [<version>]  Download a version, the latest by default, and install it
  revert               Go back to the version before the last upgrade
  reset-password       Give the administrator a new password, and turn off
                       two-factor sign-in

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
        ["install"] => install::install().await,
        ["upgrade"] => install::upgrade(None).await,
        ["upgrade", version] => install::upgrade(Some(version)).await,
        ["revert"] => install::revert().await,
        // Not in the usage, because only plainship-upgrade.service needs it.
        ["requested"] => install::requested().await,
        ["reset-password"] => reset_password(Path::new(install::DATA)).await,
        ["reset-password", "--data", data] => reset_password(Path::new(data)).await,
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

async fn reset_password(data: &Path) -> io::Result<()> {
    if !data.join("plainship.db").is_file() {
        let data = data.display();
        return Err(io::Error::other(format!("There is no panel in {data}.")));
    }
    let db = db::open(data).await?;
    let reset = auth::reset_password(&db).await.map_err(io::Error::other)?;
    let email = reset.email;
    println!("Sign in with {email} and this password, then change it in the settings:\n");
    println!("  {}", reset.password);
    println!("\nEveryone was signed out, and the access tokens of MCP clients were removed.");
    if reset.had_two_factor {
        println!("\nTwo-factor sign-in is off now. You can turn it on again in the settings.");
    }
    Ok(())
}

async fn serve(options: Options) -> io::Result<()> {
    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut terminate = signal(SignalKind::terminate())?;

    recovery::finish(&options.data)?;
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
    let sealed = Sealed::new(db.clone(), secrets.clone());
    let github = GitHub::new(sealed.clone()).map_err(io::Error::other)?;
    let apps = Apps::new(
        db.clone(),
        engine.clone(),
        secrets.clone(),
        proxy.clone(),
        github,
        Journals::open(options.data.join("deploys"))?,
    )
    .map_err(io::Error::other)?;
    let state = db.clone();
    let activity = Activity::new(db.clone());
    let (assistant_db, assistant_sealed) = (db.clone(), sealed.clone());
    let auth = Auth::new(db, &options.data, secrets.clone())
        .await
        .map_err(io::Error::other)?;

    let listener = TcpListener::bind(&options.addr).await?;
    let addr = listener.local_addr()?;
    let setup_link = auth.write_setup_link(addr)?;
    eprintln!("Plainship is at http://{addr}");
    if let Some(file) = setup_link {
        eprintln!(
            "The link that creates your account is in {}",
            file.display()
        );
    }

    if let Err(err) = activity.note_version(env!("CARGO_PKG_VERSION")).await {
        eprintln!("error: could not record the version: {err}");
    }

    let store = db::open_metrics(&options.data).await?;
    let metrics = Metrics::new(store.clone(), &options.data);
    let alerts = Alerts::open(store.clone(), sealed.clone())
        .await
        .map_err(io::Error::other)?;
    let settings = alerts.settings().await.map_err(io::Error::other)?;
    metrics.set_thresholds(settings.thresholds);
    let programs = Programs::new(engine.clone(), apps.clone());
    let terminals = Terminals::new(programs.clone());
    let tasks = Tasks::new(state.clone(), programs.clone());
    let backups = Backups::new(
        state.clone(),
        engine.clone(),
        apps.clone(),
        metrics.clone(),
        sealed.clone(),
    );
    let restart = CancellationToken::new();
    let panel_backups = PanelBackups::new(
        state.clone(),
        &options.data,
        sealed.clone(),
        apps.clone(),
        backups.clone(),
    );
    let recovery = Recovery::new(
        state,
        &options.data,
        engine.clone(),
        apps.clone(),
        backups.clone(),
        restart.clone(),
    );
    let upgrades = Upgrades::new(sealed.clone()).map_err(io::Error::other)?;
    let disk = Disk::new(engine.clone(), apps.clone(), &options.data).map_err(io::Error::other)?;
    let logs = Logs::open(db::open_logs(&options.data).await?, sealed)
        .await
        .map_err(io::Error::other)?;
    tokio::spawn(metrics.clone().watch(engine.clone(), apps.clone()));
    tokio::spawn(logs.clone().watch(engine.clone()));
    let monitor = Monitor {
        engine,
        apps: apps.clone(),
        metrics,
        history: History::open(store).await.map_err(io::Error::other)?,
        alerts,
        tasks: tasks.clone(),
        panel_backups: panel_backups.clone(),
    };
    let (overview_tx, overview) = watch::channel(None);
    tokio::spawn(monitor.clone().watch(overview_tx));
    tokio::spawn(proxy.watch());
    tokio::spawn(backups.clone().watch());
    tokio::spawn(tasks.clone().watch());
    tokio::spawn(panel_backups.clone().watch());
    tokio::spawn(recovery.clone().watch());
    tokio::spawn(upgrades.clone().watch());

    let catalog = Catalog::new(apps.clone(), logs.clone(), monitor.clone());
    // Before anyone can start another one.
    let unfinished = apps.unfinished_installs().await;
    let unfinished = unfinished.map_err(io::Error::other)?;
    tokio::spawn(catalog.clone().clean_up(unfinished));

    let closing = CancellationToken::new();
    let assistant = Assistant::open(
        assistant_db,
        secrets,
        assistant_sealed,
        apps.clone(),
        closing.clone(),
    )
    .await
    .map_err(io::Error::other)?;
    let panel = Arc::new(Panel {
        auth,
        apps,
        monitor,
        logs,
        activity,
        backups: backups.clone(),
        assistant: assistant.clone(),
        files: Files::new(programs.clone()),
        programs,
        terminals: terminals.clone(),
        tasks: tasks.clone(),
        commands: Semaphore::new(MAX_COMMANDS),
        panel_backups,
        recovery,
        upgrades,
        disk,
        catalog,
        overview,
        closing: closing.clone(),
    });
    let router = http::router(panel);
    assistant.connect(router.clone());
    let proxied = tokio::spawn(
        axum::serve(
            server::socket(&sockets, SOCKET_FILE)?,
            http::behind_proxy(router.clone()),
        )
        .with_graceful_shutdown(closing.clone().cancelled_owned())
        .into_future(),
    );
    server::notify_ready()?;
    let ending = restart.clone();
    let served = server::serve(listener, router, async move {
        tokio::select! {
            _ = interrupt.recv() => {}
            _ = terminate.recv() => {}
            () = ending.cancelled() => {}
        }
        closing.cancel();
    })
    .await;
    let _ = timeout(server::SHUTDOWN_TIMEOUT, proxied).await;
    // Even when a request was stuck, because an app can be waiting for its files
    // to be copied, and programs inside of the apps have to end.
    tokio::join!(backups.close(), terminals.close(), tasks.close());
    if restart.is_cancelled() {
        // The same process, so that systemd and whoever started it see no end.
        // Nothing of what this panel knew is left in memory after that.
        return Err(Command::new(env::current_exe()?)
            .args(env::args_os().skip(1))
            .exec());
    }
    served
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
