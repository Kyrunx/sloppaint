//! Mobile (Android/iOS) entry-point stubs for Phase 0.
//!
//! Real mobile support (Android `Activity`/`SurfaceView` lifecycle, iOS
//! `UIApplication` integration) lands with the Phase 1 mobile work. Until
//! then these typed, non-panicking placeholders keep the shell crate
//! buildable and testable on every target.

use crate::AppError;

/// Placeholder for the Android entry point.
///
/// Always returns [`AppError::MobileUnsupported`] until Phase 1.
pub fn run_android() -> Result<(), AppError> {
    log::warn!("run_android called: mobile support is a Phase 0 stub");
    Err(AppError::MobileUnsupported)
}

/// Placeholder for the iOS entry point.
///
/// Always returns [`AppError::MobileUnsupported`] until Phase 1.
pub fn run_ios() -> Result<(), AppError> {
    log::warn!("run_ios called: mobile support is a Phase 0 stub");
    Err(AppError::MobileUnsupported)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stubs_return_typed_error() {
        assert!(matches!(run_android(), Err(AppError::MobileUnsupported)));
        assert!(matches!(run_ios(), Err(AppError::MobileUnsupported)));
    }
}
