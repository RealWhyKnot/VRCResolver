use vrcr_shared::profile;
use vrcr_shared::wire::DEFAULT_MAX_HEIGHT;
use vrcr_watchdog::og_hint::UNITY_ROUTE_TTL;

use super::quality_cases::{OTHER_URL, sent};
use super::quality_route_cases::{Rig, avpro_opening, player_error};
use super::*;

const AVPRO_720: &str = "(mp4/best)[height<=?720][height>=?64][width>=?64]";
const AVPRO_1080: &str = "(mp4/best)[height<=?1080][height>=?64][width>=?64]";
const AVPRO_2160: &str = "(mp4/best)[height<=?2160][height>=?64][width>=?64]";
const UNITY_720: &str = "(mp4/best)[height<=?720][height>=?64][width>=?64][protocol^=http]";
const ENTERING_ROOM: &str =
    "2026.11.24 19:10:00 Debug      -  [Behaviour] Entering Room: Second World\n";
const LEFT_ROOM: &str = "2026.11.24 19:09:59 Debug      -  [Behaviour] OnLeftRoom\n";

fn vrchat_ask(id: &str, url: &str, format: &str) -> String {
    let player = profile::infer_player(Some(format));
    serde_json::json!({
        "action": "resolve",
        "id": id,
        "url": url,
        "player": player.as_str(),
        "maxHeight": profile::height_cap(Some(format)),
        "vrchat_format_arg": format,
    })
    .to_string()
}

async fn reject_as_unity(rig: &mut Rig, url: &str, format: &str) {
    ask(&rig.ipc, &vrchat_ask("rejected", url, format)).await;
    rig.vrchat_log(&player_error(url));
}

#[tokio::test]
async fn a_unity_rejection_in_one_world_does_not_follow_into_the_next() {
    for room_change in [ENTERING_ROOM, LEFT_ROOM] {
        let mut rig = Rig::new();
        reject_as_unity(&mut rig, URL, AVPRO_720).await;
        assert!(rig.hint.prefers_unity(URL));
        ask(&rig.ipc, &vrchat_ask("same-world", URL, AVPRO_720)).await;

        rig.vrchat_log(room_change);
        assert!(!rig.hint.prefers_unity(URL), "{room_change}");
        ask(&rig.ipc, &vrchat_ask("next-world", URL, AVPRO_720)).await;
        assert_eq!(
            sent(&rig.mesh)[1..],
            [
                (Some(Player::Unity), Some(720)),
                (Some(Player::AvPro), Some(720))
            ],
            "{room_change}"
        );
    }
}

#[tokio::test]
async fn a_unity_rejection_does_not_move_another_avpro_player_in_the_same_world() {
    let mut rig = Rig::new();
    reject_as_unity(&mut rig, URL, AVPRO_720).await;
    ask(&rig.ipc, &vrchat_ask("other-screen", URL, AVPRO_1080)).await;
    ask(&rig.ipc, &vrchat_ask("other-link", OTHER_URL, AVPRO_720)).await;
    ask(&rig.ipc, &vrchat_ask("same-screen", URL, AVPRO_720)).await;
    assert_eq!(
        sent(&rig.mesh)[1..],
        [
            (Some(Player::AvPro), Some(1080)),
            (Some(Player::AvPro), Some(720)),
            (Some(Player::Unity), Some(720))
        ]
    );
}

#[tokio::test]
async fn an_error_after_a_unity_request_does_not_route_avpro_players() {
    let mut rig = Rig::new();
    rig.mesh
        .script
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .push_back(fallback_step(fallback::ALL_CONFIGS_FAILED));
    reject_as_unity(&mut rig, URL, UNITY_720).await;
    assert!(!rig.hint.prefers_unity(URL));
    ask(&rig.ipc, &vrchat_ask("avpro", URL, AVPRO_720)).await;
    assert_eq!(
        sent(&rig.mesh),
        [
            (Some(Player::Unity), Some(720)),
            (Some(Player::AvPro), Some(720))
        ]
    );
}

#[tokio::test]
async fn unity_deliveries_do_not_extend_the_route() {
    let mut rig = Rig::new();
    reject_as_unity(&mut rig, URL, AVPRO_720).await;
    let step = UNITY_ROUTE_TTL / 3;
    for id in ["reload-1", "reload-2"] {
        rig.clock.advance(step);
        ask(&rig.ipc, &vrchat_ask(id, URL, AVPRO_720)).await;
    }
    rig.clock
        .advance(UNITY_ROUTE_TTL - step * 2 + Duration::from_secs(1));
    assert!(!rig.hint.prefers_unity(URL));
    ask(&rig.ipc, &vrchat_ask("after-ttl", URL, AVPRO_720)).await;
    assert_eq!(
        sent(&rig.mesh)[1..],
        [
            (Some(Player::Unity), Some(720)),
            (Some(Player::Unity), Some(720)),
            (Some(Player::AvPro), Some(720))
        ]
    );
}

#[tokio::test]
async fn a_unity_routed_request_keeps_the_avpro_height_cap() {
    let mut rig = Rig::new();
    reject_as_unity(&mut rig, URL, AVPRO_2160).await;
    ask(&rig.ipc, &vrchat_ask("routed", URL, AVPRO_2160)).await;
    let routed = rig
        .mesh
        .resolves()
        .pop()
        .expect("the routed request reached the server");
    assert_eq!(routed.player, Some(Player::Unity));
    assert_eq!(routed.max_height, Some(DEFAULT_MAX_HEIGHT));
    assert_eq!(
        routed.vrchat_format_arg.as_deref(),
        Some(AVPRO_1080),
        "{routed:?}"
    );
}

#[tokio::test]
async fn a_play_on_another_avpro_screen_keeps_the_rejected_screens_unity_route() {
    let mut rig = Rig::with_emitted();
    reject_as_unity(&mut rig, URL, AVPRO_720).await;
    ask(&rig.ipc, &vrchat_ask("rejected-screen", URL, AVPRO_720)).await;
    ask(&rig.ipc, &vrchat_ask("avpro-screen", URL, AVPRO_1080)).await;
    rig.vrchat_log(&avpro_opening(MESH_MEDIA));
    rig.vrchat_log("fwidth=1920 fheight=1080\n");
    ask(&rig.ipc, &vrchat_ask("rejected-again", URL, AVPRO_720)).await;
    assert_eq!(
        sent(&rig.mesh)[1..],
        [
            (Some(Player::Unity), Some(720)),
            (Some(Player::AvPro), Some(1080)),
            (Some(Player::Unity), Some(720))
        ]
    );
}

#[tokio::test]
async fn a_play_on_the_rejected_screen_itself_clears_its_unity_route() {
    let mut rig = Rig::with_emitted();
    reject_as_unity(&mut rig, URL, AVPRO_720).await;
    ask(&rig.ipc, &vrchat_ask("rejected-screen", URL, AVPRO_720)).await;
    rig.vrchat_log(&avpro_opening(MESH_MEDIA));
    rig.vrchat_log("fwidth=1280 fheight=720\n");
    assert!(!rig.hint.prefers_unity(URL));
    ask(&rig.ipc, &vrchat_ask("plays-on-avpro", URL, AVPRO_720)).await;
    assert_eq!(
        sent(&rig.mesh)[1..],
        [
            (Some(Player::Unity), Some(720)),
            (Some(Player::AvPro), Some(720))
        ]
    );
}

#[tokio::test]
async fn a_rejection_routes_the_screen_whose_delivery_failed_not_the_last_asker() {
    const FIRST_SCREEN_MEDIA: &str = "https://media.example/a-720.mp4";
    const SECOND_SCREEN_MEDIA: &str = "https://media.example/b-1080.mp4";
    let mut rig = Rig::with_emitted();
    for media in [FIRST_SCREEN_MEDIA, SECOND_SCREEN_MEDIA] {
        rig.mesh
            .script
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push_back(Step::Reply {
                action: action::RESOLVED,
                reason: None,
                url: Some(media),
                extra: None,
                retry_after_ms: None,
            });
    }
    ask(&rig.ipc, &vrchat_ask("screen-a", URL, AVPRO_720)).await;
    ask(&rig.ipc, &vrchat_ask("screen-b", URL, AVPRO_1080)).await;
    rig.vrchat_log(&player_error(FIRST_SCREEN_MEDIA));
    assert!(rig.hint.prefers_unity_for(URL, Some(AVPRO_720)));
    assert!(!rig.hint.prefers_unity_for(URL, Some(AVPRO_1080)));
    ask(&rig.ipc, &vrchat_ask("screen-a-again", URL, AVPRO_720)).await;
    ask(&rig.ipc, &vrchat_ask("screen-b-again", URL, AVPRO_1080)).await;
    let resolves = rig.mesh.resolves();
    let routed: Vec<_> = resolves
        .iter()
        .skip(2)
        .map(|request| (request.player, request.vrchat_format_arg.as_deref()))
        .collect();
    assert_eq!(
        routed,
        [
            (Some(Player::Unity), Some(AVPRO_720)),
            (Some(Player::AvPro), Some(AVPRO_1080))
        ]
    );
}
