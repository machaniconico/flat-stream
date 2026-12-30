#![forbid(unsafe_code)]
fn main() -> std::process::ExitCode {
    flat_capture::texture_share::run_game_capture_helper().into()
}
