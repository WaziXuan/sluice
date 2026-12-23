//! Tasks that take their sound from a second link, or keep only the sound.

mod common;

use common::Harness;
use sluice_core::protocol::{Command, Reply};
use sluice_core::{NewTask, RequestSpec, Settings, Sound, TaskState};

const VIDEO: &str = "http://127.0.0.1/clip.mp4";

fn task(sound: Option<Sound>) -> NewTask {
    let mut task = NewTask::new(RequestSpec::new(VIDEO));
    task.request.sound = sound;
    task
}

fn from(url: &str) -> Option<Sound> {
    Some(Sound::From(Box::new(RequestSpec::new(url))))
}

#[tokio::test(start_paused = true)]
async fn the_engine_gets_the_second_link_with_the_same_browser_name() {
    let h = Harness::new(Settings {
        user_agent: "Test/1".into(),
        ..Settings::default()
    })
    .await;
    let id = h.add_with(task(from("http://127.0.0.1/a.m4a"))).await;
    h.wait_state(id, |s| *s == TaskState::Done).await;
    let job = h.http().jobs().remove(0);
    let agent = ("User-Agent".to_string(), "Test/1".to_string());
    assert!(job.request.headers.contains(&agent));
    let sound = job.request.sound_link().expect("second link");
    assert_eq!(sound.url, "http://127.0.0.1/a.m4a");
    assert!(sound.headers.contains(&agent));
}

#[tokio::test(start_paused = true)]
async fn only_sound_gets_a_name_for_sound() {
    let h = Harness::new(Settings::default()).await;
    let id = h.add_with(task(Some(Sound::Only))).await;
    h.wait_state(id, |s| *s == TaskState::Done).await;
    let name = h.get(id).await.unwrap().file_name;
    assert!(name.ends_with(".m4a"), "{name}");
}

#[tokio::test(start_paused = true)]
async fn an_unusable_second_link_is_refused_before_anything_starts() {
    let h = Harness::new(Settings::default()).await;
    let mut nested = RequestSpec::new("http://127.0.0.1/a");
    nested.sound = Some(Sound::Only);
    for sound in [
        from("file:///c:/a"),
        from("https://"),
        Some(Sound::From(Box::new(nested))),
    ] {
        let reply = h.cmd(Command::Add { task: task(sound) }).await;
        assert!(matches!(reply, Reply::Error { .. }), "{reply:?}");
    }
    assert!(h.http().jobs().is_empty());
}

#[tokio::test(start_paused = true)]
async fn one_new_link_cannot_replace_two() {
    let h = Harness::new(Settings::default()).await;
    let mut pair = task(from("http://127.0.0.1/a.m4a"));
    pair.paused = true;
    let id = h.add_with(pair).await;
    let request = RequestSpec::new("http://127.0.0.1/new.mp4");
    let reply = h.cmd(Command::Relink { id, request }).await;
    let Reply::Error { error } = reply else {
        panic!("{reply:?}");
    };
    assert!(error.message.contains("两个链接"), "{}", error.message);
}
