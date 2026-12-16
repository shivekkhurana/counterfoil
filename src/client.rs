//! The client SDK: the [`Books`](crate::Books) API over HTTP, talking to a
//! `counterfoil serve` server. Errors come back as the same [`Error`] values
//! the server produced.

use std::future::Future;

use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::Books;
use crate::error::{Error, Result};
use crate::model::{
    CommitId, CommitRequest, CommitResult, EntityId, EntityView, HistoryEntry, Query, Report,
    Summary, VerifyResult,
};

#[derive(Clone, Debug)]
pub struct Client {
    http: reqwest::Client,
    base: String,
}

#[derive(Deserialize)]
struct Envelope {
    error: Error,
}

impl Client {
    /// `base_url` is the server root, e.g. `http://127.0.0.1:8080`.
    pub fn new(base_url: impl Into<String>) -> Self {
        Self {
            http: reqwest::Client::new(),
            base: base_url.into().trim_end_matches('/').to_owned(),
        }
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base)
    }

    async fn send<T: DeserializeOwned>(&self, request: reqwest::RequestBuilder) -> Result<T> {
        let response = request.send().await.map_err(|error| {
            Error::internal(format!("request to {} failed: {error}", self.base))
        })?;
        let status = response.status();
        let bytes = response.bytes().await.map_err(Error::internal)?;
        if status.is_success() {
            return serde_json::from_slice(&bytes).map_err(Error::internal);
        }
        Err(match serde_json::from_slice::<Envelope>(&bytes) {
            Ok(envelope) => envelope.error,
            Err(_) => Error::internal(format!(
                "HTTP {status}: {}",
                String::from_utf8_lossy(&bytes)
            )),
        })
    }

    pub async fn status(&self) -> Result<Summary> {
        self.send(self.http.get(self.url("/v1/status"))).await
    }

    pub async fn commit(&self, request: CommitRequest) -> Result<CommitResult> {
        self.send(self.http.post(self.url("/v1/commits")).json(&request))
            .await
    }

    pub async fn entity(&self, id: EntityId, at: Option<CommitId>) -> Result<EntityView> {
        let mut request = self.http.get(self.url(&format!("/v1/entities/{id}")));
        if let Some(at) = at {
            request = request.query(&[("at", at)]);
        }
        self.send(request).await
    }

    pub async fn history(&self, id: EntityId, field: Option<&str>) -> Result<Vec<HistoryEntry>> {
        let mut request = self
            .http
            .get(self.url(&format!("/v1/entities/{id}/history")));
        if let Some(field) = field {
            request = request.query(&[("field", field)]);
        }
        self.send(request).await
    }

    pub async fn report(&self, report: Report, query: &Query) -> Result<Value> {
        let path = format!("/v1/reports/{}", report.as_str());
        self.send(self.http.post(self.url(&path)).json(query)).await
    }

    pub async fn verify(&self) -> Result<VerifyResult> {
        self.send(self.http.get(self.url("/v1/verify"))).await
    }
}

impl Books for Client {
    fn status(&self) -> impl Future<Output = Result<Summary>> + Send {
        Client::status(self)
    }

    fn commit(&self, request: CommitRequest) -> impl Future<Output = Result<CommitResult>> + Send {
        Client::commit(self, request)
    }

    fn entity(
        &self,
        id: EntityId,
        at: Option<CommitId>,
    ) -> impl Future<Output = Result<EntityView>> + Send {
        Client::entity(self, id, at)
    }

    fn history(
        &self,
        id: EntityId,
        field: Option<&str>,
    ) -> impl Future<Output = Result<Vec<HistoryEntry>>> + Send {
        Client::history(self, id, field)
    }

    fn report(&self, report: Report, query: &Query) -> impl Future<Output = Result<Value>> + Send {
        Client::report(self, report, query)
    }

    fn verify(&self) -> impl Future<Output = Result<VerifyResult>> + Send {
        Client::verify(self)
    }
}
