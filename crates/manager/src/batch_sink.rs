//! Real hookup of the 09 `BatchSink` seam to the 04 duplicate decision and the
//! 08 queue priority. Synchronous trait over the async manager: call
//! `Batch::submit` from a blocking thread (`spawn_blocking`), never from the
//! runtime's worker threads.

use std::path::Path;

use sluice_core::RequestSpec;
use sluice_core::protocol::Capture;
use tokio::runtime::Handle;
use url::Url;

use crate::Manager;
use crate::batch::{BatchSink, Claim, Decision, Key, Lookup, Priority};
use crate::identity::{CaptureIntent, CaptureRequest, DuplicateOutcome};

pub struct ManagerSink {
    manager: Manager,
    handle: Handle,
}

impl ManagerSink {
    pub fn new(manager: Manager, handle: Handle) -> Self {
        Self { manager, handle }
    }
    /// Allocates and registers a new batch in the durable ledger.
    /// Use this entry point for a fresh submission after an upgrade.
    pub fn new_batch(&mut self) -> sluice_core::Result<crate::batch::Batch> {
        self.handle.block_on(
            self.manager
                .with_persistence(crate::actor::Actor::fresh_batch),
        )?
    }
}

impl BatchSink for ManagerSink {
    fn lookup(&mut self, key: Key) -> Lookup {
        self.handle
            .block_on(
                self.manager
                    .with_persistence(move |actor| actor.batch_lookup(key)),
            )
            .unwrap_or(Lookup::Unavailable)
    }

    fn duplicate(&mut self, key: Key, source: &Url) -> Decision {
        let request = CaptureRequest {
            capture: Capture {
                request: RequestSpec::new(source.as_str()),
                kind: None,
                file_name: None,
                size: None,
                page_title: None,
                site: None,
                site_mode: None,
                quiet: false,
                relink: None,
                correlation: None,
                save_anyway: false,
                variant: None,
                track: None,
                explicit: true,
            },
            correlation: None,
            intent: CaptureIntent::Normal,
            probe: None,
            variant: None,
            track: None,
            playlist_digest: None,
        };
        let decision = match self.handle.block_on(self.manager.check_duplicate(request)) {
            Ok(decision) => decision,
            Err(_) => return Decision::Failed,
        };
        let id = decision.candidate_id.map(|id| id.0);
        let result = match (decision.outcome, id) {
            // Strong match to a task that exists: bring the user to it, never a second copy.
            (
                DuplicateOutcome::ReusedActive
                | DuplicateOutcome::ReusedShortCache
                | DuplicateOutcome::ReplayCorrelation
                | DuplicateOutcome::PausedOrFailedMatch
                | DuplicateOutcome::CompletedExists,
                Some(id),
            ) => Decision::Reuse(id),
            (DuplicateOutcome::Declined, _) => Decision::Skip,
            // Weak matches only warn; they never swallow a row.
            _ => return Decision::New,
        };
        self.handle
            .block_on(
                self.manager
                    .with_persistence(move |actor| actor.batch_duplicate_receipt(key, result)),
            )
            .unwrap_or(Decision::Failed)
    }

    fn claim_and_enqueue(
        &mut self,
        key: Key,
        source: &Url,
        dir: &Path,
        name: &str,
        priority: Priority,
    ) -> Claim {
        let request = RequestSpec::new(source.as_str());
        let dir = dir.to_owned();
        let name = name.to_owned();
        self.handle
            .block_on(self.manager.with_persistence(move |actor| {
                actor.enqueue_batch(key, request, dir, name, priority)
            }))
            .unwrap_or(Claim::Uncertain)
    }
}
