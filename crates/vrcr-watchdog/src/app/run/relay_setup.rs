use super::*;
use vrcr_shared::trust_gateway;

pub(super) struct RelayShared {
    pub(super) recovery: crate::relay::retry::Hooks,
    pub(super) activity: Arc<RelayActivity>,
    pub(super) stats: Arc<Stats>,
    pub(super) manifests: Arc<Manifests>,
}

impl App {
    pub(super) fn log_relay_start(
        &self,
        mesh: &MeshClient,
        relay: Option<&(RelayServer, &str)>,
        hosts: &HostsManager,
        previous: &str,
    ) {
        let node = mesh.current_node_host();
        let node = if node.is_empty() {
            crate::mesh::PROXY_HOST
        } else {
            &node
        };
        let hosts = match hosts.read_state() {
            Ok(true) => "present",
            Ok(false) => "missing",
            Err(_) => "unknown",
        };
        self.console.log_write(
            Component::Relay,
            &crate::diagnostics::startup::line(&crate::diagnostics::startup::Environment {
                version: &self.build.version,
                os: &windows::os_description(),
                server: node,
                port: relay.map_or(0, |(server, _)| server.port()),
                tls: relay.map_or("unavailable", |(_, scheme)| {
                    if *scheme == "https" {
                        "ready"
                    } else {
                        "not_in_use"
                    }
                }),
                hosts,
                vrchat: windows::list_processes().iter().any(|process| {
                    windows::process_stem(&process.executable).eq_ignore_ascii_case("VRChat")
                }),
                previous,
            }),
        );
    }

    pub(super) fn local_step(
        &self,
        state_root: &Path,
        manifests: Arc<Manifests>,
        is_relay_up: Arc<AtomicBool>,
    ) -> Option<Arc<dyn Step>> {
        let client = connect::platform_tls().and_then(|tls| local::client((*tls).clone()));
        let client = match client {
            Ok(client) => client,
            Err(text) => {
                self.log.line(&format!("[local] disabled: {text}"));
                return None;
            }
        };
        let root = state_root.to_path_buf();
        let relay = Arc::new(move || {
            if !is_relay_up.load(Ordering::SeqCst) {
                return None;
            }
            let port = trust_gateway::read_relay_port(&root)?;
            let scheme = trust_gateway::read_relay_scheme(&root);
            Some(format!("{scheme}://{}:{port}", trust_gateway::GATEWAY_HOST))
        });
        Some(Arc::new(Local::new(
            client,
            Origin::youtube(),
            manifests,
            relay,
        )))
    }

    pub(super) async fn start_relay(
        &self,
        ports: &RelayPortManager,
        tls: ServerTls,
        policy: Arc<std::sync::RwLock<vrcr_shared::first_party::FirstPartyPolicy>>,
        shared: RelayShared,
    ) -> Option<(RelayServer, &'static str)> {
        let RelayShared {
            recovery,
            activity,
            stats,
            manifests,
        } = shared;
        let upstream: Result<Arc<dyn Upstream>, String> = connect::platform_tls()
            .and_then(|tls| ReqwestUpstream::new((*tls).clone()))
            .map(upstream::shared);
        let hitch = Arc::new(HitchDetector::new());
        let start = |port: u16, tls: ServerTls| {
            let recovery = recovery.clone();
            let upstream = upstream.clone();
            let scheme = if tls.is_some() { "https" } else { "http" };
            let config = RelayConfig {
                port,
                scheme: scheme.to_owned(),
                timeout: None,
                tls,
                verbose: self.build.development,
            };
            let policy = std::sync::Arc::clone(&policy);
            let activity = std::sync::Arc::clone(&activity);
            let hitch = std::sync::Arc::clone(&hitch);
            let stats = std::sync::Arc::clone(&stats);
            let manifests = std::sync::Arc::clone(&manifests);
            let console = self.console.clone();
            let log = self.log.clone();
            async move {
                let upstream = upstream.map_err(io::Error::other)?;
                let dependencies = RelayDependencies {
                    recovery,
                    upstream,
                    policy,
                    activity,
                    hitch,
                    stats,
                    manifests,
                    now: clock::system(),
                    console,
                    log,
                };
                RelayServer::start(config, dependencies).await
            }
        };
        start_relay(ports, tls.is_some(), |_| tls.clone(), start, &self.console).await
    }
}
