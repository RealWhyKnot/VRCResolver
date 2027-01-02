use super::relay_setup::RelayShared;
use super::*;

impl App {
    pub(super) fn watch(&self, runtime: &Runtime) -> i32 {
        let mut phases = Phases::start();
        let state_root = self.paths.state_root();
        let previous = crate::diagnostics::startup::begin(&state_root);
        self.hook_console();
        let settings = Arc::new(Store::new(state_root.join("settings.json"), {
            let console = self.console.clone();
            Box::new(move |message: &str| console.log_warn(Component::Terminal, message))
        }));
        let include_prereleases = settings.include_prereleases();
        self.reports.seed(
            &settings,
            legacy::env_with_fallback("ANONYMOUS_REPORTING").as_deref(),
            &self.console,
        );
        self.adult.seed(
            &settings,
            self.allow_adult_flag,
            legacy::env_with_fallback(crate::adult::ENVIRONMENT_NAME).as_deref(),
            &self.console,
        );
        self.banner(&state_root);
        if self.build.development {
            let json = serde_json::json!({ "maintenance": { "include_prereleases": include_prereleases } }).to_string();
            self.log
                .line(&performance::system_line(&SystemInformation::probe(
                    &state_root,
                    json,
                )));
        }
        phases.mark("settings");

        patch::log_vrc_process_state(&self.console);
        let patcher = Arc::new(PatchManager::new(
            PatchConfig {
                install_dir: self.install_dir.clone(),
                vrc_tools_dir: self.paths.vrc_tools_dir(None),
                state_dir: state_root.clone(),
                tick_delay: patch::DEFAULT_TICK_DELAY,
            },
            self.console.clone(),
            self.log.clone(),
        ));
        put(&self.parts.patch, std::sync::Arc::clone(&patcher));
        self.install_shutdown(std::sync::Arc::clone(&patcher));
        #[cfg(windows)]
        session_end::listen(&self.life, &self.console);
        patcher.recover_from_unclean_shutdown();
        phases.mark("recover");

        let started = SystemTime::now();
        let stats = Arc::new(Stats::new(started));
        if self.build.development {
            stats.performance.enable();
        }
        let mesh = MeshClient::new(
            Config {
                reports: self.reports.clone(),
                ..Config::new(&state_root, &self.build.version)
            },
            self.console.clone(),
            self.log.clone(),
            std::sync::Arc::clone(&stats),
        );
        put(&self.parts.mesh, mesh.clone());
        let cache = Arc::new(ResolveCache::new(
            state_root.join("resolve_cache.json"),
            clock::system(),
            self.log.clone(),
        ));
        put(&self.parts.cache, std::sync::Arc::clone(&cache));
        let og_hint = Arc::new(OgFallbackHint::new(clock::system()));
        let emitted = Arc::new(EmittedUrls::new(clock::system()));
        let health = Arc::new(HealthGate::new(
            health::DEFAULT_COOLDOWN,
            health::DEFAULT_VERDICT_TIMEOUT,
            clock::system(),
        ));
        let codecs = Arc::new(CodecCapabilities::system(self.log.clone()));

        let manifests = Arc::new(Manifests::default());
        let relay_base = Arc::new(OnceLock::new());
        let local_step = self.local_step(
            std::sync::Arc::clone(&manifests),
            std::sync::Arc::clone(&relay_base),
        );

        let ipc = Ipc::builder(
            Arc::new(mesh.clone()),
            self.console.clone(),
            self.log.clone(),
        )
        .cache(std::sync::Arc::clone(&cache))
        .og_hint(std::sync::Arc::clone(&og_hint))
        .health(std::sync::Arc::clone(&health))
        .stats(std::sync::Arc::clone(&stats))
        .verified_codecs({
            let codecs = std::sync::Arc::clone(&codecs);
            move || codecs.verified()
        })
        .report_fallback({
            let reporter = std::sync::Arc::clone(&self.reporter);
            move |request, reason| reporter.report_fallback(request, reason, None)
        })
        .local(local_step)
        .emitted(std::sync::Arc::clone(&emitted))
        .first_party(mesh.first_party())
        .native_fallback(mesh.native_fallback())
        .allow_adult(self.adult.clone())
        .on_resolved_playback({
            let parts = std::sync::Arc::clone(&self.parts);
            move |url| {
                let relay = parts
                    .relay
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .clone();
                if let Some(server) = relay {
                    server.warm_playback_url(url);
                }
            }
        })
        .build();
        mesh.on_revocation(crate::mesh::revocation::handler(
            std::sync::Arc::clone(&cache),
            std::sync::Arc::clone(&og_hint),
            std::sync::Arc::clone(&emitted),
            self.console.clone(),
        ));
        let proton_state_root = self.paths.proton_state_root(None);
        #[cfg(windows)]
        put(
            &self.parts.ipc,
            vec![ipc.serve(wire::PIPE_NAME), ipc.serve(legacy::PIPE_NAME)],
        );
        #[cfg(target_os = "linux")]
        {
            let mut endpoint_dirs = vec![state_root.clone()];
            if let Some(tools_dir) = self.paths.vrc_tools_dir(None) {
                endpoint_dirs.push(tools_dir);
            }
            if let Some(proton_state) = &proton_state_root {
                endpoint_dirs.push(proton_state.clone());
            }
            match ipc.serve_tcp(&endpoint_dirs) {
                Ok(server) => {
                    self.console.log_write(
                        Component::Ipc,
                        &format!("local TCP IPC listening on 127.0.0.1:{}", server.port()),
                    );
                    put(&self.parts.tcp_ipc, Arc::new(server));
                }
                Err(error) => {
                    self.console.log_error(
                        Component::Ipc,
                        &format!("local TCP IPC could not start: {error}"),
                    );
                }
            }
        }
        mesh.start();
        phases.mark("ipc");

        self.raise_wininet(&state_root);
        phases.mark("wininet");

        let mut ports_manager = RelayPortManager::new(&state_root, self.console.clone());
        if let Some(proton_state) = &proton_state_root {
            ports_manager = ports_manager.with_mirror(proton_state.clone());
        }
        let ports = Arc::new(ports_manager);
        put(&self.parts.ports, std::sync::Arc::clone(&ports));
        let activity = Arc::new(RelayActivity::new());
        let port_ready = ports.initialize();
        let hosts = Arc::new(HostsManager::system(
            self.console.clone(),
            Box::new({
                let console = self.console.clone();
                let closing = self.life.closing.clone();
                move || {
                    setup::approve(
                        permission::ask(setup::Changes::Hosts, &closing, &console),
                        &console,
                    )
                }
            }),
        ));
        let setup_state = Arc::new(repair::SetupState::starting(self.life.closing.clone()));
        let bypass = Arc::new(OnceLock::<RelayBypass>::new());

        let mut dependencies = MonitorDependencies::new(
            Arc::new(mesh.clone()),
            mesh.first_party(),
            self.console.clone(),
            self.log.clone(),
        );
        dependencies.cache = Some(Arc::clone(&cache));
        dependencies.stats = Some(Arc::clone(&stats));
        dependencies.og_hint = Some(std::sync::Arc::clone(&og_hint));
        dependencies.emitted = Some(std::sync::Arc::clone(&emitted));
        dependencies.health = Some(health);
        dependencies.local = Some(Arc::clone(&manifests));
        dependencies.relay_wedge = Some(RelayWedge {
            activity: Arc::clone(&activity),
            on_wedged: Box::new({
                let bypass = Arc::clone(&bypass);
                move |port| bypass.get().is_some_and(|bypass| bypass.engage(port))
            }),
        });
        dependencies.on_new_session = Some(Box::new({
            let bypass = Arc::clone(&bypass);
            move || {
                if let Some(bypass) = bypass.get() {
                    bypass.release();
                }
            }
        }));
        if !patcher.start() {
            self.life.shutdown("patch-refused", false, None);
            return 2;
        }
        match vrchat::spawn(
            Box::new(VrchatProcesses),
            Arc::new(patch::PatchSession::new(
                Arc::clone(&patcher),
                &state_root,
                self.console.clone(),
            )),
            vrchat::Timing::LIVE,
        ) {
            Some(watch) => put(&self.parts.vrchat, watch),
            None => self.console.log_warn(
                Component::Patch,
                "could not start the VRChat exit watcher; yt-dlp.exe stays patched until VRCResolver closes",
            ),
        }
        phases.mark("patch");

        self.console.event(vrcr_shared::console::Notice::Ready);
        self.console.log_success(
            Component::Patch,
            "VRChat video hook ready; watching for game updates.",
        );
        self.console
            .log_write(Component::Terminal, "Type help for commands.");
        #[cfg(windows)]
        let uninstall_hint = "to uninstall, run vrcresolver.Uninstaller.exe from this folder.";
        #[cfg(not(windows))]
        let uninstall_hint = "to uninstall, run vrcresolver-uninstaller from this folder.";
        self.console.log_write(Component::Terminal, uninstall_hint);

        dependencies.setup = Some(SetupProbe {
            pass: Box::new({
                let setup_state = Arc::clone(&setup_state);
                move || setup_state.pass()
            }),
            incomplete: Box::new({
                let hosts = Arc::clone(&hosts);
                let console = self.console.clone();
                let state_root = state_root.clone();
                move || {
                    let hosts_missing = hosts.read_state().ok().map(|present| !present);
                    if hosts_missing == Some(true) || !port_ready {
                        return hosts_missing;
                    }
                    let host = WindowsTlsHost::current().ok()?;
                    match RelayTls::new(&host, &state_root, console.clone(), clock::system())
                        .trust_missing()
                        .ok()?
                    {
                        true => Some(true),
                        false => hosts_missing,
                    }
                }
            }),
        });
        dependencies.wrapper_missing = Some(Box::new({
            let patcher = Arc::clone(&patcher);
            move || patcher.wrapper_missing()
        }));
        let vrchat_dir = self
            .paths
            .vrc_data_dir(None)
            .unwrap_or_else(|| self.paths.local_low().join("VRChat").join("VRChat"));
        let cancel = CancellationToken::new();
        let handle =
            VrcLogMonitor::new(dependencies, vrchat_dir).spawn(clock::system(), cancel.clone());
        put(&self.parts.logmon, (cancel, handle));
        phases.mark("logmon");

        let cancel = CancellationToken::new();
        let beat = Arc::new(Heartbeat {
            stats: std::sync::Arc::clone(&stats),
            mesh_connected: Box::new({
                let mesh = mesh.clone();
                move || mesh.is_connected()
            }),
            cache_size: Box::new({
                let cache = Arc::clone(&cache);
                move || cache.count()
            }),
            now: clock::system(),
            console: self.console.clone(),
            log: self.log.clone(),
        });
        put(
            &self.parts.heartbeat,
            (cancel.clone(), beat.spawn(heartbeat::INTERVAL, cancel)),
        );
        if self.build.development {
            let cancel = CancellationToken::new();
            let reporter = Arc::new(PerformanceReporter {
                stats: std::sync::Arc::clone(&stats),
                cores: performance::logical_cores(),
                now: clock::system(),
                log: self.log.clone(),
            });
            put(
                &self.parts.performance,
                (
                    cancel.clone(),
                    reporter.spawn(performance::INTERVAL, cancel),
                ),
            );
        }

        let update_gate = update::UpdateGate::default();
        let prompter = self.update_prompter(&settings, &update_gate);
        let manual_prompter = prompter.clone();
        let update_runtime = runtime.handle().clone();
        let update_check: UpdateCheck =
            Arc::new(move || update::start_manual_check(&manual_prompter, &update_runtime));
        #[cfg(windows)]
        {
            codecs.refresh();
            drop(codec::start_background_check(
                &state_root,
                codecs,
                self.console.clone(),
                self.log.clone(),
            ));
        }
        tools::sweep_legacy_install_tools(&self.install_dir);
        if let Err(error) = stage_wrapper_hashes(&self.install_dir, &state_root) {
            self.log.line(&format!(
                "[startup] could not stage wrapper_hashes for wrapper: {error}"
            ));
        }
        if let Some(proton_state) = &proton_state_root
            && let Err(error) = stage_wrapper_hashes(&self.install_dir, proton_state)
        {
            self.log.line(&format!(
                "[startup] could not stage wrapper_hashes for Proton wrapper: {error}"
            ));
        }

        phases.mark("background");

        let repair = repair::command(
            self.console.clone(),
            Arc::clone(&hosts),
            Arc::clone(&ports),
            &state_root,
            Arc::clone(&setup_state),
            patcher,
        );
        let reports_prompter = self.reports_prompter(&settings);
        #[cfg(windows)]
        self.start_terminal(
            Arc::clone(&settings),
            Arc::clone(&stats),
            mesh.clone(),
            &state_root,
            Arc::clone(&repair),
            Arc::clone(&update_check),
        );
        phases.mark("terminal");

        let permission_worker = runtime.spawn_blocking({
            let hosts = Arc::clone(&hosts);
            let console = self.console.clone();
            let state_root = state_root.clone();
            let closing = self.life.closing.clone();
            let port = ports.current_port();
            move || {
                let (tls, hosts) = setup::run(
                    &hosts,
                    false,
                    &closing,
                    &|changes| permission::ask(changes, &closing, &console),
                    &console,
                    |approve| {
                        let host = WindowsTlsHost::current().map_err(|error| {
                            console.event(vrcr_shared::console::Notice::SecureSetupIncomplete);
                            console.log_warn(Component::Relay, &error.to_string());
                            crate::maintenance::SetupError::Failed
                        })?;
                        RelayTls::new(&host, &state_root, console.clone(), clock::system())
                            .with_permission(approve)
                            .setup_ready(port)
                    },
                );
                let reported = tls.is_err() || hosts.is_err();
                (tls.ok().flatten(), reported)
            }
        });
        let (relay, reported) = runtime.block_on(async {
            let (tls, reported) = tokio::select! {
                biased;
                () = self.life.closing.cancelled() => return (None, false),
                result = permission_worker => match result {
                    Ok(result) => result,
                    Err(error) => {
                        self.console.event(vrcr_shared::console::Notice::SecureSetupIncomplete);
                        self.console.log_warn(
                            Component::Terminal,
                            &format!("Video setup stopped: {}", panic_text(&error)),
                        );
                        (None, true)
                    }
                }
            };
            if !port_ready {
                self.console
                    .event(vrcr_shared::console::Notice::LocalPortUnavailable);
                self.console.log_warn(
                    Component::Relay,
                    "could not reserve a local video port -- public-instance local video disabled.",
                );
                return (None, reported);
            }
            let relay = self
                .start_relay(
                    &ports,
                    tls,
                    mesh.first_party(),
                    RelayShared {
                        recovery: crate::relay::retry::Hooks {
                            failed: Some(crate::relay::retry::route_failure_handler(
                                Arc::clone(&cache),
                                og_hint,
                                emitted,
                                self.console.clone(),
                            )),
                            invalidate: Some(Arc::new(move |url| {
                                cache.evict_by_url(url);
                            })),
                            report: Some({
                                let mesh = mesh.clone();
                                Arc::new(move |feedback| mesh.send_playback_feedback(feedback))
                            }),
                        },
                        activity,
                        stats: Arc::clone(&stats),
                        manifests,
                    },
                )
                .await;
            (relay, reported)
        });
        if self.life.closing.is_cancelled() {
            ports.delete_port_file();
        } else {
            self.log_relay_start(&mesh, relay.as_ref(), &hosts, &previous);
            if let Some((server, scheme)) = relay {
                let _ = bypass.set(RelayBypass::new(
                    Arc::clone(&ports),
                    scheme,
                    self.console.clone(),
                ));
                setup_state
                    .relay_https
                    .store(scheme == "https", Ordering::Release);
                let base_url = format!(
                    "{scheme}://{}:{}",
                    vrcr_shared::trust_gateway::GATEWAY_HOST,
                    server.port()
                );
                put(&self.parts.relay, Arc::new(server));
                let _ = relay_base.set(base_url);
            } else if port_ready {
                self.console
                    .event(vrcr_shared::console::Notice::RelayStartFailed);
                self.console.log_warn(
                    Component::Relay,
                    "local video relay could not start -- public-instance local video disabled.",
                );
            }
            self.start_hosts_ticker(hosts);
            setup_state.finish(reported);
            #[cfg(windows)]
            {
                let closing = self.life.closing.clone();
                runtime.spawn(async move {
                    reports_prompt::ask_and_announce(reports_prompter).await;
                    if !closing.is_cancelled() {
                        drop(update::start_background_check(
                            include_prereleases,
                            prompter,
                        ));
                    }
                });
            }
            #[cfg(not(windows))]
            {
                runtime.block_on(reports_prompt::ask_and_announce(reports_prompter));
                if !self.life.closing.is_cancelled() {
                    self.start_terminal(
                        settings,
                        Arc::clone(&stats),
                        mesh.clone(),
                        &state_root,
                        repair,
                        update_check,
                    );
                    drop(update::start_background_check(
                        include_prereleases,
                        prompter,
                    ));
                }
            }
        }
        phases.mark("relay");
        if self.build.development {
            self.log.line(&phases.line());
        }

        self.life.wait_for_close();
        self.console.log_write(
            Component::Shutdown,
            "shutting down; restoring VRChat tools and closing local services.",
        );
        self.life.shutdown("console-exit", false, None);
        0
    }

    fn update_prompter(
        &self,
        settings: &Arc<Store>,
        gate: &update::UpdateGate,
    ) -> update::Prompter {
        let console = self.console.clone();
        update::Prompter {
            settings: Arc::clone(settings),
            gate: gate.clone(),
            flight: update::CheckFlight::default(),
            install_dir: self.install_dir.clone(),
            spawn: update::spawn_detached,
            current: self.build.version.clone(),
            interactive: cfg!(windows) && terminal_interactive(),
            closing: self.life.closing.clone(),
            console: self.console.clone(),
            prompt: Arc::new(move |release, current, closing| {
                update_dialog::ask(release, current, closing, &console)
            }),
        }
    }

    fn reports_prompter(&self, settings: &Arc<Store>) -> reports_prompt::ReportsPrompter {
        let console = self.console.clone();
        reports_prompt::ReportsPrompter {
            settings: Arc::clone(settings),
            switch: self.reports.clone(),
            interactive: terminal_interactive(),
            closing: self.life.closing.clone(),
            console: self.console.clone(),
            prompt: Arc::new(move |closing| reports_dialog::ask(closing, &console)),
        }
    }
}
