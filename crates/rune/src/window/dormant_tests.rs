use super::*;
use std::sync::atomic::AtomicUsize;

use crate::tooling::AppSpec;

struct Stub;

impl AnyHost for Stub {
    fn resumed(&mut self, _: &ActiveEventLoop) {}
    fn user_event(&mut self, _: &ActiveEventLoop, _: WakeEvent) {}
    fn owns(&self, _: WindowId) -> bool { false }
    fn window_event(&mut self, _: &ActiveEventLoop, _: WindowId, _: WindowEvent) {}
}

fn spec() -> AppSpec<u32> {
    AppSpec::new("Dormant", (200.0, 100.0), || 0, |_, _| crate::el())
}

/// A stand-in whose host is a stub: with it, how often it woke the loop and built the host.
fn asleep(shared: &Arc<SharedCore>) -> (Dormant, Arc<AtomicUsize>, Arc<AtomicUsize>) {
    let app_woken = WakeGate::new();
    let (wakes, built) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let (sent, made) = (wakes.clone(), built.clone());
    shared.connect(app_woken.waker(move || {
        sent.fetch_add(1, Ordering::Relaxed);
        true
    }));
    let dormant = Dormant {
        key: "main".into(),
        shared: shared.clone(),
        overlay_defaults: OverlayDefaults::of_app(&App::new(spec())),
        app_woken,
        reopenable: true,
        build: Some(Box::new(move || {
            made.fetch_add(1, Ordering::Relaxed);
            Box::new(Stub)
        })),
    };
    (dormant, wakes, built)
}

fn count(of: &AtomicUsize) -> usize { of.load(Ordering::Relaxed) }

#[test]
fn connecting_and_overlays_leave_the_host_unbuilt() {
    let shared = Arc::<SharedCore>::default();
    let (mut dormant, wakes, built) = asleep(&shared);
    assert_eq!(count(&wakes), 1, "connecting wakes the loop once");
    assert!(dormant.leave(false).is_none());

    let (builder, _handle) = crate::overlay::make_pending_overlay(|| (crate::OverlaySpec::new("Pill", (20.0, 10.0), |_: &(), _| crate::el()), ()));
    assert!(shared.push_overlay(builder));
    assert_eq!(count(&wakes), 2, "an overlay wakes the loop, which takes it from the stand-in");
    assert!(dormant.leave(false).is_none());
    assert!(dormant.has_pending_overlays());
    assert_eq!(dormant.take_pending_overlays().len(), 1);
    assert!(!dormant.has_pending_overlays());

    assert_eq!(count(&built), 0);
    assert!(!dormant.finished() && dormant.keeps_loop());
    assert_eq!(dormant.key(), Some("main"));
}

#[test]
fn the_first_request_builds_the_host_once() {
    type Ask = fn(&SharedCore);
    let requests: [(&str, Ask); 5] = [
        ("open", SharedCore::open),
        ("quit", SharedCore::quit),
        ("focus", SharedCore::focus),
        ("update", SharedCore::wake),
        ("wake", SharedCore::wake_app),
    ];
    for (name, ask) in requests {
        let shared = Arc::<SharedCore>::default();
        let (mut dormant, wakes, built) = asleep(&shared);
        assert!(dormant.leave(false).is_none(), "{name}");
        ask(&shared);
        assert_eq!(count(&wakes), 2, "{name}: a request after the look wakes the loop again");
        assert!(dormant.leave(false).is_some(), "{name}");
        assert!(dormant.leave(true).is_none() && dormant.finished(), "{name}: there is one host");
        assert_eq!(count(&built), 1, "{name}");
    }
}

#[test]
fn what_needs_the_host_gets_it_unasked() {
    let shared = Arc::<SharedCore>::default();
    let (mut dormant, _, built) = asleep(&shared);
    let candidate = dormant.reopen_candidate();
    assert!(candidate.reopenable && candidate.main && !candidate.visible, "a reopen can choose it");
    assert!(dormant.leave(true).is_some());
    assert_eq!(count(&built), 1);
}

#[test]
fn an_ended_app_closes_its_queues_and_builds_nothing() {
    let shared = Arc::<SharedCore>::default();
    let (mut dormant, _, built) = asleep(&shared);
    dormant.terminate();
    assert!(dormant.finished() && shared.is_closed() && !shared.is_running());
    assert!(!dormant.reopen_candidate().reopenable);
    shared.open();
    assert!(dormant.leave(true).is_none());
    assert_eq!(count(&built), 0);
}

#[test]
fn only_an_app_that_waits_for_nothing_can_go_without_its_host() {
    let windowless = || App::new(spec()).windowless();
    assert!(windowless().window_can_wait());
    assert!(!App::new(spec()).window_can_wait(), "it opens at launch");
    assert!(!App::new(AppSpec { poll: Some(|_, _, _| false), ..spec() }).windowless().window_can_wait());
    assert!(!App::new(AppSpec { setup: Some(|_, _| {}), ..spec() }).windowless().window_can_wait());
    assert!(!windowless().on_quit(|_, _| {}).window_can_wait());
    assert!(!windowless().on_reopen(|_, _, _| true).window_can_wait());

    let app = windowless();
    assert!(!app.shared.core.asked());
    app.handle().update(|count, _| *count += 1);
    assert!(app.shared.core.asked(), "a request made before the launch counts");
}

/// `init` runs at launch, not when the host is built, and once.
#[test]
fn the_state_is_made_once_and_kept() {
    let ran = Rc::new(std::cell::Cell::new(0));
    let seen = ran.clone();
    let mut app = App::new(spec()).init(move || {
        seen.set(seen.get() + 1);
        41
    });
    app.init_now();
    assert_eq!(ran.get(), 1);
    let (_, state, _, _) = app.into_parts(None);
    assert_eq!((*state, ran.get()), (41, 1));
}

/// A hook added to `App` has to be placed: it keeps the host, or one of these reasons holds.
#[test]
fn every_app_hook_is_accounted_for() {
    const ONLY_WITH_A_WINDOW: &[&str] = &[
        "on_close_request", "on_open_failed", "on_active_trim", "on_window", "on_window_released", "on_ready",
        "on_window_event", "on_window_geometry", "on_edr_headroom", "on_frame_encoded", "on_frame_presented",
        "on_frame_drawn",
    ];
    const GIVEN_TO_THE_LOOP: &[&str] = &["on_display_close", "on_displays"];
    const OTHER_PLATFORMS: &[&str] = &["on_gpu_fallback", "on_remote_notification_token", "on_remote_notification", "on_demand_fonts"];
    let app = include_str!("../app.rs");
    let fields = app.split("pub struct App<S: 'static> {").nth(1).unwrap().split("\n}").next().unwrap();
    let run = include_str!("../app/run.rs");
    let check = run.split("fn window_can_wait(").nth(1).unwrap().split("\n    }").next().unwrap();
    let mut hooks = 0;
    for name in fields.lines().filter_map(|line| line.trim().strip_prefix("pub(crate) ")?.split(':').next()) {
        if !name.starts_with("on_") { continue; }
        hooks += 1;
        let placed = [ONLY_WITH_A_WINDOW, GIVEN_TO_THE_LOOP, OTHER_PLATFORMS].iter().any(|list| list.contains(&name));
        assert!(placed != check.contains(&format!("self.{name}.")), "{name}: in `window_can_wait` or in one list here");
    }
    assert!(hooks > 25, "read {hooks} hooks");
}
