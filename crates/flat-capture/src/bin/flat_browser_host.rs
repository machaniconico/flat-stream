fn main() {
    if flat_capture::browser_host::serve().is_err() {
        std::process::exit(1);
    }
}
