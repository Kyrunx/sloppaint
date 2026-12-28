//! iOS / iPadOS entry point and C FFI bridge.

use crate::AppError;
#[cfg(target_os = "ios")]
use crate::run_desktop;

pub fn run_ios() -> Result<(), AppError> {
    #[cfg(target_os = "ios")]
    {
        let event_loop = winit::event_loop::EventLoop::new()?;
        let mut app = crate::App::new();
        event_loop.run_app(&mut app)?;
        Ok(())
    }
    #[cfg(not(target_os = "ios"))]
    {
        log::warn!("run_ios called on non-iOS platform");
        Err(AppError::MobileUnsupported)
    }
}

/// C-ABI entry point invoked by the Swift `AppShellFFI` wrapper
/// (`ios/Sources/SlopPaintApp/SlopPaintApp.swift`).
#[cfg(target_os = "ios")]
#[unsafe(no_mangle)]
pub extern "C" fn sloppaint_ios_main() -> i32 {
    let _ = env_logger::Builder::from_env(
        env_logger::Env::default().default_filter_or("info,app_shell=debug"),
    )
    .try_init();
    match run_ios() {
        Ok(()) => 0,
        Err(err) => {
            log::error!("iOS shell failed: {err}");
            1
        }
    }
}
