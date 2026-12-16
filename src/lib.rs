//! Counterfoil: immutable double-entry books on SQLite.
//!
//! Every write is a commit that appends whole-record versions; nothing is
//! updated in place. "Who changed this field" comes from comparing versions.
//! The same API is available three ways, all through the [`Books`] trait:
//!
//! - [`Store`]: the books embedded in your process (one SQLite file).
//! - [`Client`]: the books behind a `counterfoil serve` HTTP server.
//! - the `counterfoil` CLI, which uses either of the above.

pub mod balance;
pub mod diff;
pub mod error;
pub mod model;
pub mod order;
mod reports;
pub mod store;

#[cfg(feature = "client")]
pub mod client;
#[cfg(feature = "server")]
pub mod server;

use std::future::Future;

use serde_json::Value;

#[cfg(feature = "client")]
pub use client::Client;
pub use error::{Error, Result};
pub use model::*;
pub use store::Store;

/// The books API, implemented by the embedded [`Store`] and the HTTP
/// [`Client`] alike, so code written against it runs in either mode.
pub trait Books: Send + Sync {
    fn status(&self) -> impl Future<Output = Result<Summary>> + Send;

    /// Apply all changes atomically as one commit.
    fn commit(&self, request: CommitRequest) -> impl Future<Output = Result<CommitResult>> + Send;

    /// A record now, or as of commit `at`.
    fn entity(
        &self,
        id: EntityId,
        at: Option<CommitId>,
    ) -> impl Future<Output = Result<EntityView>> + Send;

    /// Field-level history of a record, optionally for one field.
    fn history(
        &self,
        id: EntityId,
        field: Option<&str>,
    ) -> impl Future<Output = Result<Vec<HistoryEntry>>> + Send;

    fn report(&self, report: Report, query: &Query) -> impl Future<Output = Result<Value>> + Send;

    /// Recompute the commit hash chain.
    fn verify(&self) -> impl Future<Output = Result<VerifyResult>> + Send;
}

impl Books for Store {
    fn status(&self) -> impl Future<Output = Result<Summary>> + Send {
        Store::status(self)
    }

    fn commit(&self, request: CommitRequest) -> impl Future<Output = Result<CommitResult>> + Send {
        Store::commit(self, request)
    }

    fn entity(
        &self,
        id: EntityId,
        at: Option<CommitId>,
    ) -> impl Future<Output = Result<EntityView>> + Send {
        Store::entity(self, id, at)
    }

    fn history(
        &self,
        id: EntityId,
        field: Option<&str>,
    ) -> impl Future<Output = Result<Vec<HistoryEntry>>> + Send {
        Store::history(self, id, field)
    }

    fn report(&self, report: Report, query: &Query) -> impl Future<Output = Result<Value>> + Send {
        Store::report(self, report, query)
    }

    fn verify(&self) -> impl Future<Output = Result<VerifyResult>> + Send {
        Store::verify(self)
    }
}

/// Compiles the README's Rust examples as doctests.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
pub struct ReadmeDoctests;
