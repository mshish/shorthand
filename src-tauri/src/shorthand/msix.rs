//! Whether Shorthand is running from an MSIX package, which is how the
//! Microsoft Store build ships (`.github/workflows/msix.yml`).
//!
//! A packaged install is updated by the Store, and Store policy does not allow
//! an app to update itself any other way, so a packaged process must not run
//! the Tauri updater. The same binaries go into the MSI, NSIS and MSIX builds,
//! so this is decided at runtime from the process's package identity rather
//! than at build time.

/// True when this process has MSIX package identity.
pub fn has_package_identity() -> bool {
    imp()
}

#[cfg(windows)]
fn imp() -> bool {
    use std::sync::OnceLock;

    // kernel32 has exported this since Windows 8. Declared here rather than
    // through the `windows` crate so the crate needs no extra feature for one call.
    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentPackageFullName(length: *mut u32, name: *mut u16) -> i32;
    }
    const APPMODEL_ERROR_NO_PACKAGE: i32 = 15700;

    static PACKAGED: OnceLock<bool> = OnceLock::new();
    *PACKAGED.get_or_init(|| {
        let mut length = 0u32;
        // With a zero-length buffer a packaged process gets
        // ERROR_INSUFFICIENT_BUFFER; an unpackaged one gets
        // APPMODEL_ERROR_NO_PACKAGE.
        let rc = unsafe { GetCurrentPackageFullName(&mut length, std::ptr::null_mut()) };
        rc != APPMODEL_ERROR_NO_PACKAGE
    })
}

#[cfg(not(windows))]
fn imp() -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_process_is_not_packaged() {
        // cargo test runs an unpackaged binary on every platform.
        assert!(!has_package_identity());
    }
}
