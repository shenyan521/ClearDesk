//! The installation directory selects one data location for every launch entry point.

use std::path::{Path, PathBuf};

pub const INSTALLED_MARKER: &str = "cleardesk-installed";
pub fn directory(executable_dir: &Path, profile: &Path) -> PathBuf {
    if executable_dir.join(INSTALLED_MARKER).is_file() {
        executable_dir.join("data")
    } else {
        profile.join(crate::brand::NAME)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn double_click_autostart_and_update_share_the_saved_layout() {
        let root = std::env::temp_dir().join(format!("cleardesk-storage-{}", uuid::Uuid::new_v4()));
        let profile = root.join("profile");
        std::fs::create_dir_all(root.join("config")).unwrap();
        std::fs::write(root.join("config/config.json"), "{}").unwrap();
        assert_eq!(directory(&root, &profile), profile.join(crate::brand::NAME));
        std::fs::write(root.join(INSTALLED_MARKER), "1").unwrap();
        assert_eq!(directory(&root, &profile), root.join("data"));
        std::fs::remove_dir_all(root).unwrap();
    }
}
