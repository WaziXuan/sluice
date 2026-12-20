//! HLS (m3u8) engine: playlists, quality choice, piece download, joining, MP4 remux.

mod crypto;
mod fetch;
mod join;
mod playlist;
mod probe;
mod run;

use std::path::PathBuf;

use sluice_core::{
    BoxFuture, Engine, Job, JobContext, Outcome, ProbeInfo, RequestSpec, Result, TaskKind,
};

pub struct HlsEngine {
    client: reqwest::Client,
    ffmpeg: Option<PathBuf>,
}

impl HlsEngine {
    /// `ffmpeg`: used only to remux (`-c copy`); without it the result stays .ts.
    pub fn new(client: reqwest::Client, ffmpeg: Option<PathBuf>) -> Self {
        Self { client, ffmpeg }
    }
}

impl Engine for HlsEngine {
    fn kind(&self) -> TaskKind {
        TaskKind::Hls
    }
    fn probe<'a>(&'a self, request: &'a RequestSpec) -> BoxFuture<'a, Result<ProbeInfo>> {
        Box::pin(async move { probe::probe(&self.client, request).await })
    }
    fn run(&self, job: Job, ctx: JobContext) -> BoxFuture<'_, Result<Outcome>> {
        Box::pin(async move { run::run(&self.client, self.ffmpeg.as_deref(), job, ctx).await })
    }
}
