//! The service futures are spawned from HTTP handlers and the scheduler, so they must be `Send`.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use chrono::Utc;
use gp_backup::create::{create_backup, CreateRequest, Deps};
use gp_backup::ports::ServerView;
use gp_backup::restore::{restore_backup, Files, RestoreRequest};

fn assert_send<T: Send>(_: &T) {}

#[allow(dead_code)]
fn create_future_is_send(deps: &Deps<'_>, server: &ServerView, request: CreateRequest) {
    let future = create_backup(deps, server, request, Utc::now());
    assert_send(&future);
}

#[allow(dead_code)]
fn restore_future_is_send(
    deps: &Deps<'_>,
    files: Arc<dyn Files>,
    server: &ServerView,
    request: RestoreRequest,
) {
    let future = restore_backup(deps, files, server, request, Utc::now());
    assert_send(&future);
}

#[test]
fn compiles() {}
