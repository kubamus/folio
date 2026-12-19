//! COM apartment handling shared by the Shell integrations.

use ::windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};

/// Keeps COM initialized on the current thread. Shell APIs need an
/// apartment, and Folio's worker threads do not create one themselves.
pub(super) struct ComApartment {
    owns_initialization: bool,
}

impl ComApartment {
    pub(super) fn enter() -> Self {
        // S_OK and S_FALSE both count a reference that must be released. A thread
        // that already chose another apartment model reports an error instead and
        // can keep using COM without being touched.
        let result = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        Self {
            owns_initialization: result.is_ok(),
        }
    }
}

impl Drop for ComApartment {
    fn drop(&mut self) {
        if self.owns_initialization {
            // Pairs with the successful CoInitializeEx in `enter`.
            unsafe { CoUninitialize() };
        }
    }
}
