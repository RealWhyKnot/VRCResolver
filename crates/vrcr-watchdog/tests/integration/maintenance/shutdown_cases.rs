use super::*;

#[test]
fn second_caller_shares_the_run_and_waits_for_the_restore() {
    let rig = ShutdownRig::new();
    let gate = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
    let wait = std::sync::Arc::clone(&gate);
    let shutdown_coordinator = rig.coordinator(
        move |_| {
            let (flag, condvar) = &*wait;
            let mut open = lock(flag);
            while !*open {
                open = condvar
                    .wait(open)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
            }
            drop(open);
            Ok(true)
        },
        Vec::new,
    );
    runtime().block_on(async {
        let first = shutdown_coordinator.run("ctrl-c", false);
        let second = shutdown_coordinator.run("quit", false);
        let second = tokio::spawn(second);
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert!(!second.is_finished());
        {
            let (flag, condvar) = &*gate;
            *lock(flag) = true;
            condvar.notify_all();
        }
        tokio::time::timeout(GENEROUS, second)
            .await
            .unwrap_or_else(|elapsed| panic!("{elapsed}"))
            .unwrap_or_else(|error| panic!("{error}"));
        tokio::time::timeout(GENEROUS, first)
            .await
            .unwrap_or_else(|elapsed| panic!("{elapsed}"));
    });
    let lines = rig.lines();
    assert!(lines.contains(&"shutdown trigger=ctrl-c".to_owned()));
    assert!(!lines.iter().any(|line| line.contains("quit")));
}

#[test]
fn restore_runs_before_slow_steps() {
    let rig = ShutdownRig::new();
    let (events, mut seen) = tokio::sync::mpsc::channel(2);
    let restore_events = events.clone();
    let coordinator = rig.coordinator(
        move |_| {
            restore_events
                .try_send("restore")
                .map_err(|error| format!("report the restore: {error}"))?;
            Ok(true)
        },
        move || {
            let step_events = events.clone();
            vec![ShutdownStep::new(
                "slow",
                Duration::from_secs(10),
                move || async move {
                    step_events
                        .send("slow")
                        .await
                        .map_err(|error| format!("report the slow step: {error}"))?;
                    std::future::pending::<()>().await;
                    Ok(())
                },
            )]
        },
    );
    let order = runtime().block_on(async {
        drop(tokio::spawn(coordinator.run("quit", false)));
        let mut order = Vec::new();
        while order.len() < 2 {
            let event = tokio::time::timeout(GENEROUS, seen.recv())
                .await
                .unwrap_or_else(|_| panic!("shutdown stalled after {order:?}"))
                .unwrap_or_else(|| panic!("shutdown dropped its events after {order:?}"));
            order.push(event);
        }
        order
    });
    assert_eq!(order, ["restore", "slow"]);
}

#[test]
fn fast_shutdown_restores_and_skips_steps() {
    let rig = ShutdownRig::new();
    let restored = Arc::new(AtomicBool::new(false));
    let ran = Arc::new(AtomicBool::new(false));
    let (restored_flag, ran_flag) = (
        std::sync::Arc::clone(&restored),
        std::sync::Arc::clone(&ran),
    );
    let shutdown_coordinator = rig.coordinator(
        move |_| {
            restored_flag.store(true, Ordering::SeqCst);
            Ok(true)
        },
        move || {
            let ran_flag = std::sync::Arc::clone(&ran_flag);
            vec![ShutdownStep::new(
                "terminal",
                Duration::from_secs(1),
                move || async move {
                    ran_flag.store(true, Ordering::SeqCst);
                    Ok(())
                },
            )]
        },
    );
    runtime().block_on(async {
        tokio::time::timeout(GENEROUS, shutdown_coordinator.run("console-close", true))
            .await
            .unwrap_or_else(|elapsed| panic!("{elapsed}"));
    });
    assert!(restored.load(Ordering::SeqCst));
    assert!(!ran.load(Ordering::SeqCst));
    assert_eq!(
        rig.lines(),
        vec!["shutdown trigger=console-close", "tools restored=true"]
    );
}

#[test]
fn restore_failure_is_logged_and_steps_still_run() {
    for restore_errors in [false, true] {
        let rig = ShutdownRig::new();
        let ran = Arc::new(AtomicBool::new(false));
        let shared_ran = std::sync::Arc::clone(&ran);
        let shutdown_coordinator = rig.coordinator(
            move |_| {
                if restore_errors {
                    Err("PermissionDenied: tools locked".to_owned())
                } else {
                    Ok(false)
                }
            },
            move || {
                let shared_ran = std::sync::Arc::clone(&shared_ran);
                vec![ShutdownStep::new(
                    "ipc",
                    Duration::from_secs(1),
                    move || async move {
                        shared_ran.store(true, Ordering::SeqCst);
                        Ok(())
                    },
                )]
            },
        );
        runtime().block_on(async {
            tokio::time::timeout(GENEROUS, shutdown_coordinator.run("quit", false))
                .await
                .unwrap_or_else(|elapsed| panic!("{elapsed}"));
        });
        assert!(ran.load(Ordering::SeqCst));
        let lines = rig.lines();
        assert!(lines.contains(&"tools restored=false".to_owned()));
        assert_eq!(
            lines
                .iter()
                .any(|line| line.contains("tools restore threw") && line.contains("tools locked")),
            restore_errors
        );
    }
}

#[test]
fn restore_panic_is_logged_and_steps_still_run() {
    let rig = ShutdownRig::new();
    let ran = Arc::new(AtomicBool::new(false));
    let shared_ran = std::sync::Arc::clone(&ran);
    let shutdown_coordinator = rig.coordinator(
        |_| panic!("boom"),
        move || {
            let shared_ran = std::sync::Arc::clone(&shared_ran);
            vec![ShutdownStep::new(
                "ipc",
                Duration::from_secs(1),
                move || async move {
                    shared_ran.store(true, Ordering::SeqCst);
                    Ok(())
                },
            )]
        },
    );
    runtime().block_on(async {
        tokio::time::timeout(GENEROUS, shutdown_coordinator.run("quit", false))
            .await
            .unwrap_or_else(|elapsed| panic!("{elapsed}"));
    });
    assert!(ran.load(Ordering::SeqCst));
    assert!(
        rig.lines()
            .contains(&"tools restore threw panicked".to_owned())
    );
}

#[test]
fn step_over_budget_does_not_block_later_steps() {
    let rig = ShutdownRig::new();
    let later = Arc::new(AtomicBool::new(false));
    let shared_later = std::sync::Arc::clone(&later);
    let shutdown_coordinator = rig.coordinator(
        |_| Ok(true),
        move || {
            let shared_later = std::sync::Arc::clone(&shared_later);
            vec![
                ShutdownStep::new("mesh", Duration::from_millis(100), std::future::pending),
                ShutdownStep::new(
                    "resolve-cache",
                    Duration::from_secs(1),
                    move || async move {
                        shared_later.store(true, Ordering::SeqCst);
                        Ok(())
                    },
                ),
            ]
        },
    );
    let clock = Instant::now();
    runtime().block_on(async {
        tokio::time::timeout(GENEROUS, shutdown_coordinator.run("quit", false))
            .await
            .unwrap_or_else(|elapsed| panic!("{elapsed}"));
    });
    assert!(later.load(Ordering::SeqCst));
    assert!(clock.elapsed() < Duration::from_secs(2));
    assert!(
        rig.lines()
            .contains(&"shutdown step mesh took longer than 100 ms; moving on".to_owned()),
        "{:?}",
        rig.lines()
    );
}

#[test]
fn failing_or_panicking_steps_do_not_block_later_steps() {
    let rig = ShutdownRig::new();
    let later = Arc::new(AtomicBool::new(false));
    let shared_later = std::sync::Arc::clone(&later);
    let shutdown_coordinator = rig.coordinator(
        |_| Ok(true),
        move || {
            let shared_later = std::sync::Arc::clone(&shared_later);
            vec![
                ShutdownStep::new("relay", Duration::from_secs(1), || async {
                    Err("listener gone".to_owned())
                }),
                ShutdownStep::new("heartbeat", Duration::from_secs(1), || async {
                    panic!("bad")
                }),
                ShutdownStep::new("mesh", Duration::from_secs(1), move || async move {
                    shared_later.store(true, Ordering::SeqCst);
                    Ok(())
                }),
            ]
        },
    );
    runtime().block_on(async {
        tokio::time::timeout(GENEROUS, shutdown_coordinator.run("quit", false))
            .await
            .unwrap_or_else(|elapsed| panic!("{elapsed}"));
    });
    assert!(later.load(Ordering::SeqCst));
    let lines = rig.lines();
    assert!(lines.contains(&"shutdown step relay failed: listener gone".to_owned()));
    assert!(lines.contains(&"shutdown step heartbeat failed: panicked".to_owned()));
}

#[test]
fn spent_budget_skips_the_remaining_steps() {
    let rig = ShutdownRig::new();
    let ran = Arc::new(AtomicBool::new(false));
    let shared_ran = std::sync::Arc::clone(&ran);
    let shutdown_coordinator = rig
        .coordinator(
            |_| {
                std::thread::sleep(Duration::from_millis(80));
                Ok(true)
            },
            move || {
                let shared_ran = std::sync::Arc::clone(&shared_ran);
                vec![ShutdownStep::new(
                    "ipc",
                    Duration::from_secs(1),
                    move || async move {
                        shared_ran.store(true, Ordering::SeqCst);
                        Ok(())
                    },
                )]
            },
        )
        .with_total_budget(Duration::from_millis(50));
    runtime().block_on(async {
        tokio::time::timeout(GENEROUS, shutdown_coordinator.run("quit", false))
            .await
            .unwrap_or_else(|elapsed| panic!("{elapsed}"));
    });
    assert!(!ran.load(Ordering::SeqCst));
    assert!(
        rig.lines()
            .contains(&"shutdown budget spent; skipping ipc and the rest".to_owned())
    );
}

#[test]
fn shutdown_before_steps_exist_still_restores_with_the_trigger() {
    let rig = ShutdownRig::new();
    let reason = Arc::new(Mutex::new(String::new()));
    let shared_reason = std::sync::Arc::clone(&reason);
    let shutdown_coordinator = rig.coordinator(
        move |why| {
            *lock(&shared_reason) = why.to_owned();
            Ok(true)
        },
        Vec::new,
    );
    runtime().block_on(async {
        tokio::time::timeout(GENEROUS, shutdown_coordinator.run("ctrl-c", false))
            .await
            .unwrap_or_else(|elapsed| panic!("{elapsed}"));
    });
    assert_eq!(*lock(&reason), "ctrl-c");
    assert_eq!(
        rig.lines(),
        vec!["shutdown trigger=ctrl-c", "tools restored=true"]
    );
}

#[test]
fn steps_are_read_when_the_shutdown_starts() {
    let rig = ShutdownRig::new();
    let registered = Arc::new(AtomicBool::new(false));
    let ran = Arc::new(AtomicBool::new(false));
    let (shared_registered, shared_ran) = (
        std::sync::Arc::clone(&registered),
        std::sync::Arc::clone(&ran),
    );
    let shutdown_coordinator = rig.coordinator(
        |_| Ok(true),
        move || {
            if !shared_registered.load(Ordering::SeqCst) {
                return Vec::new();
            }
            let shared_ran = std::sync::Arc::clone(&shared_ran);
            vec![ShutdownStep::new(
                "heartbeat",
                Duration::from_secs(1),
                move || async move {
                    shared_ran.store(true, Ordering::SeqCst);
                    Ok(())
                },
            )]
        },
    );
    registered.store(true, Ordering::SeqCst);
    assert!(!shutdown_coordinator.started());
    runtime().block_on(async {
        tokio::time::timeout(GENEROUS, shutdown_coordinator.run("quit", false))
            .await
            .unwrap_or_else(|elapsed| panic!("{elapsed}"));
    });
    assert!(shutdown_coordinator.started());
    assert!(ran.load(Ordering::SeqCst));
}

#[test]
fn cancel_all_stops_every_task_even_when_one_panicked() {
    let stopped = Arc::new(AtomicBool::new(false));
    let second = CancellationToken::new();
    let result = runtime().block_on(async {
        let first = CancellationToken::new();
        let first_token = first.clone();
        let failing = tokio::spawn(async move {
            first_token.cancelled().await;
            panic!("boom");
        });
        let (second_token, seen) = (second.clone(), std::sync::Arc::clone(&stopped));
        let quiet = tokio::spawn(async move {
            second_token.cancelled().await;
            seen.store(true, Ordering::SeqCst);
        });
        tokio::time::timeout(
            GENEROUS,
            cancel_all(vec![(first, failing), (second.clone(), quiet)]),
        )
        .await
        .unwrap_or_else(|elapsed| panic!("{elapsed}"))
    });
    assert_eq!(result, Err("panicked".to_owned()));
    assert!(second.is_cancelled());
    assert!(stopped.load(Ordering::SeqCst));
}
