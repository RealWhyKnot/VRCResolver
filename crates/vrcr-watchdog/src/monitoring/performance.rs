use num_traits::ToPrimitive;
use std::fmt::Write as _;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use vrcr_shared::log::Log;
use vrcr_shared::windows::{self, MemoryStatus, ProcessUsage};

use crate::clock::Now;
use crate::monitoring::heartbeat::format_uptime;
use crate::stats::{Activity, PerformanceSnapshot, Series, Stats};

pub const INTERVAL: Duration = Duration::from_secs(60);

const MIB: f64 = 1024.0 * 1024.0;
const GIB: f64 = MIB * 1024.0;

pub fn mib(bytes: u64) -> String {
    format!(
        "{:.1}",
        bytes.to_f64().expect("u64 values fit finite f64") / MIB
    )
}

fn gib(bytes: u64) -> String {
    format!(
        "{:.1}",
        bytes.to_f64().expect("u64 values fit finite f64") / GIB
    )
}

pub fn cpu_percent(
    before_100ns: u64,
    after_100ns: u64,
    wall: Duration,
    cores: usize,
) -> Option<f64> {
    let capacity = (wall.as_nanos() / 100)
        .saturating_mul(u128::try_from(cores.max(1)).expect("core count fits u128"));
    (capacity > 0).then(|| {
        after_100ns
            .saturating_sub(before_100ns)
            .to_f64()
            .expect("u64 values fit finite f64")
            * 100.0
            / capacity.to_f64().expect("u128 values fit finite f64")
    })
}

fn push_spread(output: &mut String, key: &str, series: &mut Series) {
    if let Some(spread) = series.spread() {
        let _ = write!(
            output,
            " {key}=p50:{},p95:{},max:{},n:{}",
            spread.p50, spread.p95, spread.max, spread.count
        );
    }
}

fn push_usage(output: &mut String, usage: Option<&ProcessUsage>) {
    if let Some(process_usage) = usage {
        let _ = write!(
            output,
            " ws_mib={} private_mib={} handles={}",
            mib(process_usage.working_set),
            mib(process_usage.private_bytes),
            process_usage.handles
        );
    }
}

pub fn performance_line(
    window: Duration,
    snapshot: &mut PerformanceSnapshot,
    usage: Option<&ProcessUsage>,
    cpu: Option<f64>,
) -> String {
    let mut text = format!("[perf] window={}s", window.as_secs());
    if snapshot.relay_requests > 0 {
        let _ = write!(
            text,
            " relay_req={} relay_err={} relay_mib={}",
            snapshot.relay_requests,
            snapshot.relay_errors,
            mib(snapshot.relay_bytes)
        );
    }
    if !snapshot.hitch_reasons.is_empty() {
        let _ = write!(
            text,
            " hitches={}",
            crate::diagnostics::counts(&snapshot.hitch_reasons)
        );
    }
    if !snapshot.upstream_statuses.is_empty() {
        let _ = write!(
            text,
            " statuses={}",
            crate::diagnostics::counts(&snapshot.upstream_statuses)
        );
    }
    push_spread(&mut text, "seg_header_ms", &mut snapshot.segment_header);
    push_spread(&mut text, "seg_total_ms", &mut snapshot.segment_total);
    push_spread(&mut text, "manifest_ms", &mut snapshot.manifest_total);
    if snapshot.resolves > 0 {
        let _ = write!(text, " resolves={}", snapshot.resolves);
        for (key, count) in [
            ("cached", snapshot.resolves_cached),
            ("fallback", snapshot.resolves_fallback),
            ("failed", snapshot.resolves_failed),
        ] {
            if count > 0 {
                let _ = write!(text, " {key}={count}");
            }
        }
    }
    push_spread(&mut text, "resolve_ms", &mut snapshot.resolve_ms);
    push_spread(&mut text, "mesh_rtt_ms", &mut snapshot.mesh_rtt);
    if let Some(value) = cpu {
        let _ = write!(text, " cpu={value:.1}%");
    }
    push_usage(&mut text, usage);
    text
}

pub fn session_line(up: Duration, activity: &Activity, usage: Option<&ProcessUsage>) -> String {
    let mut text = format!(
        "[session] up={} resolves={} cached={} local_video={} relay_req={} relay_mib={} upstream_mib={} reconnects={}",
        format_uptime(up),
        activity.resolves_total,
        activity.resolves_cache_hits,
        activity.resolves_via_lh_yt,
        activity.relay_requests,
        mib(activity.relay_bytes),
        mib(activity.upstream_relay_bytes),
        activity.reconnects
    );
    if let Some(process_usage) = usage {
        let _ = write!(
            text,
            " cpu_s={:.1} peak_ws_mib={}",
            process_usage
                .cpu_100ns
                .to_f64()
                .expect("u64 values fit finite f64")
                / 10_000_000.0,
            mib(process_usage.peak_working_set)
        );
    }
    push_usage(&mut text, usage);
    text
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SystemInformation {
    pub cpu: Option<String>,
    pub cores: usize,
    pub memory: Option<MemoryStatus>,
    pub disk_free: Option<u64>,
    pub settings: String,
}

impl SystemInformation {
    pub fn probe(state_root: &std::path::Path, settings: String) -> SystemInformation {
        SystemInformation {
            cpu: windows::cpu_name(),
            cores: logical_cores(),
            memory: windows::memory_status(),
            disk_free: windows::free_disk_bytes(state_root),
            settings,
        }
    }
}

pub fn logical_cores() -> usize {
    std::thread::available_parallelism().map_or(1, std::num::NonZero::get)
}

pub fn system_line(information: &SystemInformation) -> String {
    let mut text = "[startup] system".to_owned();
    if let Some(cpu) = &information.cpu {
        let _ = write!(text, " cpu=\"{cpu}\"");
    }
    let _ = write!(text, " cores={}", information.cores);
    if let Some(memory_status) = information.memory {
        let _ = write!(
            text,
            " ram_gib={} ram_free_gib={}",
            gib(memory_status.total),
            gib(memory_status.available)
        );
    }
    if let Some(free) = information.disk_free {
        let _ = write!(text, " disk_free_gib={}", gib(free));
    }
    let _ = write!(text, " settings={}", information.settings);
    text
}

pub struct Phases {
    started: Instant,
    last: Instant,
    marks: Vec<(&'static str, Duration)>,
}

impl Default for Phases {
    fn default() -> Self {
        Phases::start()
    }
}

impl Phases {
    pub fn start() -> Phases {
        let now = Instant::now();
        Phases {
            started: now,
            last: now,
            marks: Vec::new(),
        }
    }

    pub fn mark(&mut self, name: &'static str) {
        let now = Instant::now();
        self.marks.push((name, now - self.last));
        self.last = now;
    }

    pub fn names(&self) -> Vec<&'static str> {
        self.marks.iter().map(|(name, _)| *name).collect()
    }

    pub fn line(&self) -> String {
        let mut text = "[startup] phases".to_owned();
        for (name, took) in &self.marks {
            let _ = write!(text, " {name}={}ms", took.as_millis());
        }
        let _ = write!(text, " total={}ms", (self.last - self.started).as_millis());
        text
    }
}

pub struct PerformanceReporter {
    pub stats: Arc<Stats>,
    pub cores: usize,
    pub now: Now,
    pub log: Log,
}

#[derive(Debug, Clone, Copy)]
struct Mark {
    at: Instant,
    cpu_100ns: Option<u64>,
}

impl PerformanceReporter {
    pub fn spawn(self: Arc<Self>, interval: Duration, cancel: CancellationToken) -> JoinHandle<()> {
        tokio::spawn(async move {
            let mut mark = Mark {
                at: Instant::now(),
                cpu_100ns: windows::process_usage().map(|process_usage| process_usage.cpu_100ns),
            };
            loop {
                let stopping = tokio::select! {
                    () = cancel.cancelled() => true,
                    () = tokio::time::sleep(interval) => false,
                };
                mark = self.tick(mark);
                if stopping {
                    self.log.line(&self.session());
                    return;
                }
            }
        })
    }

    fn tick(&self, previous: Mark) -> Mark {
        let at = Instant::now();
        let usage = windows::process_usage();
        let mut snapshot = self.stats.performance.take();
        if snapshot.is_active() {
            let cpu = match (previous.cpu_100ns, usage) {
                (Some(before), Some(process_usage)) => cpu_percent(
                    before,
                    process_usage.cpu_100ns,
                    at - previous.at,
                    self.cores,
                ),
                _ => None,
            };
            self.log.line(&performance_line(
                at - previous.at,
                &mut snapshot,
                usage.as_ref(),
                cpu,
            ));
        }
        Mark {
            at,
            cpu_100ns: usage.map(|process_usage| process_usage.cpu_100ns),
        }
    }

    pub fn session(&self) -> String {
        let up = (self.now)()
            .duration_since(self.stats.started)
            .unwrap_or_default();
        session_line(
            up,
            &self.stats.activity(),
            windows::process_usage().as_ref(),
        )
    }
}
