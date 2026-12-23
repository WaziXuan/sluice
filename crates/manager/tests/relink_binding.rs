mod common;

use common::Harness;
use sluice_core::protocol::{Capture, Command, Reply};
use sluice_core::{NewTask, RequestSpec, Settings, TaskState};

#[tokio::test(start_paused = true)]
async fn a_binding_cannot_redirect_its_task_to_an_unrelated_browser_capture() {
    let h = Harness::new(Settings::default()).await;
    let mut original = NewTask::new(RequestSpec::new("http://127.0.0.1/original"));
    original.paused = true;
    original
        .request
        .headers
        .push(("Referer".into(), "http://127.0.0.1/page".into()));
    let id = h.add_with(original).await;
    let Reply::AwaitingLink {
        session: Some(session),
        ..
    } = h.cmd(Command::AwaitLink { id, on: true }).await
    else {
        panic!("expected a binding");
    };
    let capture = Capture {
        request: RequestSpec::new("http://127.0.0.1/unrelated"),
        kind: None,
        file_name: None,
        size: None,
        page_title: None,
        explicit: true,
        site_mode: None,
        quiet: false,
        site: Some("127.0.0.1".into()),
        relink: Some(session),
        correlation: None,
        save_anyway: false,
        variant: None,
        track: None,
    };
    assert_eq!(h.cmd(Command::Capture { capture }).await, Reply::Declined);
    assert_eq!(h.get(id).await.unwrap().state, TaskState::Paused);
}
