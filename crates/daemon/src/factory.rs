//! Builds the engine set from settings. The HTTP and HLS engines share one
//! reqwest client so connections and proxy settings are common.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use sluice_core::{
    BoxFuture, Engine, Error, ErrorKind, Job, JobContext, Outcome, ProbeInfo, ProxySetting,
    RequestSpec, Result, Settings, TaskKind,
};
use sluice_hls::{HlsEngine, SoundEngine};
use sluice_http::{HttpEngine, LocalProxy};
use sluice_manager::EngineFactory;
use tokio_util::sync::CancellationToken;

/// A proxy may start a little later than Sluice, at sign-in for example.
const PROXY_PATIENCE: Duration = Duration::from_secs(8);
const LOOK_AGAIN: Duration = Duration::from_millis(500);

/// Captures the ffmpeg location once; it does not depend on settings.
pub fn engine_factory(ffmpeg: Option<PathBuf>) -> EngineFactory {
    Box::new(move |settings: &Settings| engines(settings, ffmpeg.clone(), PROXY_PATIENCE))
}

/// `patience`: how long a proxy that is not running may take to appear.
pub(crate) fn engines(
    settings: &Settings,
    ffmpeg: Option<PathBuf>,
    patience: Duration,
) -> Result<Vec<Arc<dyn Engine>>> {
    let client = sluice_http::build_client(&settings.proxy, settings.proxy_fallback)?;
    let http: Arc<dyn Engine> = Arc::new(HttpEngine::new(client.clone()));
    let hls: Arc<dyn Engine> = Arc::new(HlsEngine::new(client, ffmpeg.clone()));
    let [http, hls] = match &settings.proxy {
        ProxySetting::Manual { url } if !settings.proxy_fallback => [http, hls].map(|inner| {
            let proxy = LocalProxy::new(url).map(Arc::new);
            let engine = OnlyProxied {
                inner,
                proxy,
                patience,
            };
            Arc::new(engine) as Arc<dyn Engine>
        }),
        _ => [http, hls],
    };
    // Outside of the check above, which so sees every link.
    let http = Arc::new(SoundEngine::new(http, ffmpeg));
    Ok(vec![http, hls])
}

/// An engine while nothing may go around the proxy.
struct OnlyProxied {
    inner: Arc<dyn Engine>,
    /// Known when it is on this computer.
    proxy: Option<Arc<LocalProxy>>,
    patience: Duration,
}

fn proxy_down(kind: ErrorKind) -> Error {
    Error::new(kind, "无法连接代理：请确认代理程序已启动")
}

impl OnlyProxied {
    /// FTP never uses the proxy.
    fn allowed(request: &RequestSpec) -> Result<()> {
        let scheme = request.url.split(':').next().unwrap_or_default();
        if scheme.trim().eq_ignore_ascii_case("ftp") {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "无法下载：FTP 不能经过代理，而设置不允许直连",
            ));
        }
        Ok(())
    }

    /// Waits for a proxy that is not running. Without this the engines would try the link
    /// again and again, for up to a minute, before they say what is wrong.
    async fn ready(&self) -> Result<()> {
        let Some(proxy) = &self.proxy else {
            return Ok(());
        };
        let start = Instant::now();
        loop {
            let look = Arc::clone(proxy);
            let up = tokio::task::spawn_blocking(move || look.is_up()).await;
            if up.unwrap_or(true) {
                return Ok(());
            }
            if start.elapsed() >= self.patience {
                return Err(proxy_down(ErrorKind::Network));
            }
            tokio::time::sleep(LOOK_AGAIN).await;
        }
    }

    /// Says so when the proxy is the reason.
    fn explain(&self, e: Error) -> Error {
        let down = e.retryable() && self.proxy.as_ref().is_some_and(|p| !p.is_up());
        if down { proxy_down(e.kind) } else { e }
    }
}

impl Engine for OnlyProxied {
    fn kind(&self) -> TaskKind {
        self.inner.kind()
    }
    fn probe<'a>(&'a self, request: &'a RequestSpec) -> BoxFuture<'a, Result<ProbeInfo>> {
        Box::pin(async move {
            Self::allowed(request)?;
            self.ready().await?;
            let out = self.inner.probe(request).await;
            out.map_err(|e| self.explain(e))
        })
    }
    fn preflight_relink<'a>(
        &'a self,
        request: &'a RequestSpec,
        variant: Option<&'a str>,
        checkpoint: &'a serde_json::Value,
        cancel: &'a CancellationToken,
    ) -> BoxFuture<'a, Result<serde_json::Value>> {
        Box::pin(async move {
            Self::allowed(request)?;
            // Somebody waits for this answer, so it does not try again and again.
            if self.proxy.as_ref().is_some_and(|p| !p.is_up()) {
                return Err(proxy_down(ErrorKind::Network));
            }
            let inner = &self.inner;
            let out = inner.preflight_relink(request, variant, checkpoint, cancel);
            out.await.map_err(|e| self.explain(e))
        })
    }
    fn run(&self, job: Job, ctx: JobContext) -> BoxFuture<'_, Result<Outcome>> {
        Box::pin(async move {
            Self::allowed(&job.request)?;
            tokio::select! {
                ready = self.ready() => ready?,
                _ = ctx.cancel.cancelled() => {
                    return Err(Error::new(ErrorKind::Cancelled, "已取消"));
                }
            }
            let out = self.inner.run(job, ctx).await;
            out.map_err(|e| self.explain(e))
        })
    }
}
