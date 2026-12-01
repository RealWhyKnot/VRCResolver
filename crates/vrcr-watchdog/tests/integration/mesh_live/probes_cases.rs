use super::*;

#[tokio::test]
async fn resolve_on_a_silent_connection_reconnects_and_resends() {
    let server = Server::start(Options::new(policy(|attempt| {
        if attempt == 1 {
            Mode::Blackhole
        } else {
            Mode::Accept
        }
    })))
    .await;
    let rig = probing(
        &server,
        Duration::from_millis(300),
        Duration::from_millis(300),
    );
    rig.client.start();

    let started = std::time::Instant::now();
    let result = resolve(&rig.client, "r1", Duration::from_secs(10)).await;

    assert_eq!(result.action, action::RESOLVED);
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "took {:?}",
        started.elapsed()
    );
    assert_eq!(server.connections(), 2);
    let resolves = server.resolves();
    assert!(resolves.contains(&(1, "r1".to_owned())));
    assert!(resolves.contains(&(2, "r1".to_owned())));
    rig.client.stop().await;
}

#[tokio::test]
async fn dropping_a_silent_connection_prints_one_console_warning() {
    let server = Server::start(Options::new(policy(|attempt| {
        if attempt == 1 {
            Mode::Blackhole
        } else {
            Mode::Accept
        }
    })))
    .await;
    let rig = probing(
        &server,
        Duration::from_millis(300),
        Duration::from_millis(300),
    );
    rig.client.start();

    let result = resolve(&rig.client, "r1", Duration::from_secs(10)).await;

    assert_eq!(result.action, action::RESOLVED);
    let output = rig.output.logs();
    assert_eq!(
        output.matches("disconnected (error)").count(),
        1,
        "{output}"
    );
    assert!(!output.contains("no answer to a ping"), "{output}");
    assert!(
        rig.log()
            .contains("no answer to a ping within 0.3s while a resolve waited")
    );
    rig.client.stop().await;
}

#[tokio::test]
async fn slow_but_alive_server_keeps_its_connection() {
    let server = Server::start(Options::new(policy(|_| Mode::Accept)).on_resolve(handler(
        |connection: Connection, id: String| async move {
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(1_500)).await;
                connection.resolved(&id);
            });
        },
    )))
    .await;
    let rig = probing(
        &server,
        Duration::from_millis(300),
        Duration::from_millis(800),
    );
    rig.client.start();

    let result = resolve(&rig.client, "r1", Duration::from_secs(10)).await;

    assert_eq!(result.action, action::RESOLVED);
    assert_eq!(server.connections(), 1);
    assert!(server.record(|record| !record.pings.is_empty()));
    rig.client.stop().await;
}

#[tokio::test]
async fn two_resolves_on_a_silent_link_are_each_resent_once() {
    let server = Server::start(Options::new(policy(|attempt| {
        if attempt == 1 {
            Mode::Blackhole
        } else {
            Mode::Accept
        }
    })))
    .await;
    let rig = probing(
        &server,
        Duration::from_millis(300),
        Duration::from_millis(300),
    );
    rig.client.start();

    let (first, second) = tokio::join!(
        resolve(&rig.client, "first", Duration::from_secs(10)),
        resolve(&rig.client, "second", Duration::from_secs(10))
    );

    assert_eq!(first.action, action::RESOLVED);
    assert_eq!(second.action, action::RESOLVED);
    let resolves = server.resolves();
    let count = |connection: u32, id: &str| {
        resolves
            .iter()
            .filter(|result| result.0 == connection && result.1 == id)
            .count()
    };
    assert_eq!(count(1, "first"), 1);
    assert_eq!(count(1, "second"), 1);
    assert_eq!(count(2, "first"), 1);
    assert_eq!(count(2, "second"), 1);
    assert_eq!(
        server.record(|record| record
            .pings
            .iter()
            .filter(|connection| **connection == 1)
            .count()),
        1
    );
    rig.client.stop().await;
}

#[tokio::test]
async fn hung_upgrade_is_reported_with_its_phase_and_the_next_probe_starts_fresh() {
    let server = Server::start(Options::new(policy(|attempt| {
        if attempt == 1 {
            Mode::Hang
        } else {
            Mode::Accept
        }
    })))
    .await;
    let rig = client_for(&server, |config| {
        config.connect_deadline = Duration::from_millis(500)
    });
    rig.client.start();

    wait_until(
        || rig.client.is_connected(),
        10_000,
        "mesh connection after a hung first connect",
    )
    .await;

    let output = rig.output.logs();
    assert!(
        output.contains("connect to vrcresolver.com timed out after"),
        "{output}"
    );
    assert!(output.contains("during upgrade"), "{output}");
    assert!(!output.contains("/mesh"), "{output}");
    assert_eq!(server.attempts(), 2);
    let probe = rig.client.last_connect_probe();
    assert_eq!(probe.phase, Phase::Upgrade);
    assert!(probe.tcp_ms.is_some());
    rig.client.stop().await;
}
