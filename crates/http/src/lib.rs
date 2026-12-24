//! HTTP/HTTPS engine: probing, dynamic multi-connection ranges, resume, retries.

mod auth;
mod checkpoint;
mod client;
mod disk;
mod ftp;
mod local_proxy;
mod name;
mod page;
mod plan;
mod probe;
mod range;
mod run;
mod single;
mod source;
mod state;
mod writer;

use sluice_core::{
    BoxFuture, Engine, Job, JobContext, Outcome, ProbeInfo, ProxySetting, RequestSpec, Result,
    TaskKind,
};

pub use local_proxy::LocalProxy;
pub use name::clean_file_name;
pub use page::led_home;

/// Builds the client both engines use. HTTP/1.1 only, so that every range gets its own
/// connection; redirects to another host must drop Cookie and Authorization.
///
/// `fallback` is `Settings::proxy_fallback`.
pub fn build_client(proxy: &ProxySetting, fallback: bool) -> Result<reqwest::Client> {
    client::build_client(proxy, fallback)
}

/// The client that fetches pages for plugins, with the same proxy rules. It follows no
/// redirect by itself: every hop has to be checked first. Names lead to this computer or
/// the home network only if `sites` has them as they are, without a wildcard.
pub fn build_page_client(
    proxy: &ProxySetting,
    fallback: bool,
    sites: &[String],
) -> Result<reqwest::Client> {
    client::page_client(proxy, fallback, page::PageResolver::new(proxy, sites))
}

pub struct HttpEngine {
    client: reqwest::Client,
}

impl HttpEngine {
    pub fn new(client: reqwest::Client) -> Self {
        Self { client }
    }
}

impl Engine for HttpEngine {
    fn kind(&self) -> TaskKind {
        TaskKind::Http
    }
    fn probe<'a>(&'a self, request: &'a RequestSpec) -> BoxFuture<'a, Result<ProbeInfo>> {
        Box::pin(probe::probe(&self.client, request))
    }
    fn run(&self, job: Job, ctx: JobContext) -> BoxFuture<'_, Result<Outcome>> {
        Box::pin(run::run(&self.client, job, ctx))
    }
}
