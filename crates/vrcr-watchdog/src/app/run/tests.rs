use std::fs;

use futures_util::FutureExt;
use tempfile::TempDir;
use vrcr_shared::windows::CtrlEvent;

use super::*;
use crate::terminal::commands::Registry;

const TEST_WAIT: Duration = Duration::from_secs(30);

#[test]
fn window_close_restores_ytdlp_and_marks_a_clean_exit_without_quit() {
    let commands = Registry::with_defaults();
    assert!(commands.get("quit").is_none());
    assert!(commands.get("exit").is_none());
    check_window_close(false);
}

#[test]
fn window_close_restores_ytdlp_and_ends_a_waiting_permission_dialog() {
    check_window_close(true);
}

fn check_window_close(waiting_dialog: bool) {
    let dir = TempDir::new().unwrap_or_else(|error| panic!("{error}"));
    let state_dir = dir.path().join("state");
    let tools_dir = dir.path().join("Tools");
    fs::create_dir(&tools_dir).unwrap_or_else(|error| panic!("{error}"));
    let target = tools_dir.join(tools::TARGET_NAME);
    let original = tools_dir.join(tools::OG_NAME);
    fs::write(&target, vrcr_shared::wrapper_identity::marker())
        .unwrap_or_else(|error| panic!("{error}"));
    fs::write(&original, b"original video player").unwrap_or_else(|error| panic!("{error}"));
    let patcher = PatchManager::new(
        PatchConfig {
            install_dir: dir.path().to_path_buf(),
            state_dir: state_dir.clone(),
            vrc_tools_dir: Some(tools_dir),
            tick_delay: patch::DEFAULT_TICK_DELAY,
        },
        Console::sink(),
        Log::disabled(),
    );
    let runtime = Runtime::new().unwrap_or_else(|error| panic!("{error}"));
    let mut life = Lifecycle::new(runtime.handle().clone());
    life.close_wait = TEST_WAIT;
    let life = Arc::new(life);
    let slow_steps = Arc::new(AtomicBool::new(false));
    let steps = Arc::clone(&slow_steps);
    let coordinator = ShutdownCoordinator::new(
        Arc::new(move |reason| Ok(patcher.restore_now(reason))),
        Arc::new(move || {
            steps.store(true, Ordering::Relaxed);
            Vec::new()
        }),
        Arc::new(|_| {}),
    );
    assert!(life.coordinator.set(coordinator).is_ok());
    let closing = life.closing.clone();
    let dialog = waiting_dialog.then(|| {
        let (entered, waiting) = std::sync::mpsc::channel();
        let dialog_closing = closing.clone();
        let worker = runtime.spawn_blocking(move || {
            let console = Console::sink();
            let hosts = HostsManager::new(
                Box::new(|| Ok(false)),
                Box::new(|_| panic!("closing setup must skip elevation")),
                console.clone(),
            );
            setup::run(
                &hosts,
                false,
                &dialog_closing,
                &|changes| {
                    assert_eq!(changes, setup::Changes::Hosts);
                    entered.send(()).expect("test is waiting for the dialog");
                    Handle::current().block_on(dialog_closing.cancelled());
                    setup::Decision::Closed
                },
                &console,
                |_| {},
            )
        });
        if waiting.recv_timeout(TEST_WAIT).is_err() {
            closing.cancel();
            panic!("permission dialog did not start within 30 seconds");
        }
        worker
    });
    let closer = Arc::clone(&life);
    std::thread::spawn(move || closer.on_ctrl(CtrlEvent::Close))
        .join()
        .expect("Windows close callback completed");
    let cancelled = closing.is_cancelled();
    closing.cancel();
    assert!(cancelled, "closing the window cancels the dialog");
    let coordinator = life.coordinator.get().expect("coordinator was set");
    assert_eq!(
        coordinator.run("console-close", true).now_or_never(),
        Some(()),
        "the close callback returns only after the shutdown finished"
    );
    if let Some(dialog) = dialog {
        let outcome = runtime
            .block_on(async { tokio::time::timeout(TEST_WAIT, dialog).await })
            .expect("permission worker did not finish within 30 seconds")
            .expect("permission worker panicked");
        assert_eq!(outcome.1, Err(crate::maintenance::SetupError::Declined));
    }
    assert!(!slow_steps.load(Ordering::Relaxed));
    assert_eq!(
        fs::read(&target).unwrap_or_default(),
        b"original video player"
    );
    assert!(!original.exists());
    assert!(state_dir.join("clean_exit.flag").is_file());
}

fn counting_coordinator(restores: &Arc<std::sync::atomic::AtomicUsize>) -> ShutdownCoordinator {
    let restores = Arc::clone(restores);
    ShutdownCoordinator::new(
        Arc::new(move |_| {
            restores.fetch_add(1, Ordering::SeqCst);
            Ok(true)
        }),
        Arc::new(Vec::new),
        Arc::new(|_| {}),
    )
}

#[test]
fn a_window_close_after_ctrl_c_waits_for_the_exit_without_touching_the_runtime() {
    let runtime = Runtime::new().unwrap_or_else(|error| panic!("{error}"));
    let life = Arc::new(Lifecycle::new(runtime.handle().clone()));
    let restores = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    assert!(
        life.coordinator
            .set(counting_coordinator(&restores))
            .is_ok()
    );
    life.on_ctrl(CtrlEvent::CtrlC);
    let (signalled, close_seen) = std::sync::mpsc::channel();
    {
        let life = Arc::clone(&life);
        std::thread::spawn(move || {
            life.wait_for_close();
            signalled
                .send(())
                .expect("test is waiting for the close signal");
        });
    }
    close_seen
        .recv_timeout(TEST_WAIT)
        .expect("close signal did not arrive within 30 seconds");
    life.shutdown("console-exit", false, None);
    let (closed, close_returned) = std::sync::mpsc::channel();
    let closer = {
        let life = Arc::clone(&life);
        std::thread::spawn(move || {
            life.on_ctrl(CtrlEvent::Close);
            closed
                .send(())
                .expect("test is waiting for the close callback");
        })
    };
    assert!(
        close_returned
            .recv_timeout(Duration::from_millis(200))
            .is_err()
    );
    runtime.shutdown_timeout(Duration::from_millis(500));
    life.finish();
    close_returned
        .recv_timeout(TEST_WAIT)
        .expect("close callback did not return within 30 seconds");
    closer.join().expect("close callback never panics");
    let started = std::time::Instant::now();
    for event in [CtrlEvent::CtrlC, CtrlEvent::Close, CtrlEvent::Logoff] {
        life.on_ctrl(event);
    }
    assert!(started.elapsed() < CLOSE_WAIT);
    assert_eq!(restores.load(Ordering::SeqCst), 1);
}
