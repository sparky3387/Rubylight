#![windows_subsystem = "windows"]
//! Windowed launcher entrypoint that starts the Rubylight host and reports startup errors.
fn main() {
    if let Err(error) = butterpollo_win_io::launcher::run() {
        butterpollo_win_io::launcher::show_error(&format!("{error:#}"));
    }
}
