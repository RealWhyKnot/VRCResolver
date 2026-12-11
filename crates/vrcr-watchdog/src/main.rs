fn main() {
    let build = vrcr_watchdog::app::BuildInformation::new(
        option_env!("VRCR_VERSION").unwrap_or(env!("CARGO_PKG_VERSION")),
        option_env!("VRCR_GIT_SHA"),
        option_env!("VRCR_BUILD_TIME"),
        option_env!("VRCR_CHANNEL"),
        env!("VRCR_RUSTC"),
    );
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    #[cfg(any(windows, target_os = "linux"))]
    std::process::exit(vrcr_watchdog::app::run(build, &arguments));
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = (build, arguments);
        use std::io::Write as _;

        let _ = writeln!(
            std::io::stderr(),
            "vrcresolver runs on Windows and Linux only."
        );
        std::process::exit(1);
    }
}
