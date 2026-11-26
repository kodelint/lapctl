//! `lapctl` binary entrypoint.

fn main() {
    lapctl_cli::install_panic_hook();
    let code = lapctl_cli::run_cli();
    std::process::exit(code);
}
