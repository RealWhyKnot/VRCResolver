use std::process::ExitCode;

use vrcr_ytdlp::WRAPPER_MARKER;
use vrcr_ytdlp::shim::{Shim, ShimConfig, exec_og_without_runtime};

#[used]
static MARKER: [u8; WRAPPER_MARKER.len()] = WRAPPER_MARKER;

const VERSION: &str = match option_env!("VRCR_VERSION") {
    Some(value) => value,
    None => env!("CARGO_PKG_VERSION"),
};

fn main() -> ExitCode {
    let arguments: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|text| text.to_string_lossy().into_owned())
        .collect();
    let config = ShimConfig::from_env(VERSION);
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return exit_code(exec_og_without_runtime(&config, &arguments));
    };
    let mut shim = Shim::new(
        config,
        Box::new(std::io::stdout()),
        Box::new(std::io::stderr()),
    );
    let code = runtime.block_on(shim.run(&arguments));
    std::hint::black_box(&MARKER);
    exit_code(code)
}

fn exit_status_byte(code: i32) -> u8 {
    if code == 0 {
        return 0;
    }
    let byte = u8::try_from(code & 0xFF).unwrap_or(1);
    if byte == 0 { 1 } else { byte }
}

fn exit_code(code: i32) -> ExitCode {
    ExitCode::from(exit_status_byte(code))
}

#[cfg(test)]
mod tests {
    use super::exit_status_byte;

    #[test]
    fn non_zero_exit_codes_with_zero_low_byte_never_map_to_success() {
        assert_eq!(exit_status_byte(0), 0);
        assert_eq!(exit_status_byte(1), 1);
        assert_eq!(exit_status_byte(42), 42);
        assert_eq!(exit_status_byte(256), 1);
        assert_eq!(exit_status_byte(-256), 1);
        assert_eq!(
            exit_status_byte(i32::from_ne_bytes(0xC000_0100_u32.to_ne_bytes())),
            1
        );
    }
}
