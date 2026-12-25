//! Taking care of the server itself: its disk, its version, and the way back
//! when it is lost.

use std::{net::SocketAddr, sync::Arc};

use axum::{
    Extension, Json,
    extract::{ConnectInfo, Path, State},
    http::StatusCode,
};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{Actor, Panel};
use crate::{
    disk::{Cleaned, Report},
    error::{Error, Result},
    panel_backup::{self},
    recovery::{Preview, Return, Wanted},
    upgrade::{self, Request, Version},
};

#[derive(Deserialize)]
pub struct Recover {
    /// The one of the setup link, which only the owner of the server has.
    token: String,
    #[serde(flatten)]
    wanted: Wanted,
}

#[derive(Deserialize)]
pub struct Retry {
    #[serde(default)]
    empty: bool,
}

#[derive(Deserialize)]
pub struct Enabled {
    enabled: bool,
}

#[derive(Deserialize)]
pub struct Check {
    check: bool,
}

/// Exactly one of them.
#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Wish {
    Version(String),
    Revert(bool),
}

/// What an assistant that was tricked must not be able to do.
fn only_a_person(actor: Actor) -> Result<()> {
    match actor {
        Actor::Person => Ok(()),
        _ => Err(Error::Forbidden(
            "Only a person can do this, in the settings of the panel.",
        )),
    }
}

pub async fn look_for_panel(
    State(panel): State<Arc<Panel>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Json(Recover { token, wanted }): Json<Recover>,
) -> Result<Json<Preview>> {
    panel.auth.check_setup(peer.ip(), &token)?;
    Ok(Json(panel.recovery.look(wanted).await?))
}

pub async fn bring_panel_back(
    State(panel): State<Arc<Panel>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Json(Recover { token, wanted }): Json<Recover>,
) -> Result<StatusCode> {
    panel.auth.check_setup(peer.ip(), &token)?;
    panel.recovery.bring_back(wanted, &panel.auth).await?;
    Ok(StatusCode::ACCEPTED)
}

pub async fn returns(State(panel): State<Arc<Panel>>) -> Result<Json<Vec<Return>>> {
    Ok(Json(panel.recovery.list().await?))
}

pub async fn retry_return(
    State(panel): State<Arc<Panel>>,
    Path(name): Path<String>,
    Json(Retry { empty }): Json<Retry>,
) -> Result<StatusCode> {
    panel.recovery.retry(&name, empty).await?;
    Ok(StatusCode::ACCEPTED)
}

pub async fn dismiss_returns(State(panel): State<Arc<Panel>>) -> Result<StatusCode> {
    panel.recovery.dismiss().await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn panel_backup(State(panel): State<Arc<Panel>>) -> Result<Json<panel_backup::Status>> {
    Ok(Json(panel.panel_backups.status().await?))
}

/// Turning it on makes a new recovery code, and this is the only time that
/// anyone sees it.
pub async fn set_panel_backup(
    State(panel): State<Arc<Panel>>,
    Extension(actor): Extension<Actor>,
    Json(Enabled { enabled }): Json<Enabled>,
) -> Result<Json<Value>> {
    only_a_person(actor)?;
    if !enabled {
        panel.panel_backups.turn_off().await?;
        return Ok(Json(json!({ "code": null })));
    }
    let code = panel.panel_backups.turn_on().await?;
    Ok(Json(json!({ "code": code })))
}

pub async fn run_panel_backup(State(panel): State<Arc<Panel>>) -> Result<StatusCode> {
    panel.panel_backups.run().await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn upgrades(State(panel): State<Arc<Panel>>) -> Result<Json<upgrade::Status>> {
    Ok(Json(panel.upgrades.status().await?))
}

pub async fn set_upgrades(
    State(panel): State<Arc<Panel>>,
    Json(Check { check }): Json<Check>,
) -> Result<StatusCode> {
    panel.upgrades.set_check(check).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn upgrade(
    State(panel): State<Arc<Panel>>,
    Extension(actor): Extension<Actor>,
    Json(wish): Json<Wish>,
) -> Result<StatusCode> {
    let request = match wish {
        Wish::Version(version) => Version::parse(&version).map(Request::Upgrade),
        Wish::Revert(revert) => {
            only_a_person(actor)?;
            revert.then_some(Request::Revert)
        }
    };
    let request =
        request.ok_or_else(|| Error::Invalid("That is not a version, like 1.2.0.".into()))?;
    // The panel stops for a moment, and would leave these halfway.
    if panel.apps.is_busy().await? {
        return Err(Error::Conflict(
            "An app is being deployed or backed up. Try again when that ends.".into(),
        ));
    }
    panel.upgrades.request(request).await?;
    Ok(StatusCode::ACCEPTED)
}

pub async fn disk(State(panel): State<Arc<Panel>>) -> Result<Json<Report>> {
    Ok(Json(panel.disk.report().await?))
}

pub async fn clean_disk(State(panel): State<Arc<Panel>>) -> Result<Json<Cleaned>> {
    Ok(Json(panel.disk.clean().await?))
}
