use super::*;

const AVPRO_720: &str = "(mp4/best)[height<=?720][height>=?64][width>=?64]";
const PRIVATE_LINK: &str = "https://example.com/watch?v=abc&token=private-value";

fn start_line(log: &str) -> String {
    log.lines()
        .find(|line| line.contains("] START "))
        .unwrap_or_default()
        .to_owned()
}

async fn run_with(arguments: &[&str]) -> (Rig, String) {
    let rig = Rig::new();
    let _server = StubPipe::start(
        &rig.pipe_name,
        Some(&resolved_line(RESOLVED)),
        Duration::ZERO,
    );
    assert_eq!(rig.shim().run(&strings(arguments)).await, 0);
    let start = start_line(&rig.log());
    (rig, start)
}

#[tokio::test]
async fn the_start_line_records_the_format_vrchat_asked_for() {
    let (rig, start) = run_with(&["--no-check-certificate", "-f", AVPRO_720, PRIVATE_LINK]).await;
    assert!(
        start.contains(&format!("format=\"{AVPRO_720}\"")),
        "{start}"
    );
    assert!(start.contains("argc=4"), "{start}");
    assert!(start.contains("url-host=example.com"), "{start}");
    assert!(start.contains("player=avpro"), "{start}");
    assert!(!start.contains("private-value"), "{start}");
    assert_eq!(rig.stdout.text(), format!("{RESOLVED}\n"));
}

#[tokio::test]
async fn the_start_line_says_when_vrchat_sent_no_format() {
    let (_rig, start) = run_with(&["--get-url", URL]).await;
    assert!(start.contains("format=<none>"), "{start}");
}

#[tokio::test]
async fn a_format_that_carries_a_link_is_not_written_to_the_log() {
    let with_link = format!("best[url={PRIVATE_LINK}]");
    for format in [with_link.as_str(), "best[Token=private-value]"] {
        let (_rig, start) = run_with(&["-f", format, URL]).await;
        assert!(start.contains("format=<withheld>"), "{start}");
        assert!(!start.contains("private-value"), "{start}");
    }
}

#[tokio::test]
async fn a_long_format_is_cut_short_in_the_log() {
    let format = format!("best{}", "[height<=?1080]".repeat(40));
    let (_rig, start) = run_with(&["-f", &format, URL]).await;
    let logged = start
        .split_once("format=\"")
        .map(|(_, rest)| rest.trim_end_matches('"'))
        .unwrap_or_default();
    assert!(logged.ends_with("..."), "{start}");
    assert!(logged.chars().count() <= 259, "{start}");
}
