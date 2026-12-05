use std::path::PathBuf;

use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct SeekStepReport {
    pub label: String,
    pub target_seconds: f64,
    pub landed_seconds: Option<f64>,
    pub latency_milliseconds: u64,
    pub video_frames: usize,
    pub audio_samples: usize,
    pub end_of_stream: bool,
    pub monotonic: bool,
    pub passed: bool,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct UnitySimulationReport {
    pub url: String,
    pub opened: bool,
    pub characteristics: u32,
    pub can_seek: bool,
    pub has_slow_seek: bool,
    pub is_live: bool,
    pub duration_seconds: f64,
    pub width: u32,
    pub height: u32,
    pub video_format: String,
    pub has_audio: bool,
    pub initial_video_frames: usize,
    pub initial_audio_samples: usize,
    pub initial_monotonic: bool,
    pub seeks: Vec<SeekStepReport>,
    pub failures: Vec<String>,
    pub passed: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct AvproSeekReport {
    pub label: String,
    pub target_seconds: f64,
    pub landed_seconds: Option<f64>,
    pub advanced_to_seconds: Option<f64>,
    pub latency_milliseconds: u64,
    pub waiting_events: usize,
    pub passed: bool,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct AvproSimulationReport {
    pub url: String,
    pub live: bool,
    pub duration_seconds: f64,
    pub width: u32,
    pub height: u32,
    pub has_video: bool,
    pub has_audio: bool,
    pub seekable_ranges: usize,
    pub initial_time_seconds: f64,
    pub advanced_time_seconds: f64,
    pub seeks: Vec<AvproSeekReport>,
    pub reload_passed: Option<bool>,
    pub reload_advanced_seconds: Option<f64>,
    pub media_error_code: Option<u16>,
    pub extended_error_hresult: Option<i32>,
    pub failures: Vec<String>,
    pub passed: bool,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct HttpTelemetrySnapshot {
    pub total_requests: usize,
    pub head_requests: usize,
    pub range_requests: usize,
    pub partial_content_responses: usize,
    pub recorded_paths: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct LocalScenarioReport {
    pub name: String,
    pub expected_pass: bool,
    pub observed_pass: bool,
    pub passed: bool,
    pub telemetry: HttpTelemetrySnapshot,
    pub detail: serde_json::Value,
    pub failures: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct LocalSuiteReport {
    pub scenarios: Vec<LocalScenarioReport>,
    pub passed: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ServerStackOptions {
    pub server_url: Option<String>,
    pub server_binary: Option<PathBuf>,
    pub probe_url: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ServerHealthReport {
    pub url: String,
    pub spawned: bool,
    pub status_code: Option<u16>,
    pub elapsed_milliseconds: u64,
    pub passed: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ServerStackReport {
    pub relay_port: u16,
    pub fixture_port: u16,
    pub relay_requests_total: u64,
    pub relay_bytes_total: u64,
    pub server_health: Option<ServerHealthReport>,
    pub scenarios: Vec<LocalScenarioReport>,
    pub passed: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct UnityOptions {
    pub url: String,
    pub min_height: Option<u32>,
    pub expected_duration_seconds: Option<f64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AvproOptions {
    pub url: String,
    pub min_height: Option<u32>,
    pub live: bool,
    pub expect_audio: bool,
}

impl UnitySimulationReport {
    pub fn empty(url: &str) -> Self {
        Self {
            url: url.to_owned(),
            opened: false,
            characteristics: 0,
            can_seek: false,
            has_slow_seek: false,
            is_live: false,
            duration_seconds: 0.0,
            width: 0,
            height: 0,
            video_format: String::new(),
            has_audio: false,
            initial_video_frames: 0,
            initial_audio_samples: 0,
            initial_monotonic: false,
            seeks: Vec::new(),
            failures: Vec::new(),
            passed: false,
        }
    }

    pub fn has_seek_rejection(&self) -> bool {
        self.opened
            && !self.passed
            && (!self.can_seek
                || self.has_slow_seek
                || self.duration_seconds <= 0.0
                || self.seeks.iter().any(|step| !step.passed))
    }
}

impl AvproSimulationReport {
    pub fn empty(url: &str, live: bool) -> Self {
        Self {
            url: url.to_owned(),
            live,
            duration_seconds: 0.0,
            width: 0,
            height: 0,
            has_video: false,
            has_audio: false,
            seekable_ranges: 0,
            initial_time_seconds: 0.0,
            advanced_time_seconds: 0.0,
            seeks: Vec::new(),
            reload_passed: None,
            reload_advanced_seconds: None,
            media_error_code: None,
            extended_error_hresult: None,
            failures: Vec::new(),
            passed: false,
        }
    }
}

pub fn duration_matches(actual: f64, expected: f64) -> bool {
    let tolerance = (expected * 0.1).max(2.0);
    (actual - expected).abs() <= tolerance
}

const UNITY_SEEK_BACKWARD_GOP_SECONDS: f64 = 8.0;
const UNITY_SEEK_FORWARD_TOLERANCE_SECONDS: f64 = 1.5;

pub fn seek_landed_within(target: f64, landed: f64, tolerance: f64) -> bool {
    (landed - target).abs() <= tolerance
}

pub fn validate_unity_seek_landing(
    target_seconds: f64,
    landed_seconds: f64,
    duration_seconds: f64,
) -> Result<(), String> {
    if !landed_seconds.is_finite() {
        return Err(format!(
            "seek to {target_seconds:.2}s produced non-finite landing timestamp"
        ));
    }
    if target_seconds <= 0.1 {
        if landed_seconds >= 1.0 {
            return Err(format!(
                "restart seek landed at {landed_seconds:.2}s instead of < 1.0s"
            ));
        }
        return Ok(());
    }

    let require_nonzero = target_seconds > (UNITY_SEEK_BACKWARD_GOP_SECONDS + 0.5)
        || (duration_seconds > 0.0 && duration_seconds <= 30.0 && target_seconds >= 2.5);
    if require_nonzero && landed_seconds <= 1.0 {
        return Err(format!(
            "seek to {target_seconds:.2}s reset near zero (landed at {landed_seconds:.2}s)"
        ));
    }

    let min_landed = target_seconds - UNITY_SEEK_BACKWARD_GOP_SECONDS;
    let max_landed = target_seconds + UNITY_SEEK_FORWARD_TOLERANCE_SECONDS;
    if landed_seconds < min_landed || landed_seconds > max_landed {
        return Err(format!(
            "seek to {target_seconds:.2}s landed at {landed_seconds:.2}s (outside -{UNITY_SEEK_BACKWARD_GOP_SECONDS:.1}s/+{UNITY_SEEK_FORWARD_TOLERANCE_SECONDS:.1}s keyframe window)"
        ));
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duration_tolerance_accepts_nearby_values_and_rejects_large_drift() {
        assert!(duration_matches(15.2, 15.0));
        assert!(duration_matches(13.5, 15.0));
        assert!(!duration_matches(0.0, 15.0));
        assert!(!duration_matches(25.0, 15.0));
    }

    #[test]
    fn seek_tolerance_rejects_reset_to_zero() {
        assert!(seek_landed_within(5.25, 4.9, 3.0));
        assert!(!seek_landed_within(5.25, 0.0, 3.0));
    }

    #[test]
    fn unity_seek_tolerance_handles_gop_keyframes_overshoot_and_zero_reset() {
        assert!(validate_unity_seek_landing(0.0, 0.0, 215.1).is_ok());
        assert!(validate_unity_seek_landing(0.0, 1.2, 215.1).is_err());

        assert!(validate_unity_seek_landing(75.29, 71.94, 215.1).is_ok());
        assert!(validate_unity_seek_landing(311.81, 308.31, 415.7).is_ok());
        assert!(validate_unity_seek_landing(310.82, 304.33, 888.09).is_ok());
        assert!(validate_unity_seek_landing(310.82, 302.0, 888.09).is_err());
        assert!(validate_unity_seek_landing(310.82, 0.0, 888.09).is_err());

        assert!(validate_unity_seek_landing(75.29, 78.0, 215.1).is_err());
        assert!(validate_unity_seek_landing(75.29, 0.0, 215.1).is_err());
        assert!(validate_unity_seek_landing(3.75, 0.0, 15.0).is_err());
        assert!(validate_unity_seek_landing(3.75, 2.0, 15.0).is_ok());
    }

    #[test]
    fn seek_rejection_requires_opened_stream() {
        let mut unopened = UnitySimulationReport::empty("http://127.0.0.1/missing.mp4");
        unopened.failures.push("HTTP 404".to_owned());
        assert!(!unopened.has_seek_rejection());

        let mut opened_unseekable = UnitySimulationReport::empty("http://127.0.0.1/unseekable.mp4");
        opened_unseekable.opened = true;
        opened_unseekable.failures.push("no CAN_SEEK".to_owned());
        assert!(opened_unseekable.has_seek_rejection());
    }
}
