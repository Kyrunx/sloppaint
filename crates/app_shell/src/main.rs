//! Binary entry point: initializes logging and runs the desktop shell.

fn main() {
    env_logger::Builder::from_env(
        env_logger::Env::default().default_filter_or("info,app_shell=debug"),
    )
    .init();

    if let Err(err) = app_shell::run_desktop() {
        eprintln!("fatal: {err}");
        std::process::exit(1);
    }
}
