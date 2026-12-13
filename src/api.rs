//! Local session exchange, workspace draft API and authenticated event transport.

use crate::{
    file_tx::FileEngine,
    file_watch::{Change, Replay},
    fs_guard::ApprovedRoot,
    model::{Workspace, WorkspaceStore},
    security::{self, Security},
    workbench::{self, Problem, Shared, Workbench},
};
use axum::{
    Json, Router,
    extract::{Query, State, rejection::JsonRejection},
    http::{HeaderMap, StatusCode, header},
    response::{
        IntoResponse, Response,
        sse::{Event, KeepAlive, Sse},
    },
    routing::{get, post, put},
};
use serde::Deserialize;
use serde_json::json;
use std::{
    collections::VecDeque,
    convert::Infallible,
    io,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

#[derive(Clone)]
pub(crate) struct AppState {
    pub security: Security,
    pub workbench: Shared,
    shutdown: tokio::sync::watch::Sender<bool>,
}

pub fn local_router(
    dev_demo: bool,
    security: Security,
    store: WorkspaceStore,
    engine: FileEngine,
    isolated: Option<ApprovedRoot>,
    selections: Vec<PathBuf>,
    shutdown: tokio::sync::watch::Sender<bool>,
) -> io::Result<Router> {
    let state = AppState {
        security: security.clone(),
        workbench: Arc::new(Mutex::new(Workbench::new(
            store, engine, isolated, selections,
        )?)),
        shutdown,
    };
    let watcher = Arc::downgrade(&state.workbench);
    std::thread::spawn(move || {
        while let Some(state) = watcher.upgrade() {
            state.lock().expect("workbench lock").watch_tick();
            drop(state);
            std::thread::sleep(Duration::from_millis(180));
        }
    });
    Ok(crate::assets::router(dev_demo)
        .merge(
            Router::new()
                .route("/api/session/exchange", post(exchange))
                .route("/api/bootstrap", get(bootstrap))
                .route("/api/workspace", put(save))
                .route("/api/events", get(events))
                .route("/api/system/shutdown", post(shutdown_service))
                .merge(workbench::routes())
                .with_state(state),
        )
        .layer(axum::middleware::from_fn_with_state(
            security,
            security::guard,
        )))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ShutdownRequest {}

async fn shutdown_service(
    State(state): State<AppState>,
    req: Result<Json<ShutdownRequest>, JsonRejection>,
) -> Response {
    if req.is_err() {
        return security::failure(
            StatusCode::BAD_REQUEST,
            "INVALID_REQUEST",
            "invalid shutdown request",
        );
    }
    state.shutdown.send_replace(true);
    Json(json!({"stopping":true})).into_response()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Startup {
    ticket: String,
}

async fn exchange(
    State(state): State<AppState>,
    req: Result<Json<Startup>, JsonRejection>,
) -> Response {
    let Ok(Json(request)) = req else {
        return security::failure(
            StatusCode::BAD_REQUEST,
            "INVALID_REQUEST",
            "invalid startup ticket request",
        );
    };
    match state.security.exchange(&request.ticket) {
        Ok(cookie) => {
            ([(header::SET_COOKIE, cookie)], Json(json!({ "next": "/" }))).into_response()
        }
        Err(StatusCode::UNAUTHORIZED) => security::failure(
            StatusCode::UNAUTHORIZED,
            "INVALID_TICKET",
            "invalid or expired startup ticket",
        ),
        Err(_) => security::failure(
            StatusCode::INTERNAL_SERVER_ERROR,
            "SESSION_ERROR",
            "could not start local session",
        ),
    }
}

async fn bootstrap(State(state): State<AppState>) -> Response {
    let output = tokio::task::spawn_blocking(move || {
        state.workbench.lock().expect("workbench lock").bootstrap()
    })
    .await;
    match output {
        Ok(Ok(value)) => Json(value).into_response(),
        Ok(Err(error)) => error.into_response(),
        Err(_) => security::failure(
            StatusCode::INTERNAL_SERVER_ERROR,
            "WORKSPACE_IO",
            "workspace unavailable",
        ),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SaveRequest {
    base_revision: u64,
    workspace: Workspace,
}

async fn save(
    State(state): State<AppState>,
    req: Result<Json<SaveRequest>, JsonRejection>,
) -> Response {
    let Ok(Json(request)) = req else {
        return security::failure(
            StatusCode::BAD_REQUEST,
            "INVALID_REQUEST",
            "invalid workspace draft",
        );
    };
    let result = tokio::task::spawn_blocking(move || {
        let mut w = state.workbench.lock().expect("workbench lock");
        let revision = w.store.save(request.base_revision, request.workspace)?;
        w.publish_workspace(revision);
        let pending: Vec<_> = w
            .store
            .registry()?
            .owned_targets()
            .map(|target| target.target_id.clone())
            .collect();
        Ok::<_, Problem>(json!({"revision":revision, "pendingTargets":pending}))
    })
    .await;
    match result {
        Ok(Ok(result)) => Json(result).into_response(),
        Ok(Err(error)) => error.into_response(),
        Err(_) => security::failure(
            StatusCode::INTERNAL_SERVER_ERROR,
            "WORKSPACE_IO",
            "workspace save failed",
        ),
    }
}

#[derive(Deserialize)]
struct Cursor {
    since: Option<String>,
}

async fn events(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<Cursor>,
) -> impl IntoResponse {
    let cursor = headers
        .get("last-event-id")
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned)
        .or(query.since)
        .unwrap_or_else(|| {
            state
                .workbench
                .lock()
                .expect("workbench lock")
                .events
                .cursor()
                .to_owned()
        });
    let queue = VecDeque::from([Event::default().comment("ATELIER local SSE")]);
    let stream = futures_util::stream::unfold(
        (state.workbench, state.shutdown.subscribe(), cursor, queue),
        |(state, stopped, mut cursor, mut queue)| async move {
            loop {
                if *stopped.borrow() {
                    return None;
                }
                if let Some(event) = queue.pop_front() {
                    return Some((Ok::<_, Infallible>(event), (state, stopped, cursor, queue)));
                }
                {
                    let w = state.lock().expect("workbench lock");
                    match w.events.replay_after(&cursor) {
                        Replay::Events(events) => {
                            for entry in events {
                                let kind = match &entry.change {
                                    Change::ExternalChange { .. } => "external_change",
                                    Change::BaseUpdated { .. } => "base_updated",
                                    Change::WorkspaceChanged => "workspace_changed",
                                };
                                cursor.clone_from(&entry.event_id);
                                queue.push_back(
                                    Event::default()
                                        .event(kind)
                                        .id(&cursor)
                                        .data(serde_json::to_string(entry).unwrap()),
                                );
                            }
                        }
                        Replay::ResyncRequired => {
                            cursor = w.events.cursor().to_owned();
                            queue.push_back(
                                Event::default().event("resync_required").id(&cursor).data(
                                    json!({"eventId":cursor,"revision":w.revision()}).to_string(),
                                ),
                            );
                        }
                    }
                }
                if queue.is_empty() {
                    tokio::time::sleep(Duration::from_millis(180)).await;
                }
            }
        },
    );
    Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_secs(15)))
}
