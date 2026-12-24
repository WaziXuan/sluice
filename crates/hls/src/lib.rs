//! HLS (m3u8) engine: playlists, quality choice, piece download, joining, MP4 remux.

mod audio_format;
mod crypto;
mod fetch;
mod inspect;
mod join;
mod local;
mod playlist;
mod probe;
mod run;
mod sound;
mod tracks;

pub use run::verify_relink_identity;
pub use sound::SoundEngine;

use std::path::PathBuf;
use std::sync::Arc;

use sluice_core::{
    BoxFuture, Engine, Job, JobContext, Outcome, ProbeInfo, RequestSpec, Result, TaskKind,
};

/// Where ffmpeg is. It is looked for whenever it is needed, because the user may install
/// it after being told that it is missing.
#[derive(Clone)]
pub struct Ffmpeg(Arc<dyn Fn() -> Option<PathBuf> + Send + Sync>);

impl Ffmpeg {
    pub fn found_by(find: impl Fn() -> Option<PathBuf> + Send + Sync + 'static) -> Self {
        Self(Arc::new(find))
    }

    pub(crate) fn find(&self) -> Option<PathBuf> {
        (self.0)()
    }
}

impl From<Option<PathBuf>> for Ffmpeg {
    fn from(path: Option<PathBuf>) -> Self {
        Self::found_by(move || path.clone())
    }
}

pub struct HlsEngine {
    client: reqwest::Client,
    ffmpeg: Ffmpeg,
}

impl HlsEngine {
    /// `ffmpeg`: used only to remux (`-c copy`); without it the result stays .ts.
    pub fn new(client: reqwest::Client, ffmpeg: impl Into<Ffmpeg>) -> Self {
        let ffmpeg = ffmpeg.into();
        Self { client, ffmpeg }
    }

    /// Verify the existing checkpoint against the selected playlists before
    /// accepting a replacement link. This fetches playlists without writing files.
    pub async fn check_relink(
        &self,
        request: &RequestSpec,
        variant: Option<&str>,
        checkpoint: &serde_json::Value,
        cancel: &tokio_util::sync::CancellationToken,
    ) -> Result<()> {
        self.preflight_relink(request, variant, checkpoint, cancel)
            .await
            .map(|_| ())
    }
}

impl Engine for HlsEngine {
    fn kind(&self) -> TaskKind {
        TaskKind::Hls
    }
    fn probe<'a>(&'a self, request: &'a RequestSpec) -> BoxFuture<'a, Result<ProbeInfo>> {
        Box::pin(async move {
            sound::no_second_link(request)?;
            probe::probe(&self.client, request).await
        })
    }
    fn preflight_relink<'a>(
        &'a self,
        request: &'a RequestSpec,
        variant: Option<&'a str>,
        checkpoint: &'a serde_json::Value,
        cancel: &'a tokio_util::sync::CancellationToken,
    ) -> BoxFuture<'a, Result<serde_json::Value>> {
        Box::pin(run::check_relink(
            &self.client,
            request,
            variant,
            checkpoint,
            cancel,
        ))
    }

    fn run(&self, job: Job, ctx: JobContext) -> BoxFuture<'_, Result<Outcome>> {
        Box::pin(async move {
            sound::no_second_link(&job.request)?;
            run::run(&self.client, self.ffmpeg.find().as_deref(), job, ctx).await
        })
    }
}
