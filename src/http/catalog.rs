//! The catalog, and the first steps of what comes from it.

use std::sync::Arc;

use axum::{
    Extension, Json,
    extract::{Path, State},
    http::StatusCode,
};

use super::{Panel, activity::About};
use crate::{
    catalog::{self, Offer, Progress, Request},
    error::Result,
};

pub async fn list() -> Json<Vec<Offer>> {
    Json(catalog::offers())
}

pub async fn install(
    State(panel): State<Arc<Panel>>,
    Path(id): Path<String>,
    Json(request): Json<Request>,
) -> Result<(StatusCode, Extension<About>)> {
    let name = request.name.clone();
    panel.catalog.install(&id, request).await?;
    Ok((StatusCode::ACCEPTED, Extension(About(name))))
}

pub async fn progress(
    State(panel): State<Arc<Panel>>,
    Path(name): Path<String>,
) -> Result<Json<Progress>> {
    Ok(Json(panel.catalog.progress(&name).await?))
}

pub async fn dismiss(
    State(panel): State<Arc<Panel>>,
    Path(name): Path<String>,
) -> Result<StatusCode> {
    let app = panel.apps.get(&name).await?;
    panel.apps.dismiss_steps(&app).await?;
    Ok(StatusCode::NO_CONTENT)
}
