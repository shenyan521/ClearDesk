#![forbid(unsafe_code)]

use clipboardx_model::PlatformError;

/// Embedded in ClearDesk: ClearDesk owns startup registration; ClipboardX never writes
/// a second auto-launch entry.
pub fn sync_launch_at_startup(_enabled: bool) -> Result<(), PlatformError> {
    Ok(())
}
