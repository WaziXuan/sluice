//! Builds the engine set from settings. The engines have the same proxy settings; the
//! HTTP engine follows redirects itself, so it has a client of its own.

use std::sync::Arc;

use sluice_core::{
    BoxFuture, Engine, Error, ErrorKind, Job, JobContext, Outcome, ProbeInfo, ProxySetting,
    RequestSpec, Result, Settings, TaskKind,
};
use sluice_hls::{Ffmpeg, HlsEngine, SoundEngine};
use sluice_http::{HttpEngine, LocalProxy};
use sluice_manager::EngineFactory;
use tokio_util::sync::CancellationToken;

/// How ffmpeg is found does not depend on settings.
pub fn engine_factory(ffmpeg: impl Into<Ffmpeg>) -> EngineFactory {
    let ffmpeg = ffmpeg.into();
    Box::new(move |settings: &Settings| -> Result<Vec<Arc<dyn Engine>>> {
        let (proxy, fallback) = (&settings.proxy, settings.proxy_fallback);
        let files = sluice_http::build_file_client(proxy, fallback)?;
        let http: Arc<dyn Engine> = Arc::new(HttpEngine::new(files));
        let client = sluice_http::build_client(proxy, fallback)?;
        let hls: Arc<dyn Engine> = Arc::new(HlsEngine::new(client, ffmpeg.clone()));
        let [http, hls] = match &settings.proxy {
            ProxySetting::Manual { url } if !settings.proxy_fallback => [http, hls].map(|inner| {
                let proxy = LocalProxy::new(url);
                Arc::new(OnlyProxied { inner, proxy }) as Arc<dyn Engine>
            }),
            _ => [http, hls],
        };
        // Outside of the check above, which so sees every link.
        let http = Arc::new(SoundEngine::new(http, ffmpeg.clone()));
        Ok(vec![http, hls])
    })
}

/// An engine while nothing may go around the proxy.
struct OnlyProxied {
    inner: Arc<dyn Engine>,
    /// Known when it is on this computer.
    proxy: Option<LocalProxy>,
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
            let out = self.inner.run(job, ctx).await;
            out.map_err(|e| self.explain(e))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn factory_makes_both_engines_for_every_proxy() {
        for proxy in [
            ProxySetting::None,
            ProxySetting::System,
            ProxySetting::Manual {
                url: "http://127.0.0.1:7890".into(),
            },
        ] {
            let settings = Settings {
                proxy,
                ..Settings::default()
            };
            let engines = engine_factory(None)(&settings).expect("build");
            let kinds: Vec<TaskKind> = engines.iter().map(|e| e.kind()).collect();
            assert_eq!(kinds, vec![TaskKind::Http, TaskKind::Hls]);
        }
    }

    #[test]
    fn bad_proxy_is_reported_not_panicked() {
        let settings = Settings {
            proxy: ProxySetting::Manual {
                url: "not a proxy".into(),
            },
            ..Settings::default()
        };
        let err = engine_factory(None)(&settings).err().expect("error");
        assert!(!err.message.contains("not a proxy"), "{}", err.message);
    }

    #[tokio::test]
    async fn without_the_fallback_nothing_goes_around_the_proxy() {
        let server = sluice_testserver::TestServer::start().await;
        server.set("/file", sluice_testserver::Route::default());
        let request = RequestSpec::new(server.url("/file"));
        // A port nobody listens on.
        let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", closed.local_addr().unwrap());
        drop(closed);
        let mut settings = Settings {
            proxy: ProxySetting::Manual { url },
            ..Settings::default()
        };
        let factory = engine_factory(None);

        let before = factory(&settings).unwrap();
        assert!(before[0].probe(&request).await.is_ok());
        let asked = server.seen().len();

        settings.proxy_fallback = false;
        let strict = factory(&settings).unwrap();
        // Each keeps trying for a while.
        let (file, list) = tokio::join!(strict[0].probe(&request), strict[1].probe(&request));
        assert!(list.is_err());
        assert_eq!(server.seen().len(), asked, "the server was asked directly");
        let e = file.unwrap_err();
        assert!(e.message.contains("代理"), "{}", e.message);

        // A new link is explained like any other, not answered with "cannot change it".
        let (state, cancel) = (serde_json::json!({}), CancellationToken::new());
        let engine = &strict[1];
        let e = engine.preflight_relink(&request, None, &state, &cancel);
        let e = e.await.unwrap_err();
        assert!(e.message.contains("代理"), "{}", e.message);

        // The link of the sound is held to it too.
        let mut pair = request.clone();
        let sound = RequestSpec::new("ftp://127.0.0.1/sound");
        pair.sound = Some(sluice_core::Sound::From(Box::new(sound)));
        assert!(strict[0].probe(&pair).await.is_err());
        assert_eq!(server.seen().len(), asked, "the server was asked directly");
        let ftp = RequestSpec::new("FTP://127.0.0.1:9/x");
        let e = strict[0].probe(&ftp).await.unwrap_err();
        assert_eq!(e.kind, ErrorKind::InvalidInput);
    }
}
