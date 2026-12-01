use std::collections::{HashMap, HashSet};
use std::sync::RwLock;

use proptest::prelude::*;
use vrcr_shared::first_party::FirstPartyPolicy;
use vrcr_watchdog::emitted::EmittedUrls;
use vrcr_watchdog::monitoring::vrclog::{MonitorDependencies, VrcLogMonitor};
use vrcr_watchdog::og_hint::UNITY_ROUTE_TTL;
use vrcr_watchdog::stats::Stats;

use super::quality_cases::{Followed, OTHER_URL, ask_line, earlier_play, sent};
use super::*;

const YOUTUBE: &str = "https://www.youtube.com/watch?v=abcdefghijk";
const LINKS: [&str; 3] = [URL, OTHER_URL, YOUTUBE];
const HEIGHTS: [Option<i32>; 7] = [
    None,
    Some(144),
    Some(360),
    Some(720),
    Some(1080),
    Some(1440),
    Some(2160),
];

pub(super) fn player_error(url: &str) -> String {
    format!("2026.11.24 19:04:06 Warning    -  [ACO_Bgm] error PlayerError {url}\n")
}

pub(super) fn avpro_opening(url: &str) -> String {
    format!(
        "2026.11.24 19:04:00 Debug      -  [AVProVideo] Opening {url} (offset 0) with API MediaFoundation\n"
    )
}

pub(super) struct Rig {
    pub(super) clock: ManualClock,
    pub(super) hint: Arc<OgFallbackHint>,
    pub(super) mesh: Arc<FakeMesh>,
    pub(super) ipc: Arc<Ipc<FakeMesh>>,
    pub(super) capture: crate::common::mesh::Capture,
    monitor: VrcLogMonitor,
    _dir: TempDir,
}

impl Rig {
    pub(super) fn new() -> Rig {
        Rig::build(false)
    }

    pub(super) fn with_emitted() -> Rig {
        Rig::build(true)
    }

    fn build(remember_emitted: bool) -> Rig {
        let clock = ManualClock::at(SystemTime::now());
        let hint = Arc::new(OgFallbackHint::new(clock.now()));
        let stats = Arc::new(Stats::new(SystemTime::now()));
        let capture = crate::common::mesh::Capture::default();
        let mesh = FakeMesh::always(resolved_step());
        let emitted = remember_emitted.then(|| Arc::new(EmittedUrls::new(clock.now())));
        let mut builder = Ipc::builder(Arc::clone(&mesh), capture.console(), Log::disabled())
            .og_hint(Arc::clone(&hint))
            .stats(Arc::clone(&stats));
        if let Some(emitted) = &emitted {
            builder = builder.emitted(Arc::clone(emitted));
        }
        let ipc = builder.build();
        let dir = TempDir::new().expect("VRChat log directory");
        let mut dependencies = MonitorDependencies::new(
            Arc::<FakeMesh>::clone(&mesh),
            Arc::new(RwLock::new(FirstPartyPolicy::default())),
            capture.console(),
            Log::disabled(),
        );
        dependencies.og_hint = Some(Arc::clone(&hint));
        dependencies.stats = Some(stats);
        dependencies.emitted = emitted;
        let monitor = VrcLogMonitor::new(dependencies, dir.path().join("VRChat"));
        Rig {
            clock,
            hint,
            mesh,
            ipc,
            capture,
            monitor,
            _dir: dir,
        }
    }

    pub(super) fn vrchat_log(&mut self, text: &str) {
        self.monitor.process_text(text, SystemTime::now());
    }
}

#[tokio::test]
async fn only_a_unity_player_error_in_the_vrchat_log_switches_that_link_to_unity() {
    let mut rig = Rig::new();
    for (id, url) in [("first", URL), ("other", OTHER_URL), ("tube", YOUTUBE)] {
        ask(&rig.ipc, &ask_line(id, url, "avpro", Some(1080))).await;
    }
    rig.vrchat_log(&avpro_opening(YOUTUBE));
    rig.vrchat_log(&player_error(URL));
    assert!(rig.hint.prefers_unity(URL));
    assert!(!rig.hint.prefers_unity(OTHER_URL));
    assert!(!rig.hint.prefers_unity(YOUTUBE));

    ask(&rig.ipc, &ask_line("rejected", URL, "avpro", Some(1080))).await;
    ask(
        &rig.ipc,
        &ask_line("other-2", OTHER_URL, "avpro", Some(1080)),
    )
    .await;
    ask(&rig.ipc, &ask_line("tube-2", YOUTUBE, "avpro", Some(720))).await;
    ask(&rig.ipc, &ask_line("unity", URL, "unity", Some(480))).await;
    assert_eq!(
        sent(&rig.mesh)[3..],
        [
            (Some(Player::Unity), Some(1080)),
            (Some(Player::AvPro), Some(1080)),
            (Some(Player::AvPro), Some(720)),
            (Some(Player::Unity), Some(480))
        ]
    );
    let logs = rig.capture.logs();
    assert_eq!(
        logs.matches("reason=player_rejected_hls").count(),
        1,
        "{logs}"
    );
    assert!(logs.contains("Unity 1080p"), "{logs}");

    rig.clock.advance(UNITY_ROUTE_TTL - Duration::from_secs(1));
    assert!(rig.hint.prefers_unity(URL));
    rig.clock.advance(Duration::from_secs(2));
    assert!(!rig.hint.prefers_unity(URL));
    ask(&rig.ipc, &ask_line("lease-over", URL, "avpro", Some(1080))).await;
    assert_eq!(sent(&rig.mesh)[7..], [(Some(Player::AvPro), Some(1080))]);
}

#[derive(Clone, Debug)]
enum Event {
    Ask {
        link: usize,
        unity: bool,
        height: Option<i32>,
    },
    EarlierPlay {
        link: usize,
        ago: u64,
        followed: Followed,
    },
    Rejection {
        link: usize,
    },
}

fn event() -> impl Strategy<Value = Event> {
    let link = 0..LINKS.len();
    prop_oneof![
        4 => (link.clone(), any::<bool>(), 0..HEIGHTS.len()).prop_map(|(link, unity, height)| {
            Event::Ask { link, unity, height: HEIGHTS[height] }
        }),
        3 => (link.clone(), 0..120u64, 0..3usize).prop_map(|(link, ago, followed)| {
            let followed = [Followed::Nothing, Followed::MediaPlaylist, Followed::Segment][followed];
            Event::EarlierPlay { link, ago, followed }
        }),
        1 => link.prop_map(|link| Event::Rejection { link }),
    ]
}

fn effective_height(unity: bool, asked: Option<i32>) -> Option<i32> {
    let cap = vrcr_shared::wire::DEFAULT_MAX_HEIGHT;
    match asked {
        _ if unity => asked,
        Some(height) if height > 0 => Some(height.min(cap)),
        _ => Some(cap),
    }
}

struct Expected {
    unity: bool,
    asked: Option<i32>,
    after_rejection: bool,
}

fn replay(events: &[Event]) -> (Vec<ResolveRequest>, HashMap<String, Expected>) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("test runtime starts");
    runtime.block_on(async {
        let hint = Arc::new(OgFallbackHint::default());
        let mesh = FakeMesh::always(resolved_step());
        let ipc = Ipc::builder(Arc::clone(&mesh), Console::sink(), Log::disabled())
            .og_hint(Arc::clone(&hint))
            .build();
        let mut rejected = HashSet::new();
        let mut expected = HashMap::new();
        for (index, event) in events.iter().enumerate() {
            match *event {
                Event::Ask {
                    link,
                    unity,
                    height,
                } => {
                    let id = format!("ask-{index}");
                    let player = if unity { "unity" } else { "avpro" };
                    ask(&ipc, &ask_line(&id, LINKS[link], player, height)).await;
                    expected.insert(
                        id,
                        Expected {
                            unity,
                            asked: height,
                            after_rejection: rejected.contains(&link),
                        },
                    );
                }
                Event::EarlierPlay {
                    link,
                    ago,
                    followed,
                } => earlier_play(
                    &ipc,
                    &format!("play-{index}"),
                    LINKS[link],
                    Duration::from_secs(ago),
                    followed,
                ),
                Event::Rejection { link } => {
                    hint.record_non_avpro_rejection(LINKS[link]);
                    rejected.insert(link);
                }
            }
        }
        (mesh.resolves(), expected)
    })
}

proptest! {
    #[test]
    fn the_client_sends_the_player_and_height_vrchat_asked_for_unless_that_link_was_rejected(
        events in proptest::collection::vec(event(), 1..16)
    ) {
        let (requests, expected) = replay(&events);
        let mut seen = HashSet::new();
        for request in &requests {
            let wanted = expected.get(&request.id).ok_or_else(|| {
                TestCaseError::fail(format!("unexpected request {}", request.id))
            })?;
            prop_assert!(seen.insert(request.id.clone()), "{} sent twice", request.id);
            let unity = wanted.unity || wanted.after_rejection;
            let player = if unity { Player::Unity } else { Player::AvPro };
            prop_assert_eq!(request.player, Some(player), "{}", request.id);
            prop_assert_eq!(
                request.max_height,
                effective_height(wanted.unity, wanted.asked),
                "{}",
                request.id
            );
        }
        for (id, wanted) in &expected {
            prop_assert!(wanted.after_rejection || seen.contains(id), "{} never reached the server", id);
        }
    }
}
