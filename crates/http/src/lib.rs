//! HTTP/HTTPS engine: probing, dynamic multi-connection ranges, resume, retries.

mod auth;
mod checkpoint;
mod client;
mod disk;
mod ftp;
mod local_proxy;
mod name;
mod pace;
mod page;
mod plan;
mod probe;
mod range;
mod run;
mod single;
mod source;
mod state;
mod system_proxy;
mod writer;

use std::{collections::VecDeque, sync::Mutex};

use sluice_core::{
    BoxFuture, Engine, Job, JobContext, Outcome, ProbeInfo, ProxySetting, RequestSpec, Result,
    TaskKind,
};

pub use local_proxy::LocalProxy;
pub use name::clean_file_name;
pub use page::led_home;

use source::Mirror;

/// Builds a client that follows redirects itself; it drops Cookie and Authorization on
/// the way to another host, but no other header. HTTP/1.1 only, so that every range gets
/// its own connection.
///
/// `fallback` is `Settings::proxy_fallback`.
pub fn build_client(proxy: &ProxySetting, fallback: bool) -> Result<reqwest::Client> {
    client::build_client(proxy, fallback)
}

/// The client for [`HttpEngine`]. It follows no redirect by itself, because the engine
/// decides which headers may go to another host.
pub fn build_file_client(proxy: &ProxySetting, fallback: bool) -> Result<reqwest::Client> {
    client::build_file_client(proxy, fallback)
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

/// So many links are remembered with the address they led to.
const MAX_MIRRORS: usize = 64;

pub struct HttpEngine {
    client: reqwest::Client,
    /// Where redirecting links led when they were probed. Such an address can hold a
    /// signature, so it is only kept here and never saved.
    mirrors: Mutex<VecDeque<(RequestSpec, Mirror)>>,
}

impl HttpEngine {
    /// `client` comes from [`build_file_client`].
    pub fn new(client: reqwest::Client) -> Self {
        Self {
            client,
            mirrors: Mutex::default(),
        }
    }

    fn mirrors(&self) -> std::sync::MutexGuard<'_, VecDeque<(RequestSpec, Mirror)>> {
        self.mirrors.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn remember(&self, request: &RequestSpec, mirror: Option<Mirror>) {
        let mut mirrors = self.mirrors();
        mirrors.retain(|(known, _)| known != request);
        if let Some(mirror) = mirror {
            mirrors.push_back((request.clone(), mirror));
            if mirrors.len() > MAX_MIRRORS {
                mirrors.pop_front();
            }
        }
    }

    fn mirror_of(&self, request: &RequestSpec) -> Option<Mirror> {
        let mirrors = self.mirrors();
        let (_, mirror) = mirrors.iter().find(|(known, _)| known == request)?;
        Some(mirror.clone())
    }
}

impl Engine for HttpEngine {
    fn kind(&self) -> TaskKind {
        TaskKind::Http
    }
    fn probe<'a>(&'a self, request: &'a RequestSpec) -> BoxFuture<'a, Result<ProbeInfo>> {
        Box::pin(async move {
            let (info, mirror) = probe::probe(&self.client, request).await?;
            self.remember(request, mirror);
            Ok(info)
        })
    }
    fn run(&self, job: Job, ctx: JobContext) -> BoxFuture<'_, Result<Outcome>> {
        let mirror = self.mirror_of(&job.request);
        Box::pin(run::run(&self.client, job, ctx, mirror))
    }
}
