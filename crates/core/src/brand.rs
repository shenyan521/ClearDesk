//! ClearDesk identity constants and environment helpers.

use std::env::VarError;
use std::ffi::OsString;

pub const NAME: &str = "ClearDesk";

/// Existing internal knobs may use upstream spelling; only `CLEARDESK_*` is read.
fn environment_name(name: &str) -> String {
    name.strip_prefix("PECOFENCE_")
        .map(|suffix| format!("CLEARDESK_{suffix}"))
        .unwrap_or_else(|| name.to_string())
}

pub fn var_os(name: &str) -> Option<OsString> {
    std::env::var_os(environment_name(name))
}

pub fn var(name: &str) -> Result<String, VarError> {
    var_os(name)
        .ok_or(VarError::NotPresent)?
        .into_string()
        .map_err(VarError::NotUnicode)
}

pub fn instance_mutex_names(instance: Option<&str>) -> [String; 2] {
    let suffix = instance_suffix(instance);
    [
        format!(r"Local\ClearDesk.SingleInstance{suffix}"),
        format!(r"Local\ClearDesk.RecoveryOwner{suffix}"),
    ]
}

pub fn ipc_pipe_name(user_sid: &str, instance: Option<&str>) -> String {
    format!(
        r"\\.\pipe\ClearDesk.{user_sid}{}",
        instance_suffix(instance)
    )
}

pub const LOG: &str = "";
pub const PREVIOUS_LOG: &str = ".prev";

pub fn log_file_name(instance: Option<&str>, suffix: &str) -> String {
    format!("cleardesk{}{suffix}.log", instance_suffix(instance))
}

fn instance_suffix(instance: Option<&str>) -> String {
    instance
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| format!(".{value}"))
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upstream_environment_is_never_read() {
        assert_eq!(environment_name("PECOFENCE_INSTANCE"), "CLEARDESK_INSTANCE");
        assert_eq!(
            environment_name("PECOFENCE_NO_GPU_TRIM"),
            "CLEARDESK_NO_GPU_TRIM"
        );
        assert_eq!(environment_name("CLEARDESK_INSTANCE"), "CLEARDESK_INSTANCE");
    }

    #[test]
    fn identities_are_independent_and_normalized() {
        let names = instance_mutex_names(Some(" test "));
        assert_eq!(names[0], r"Local\ClearDesk.SingleInstance.test");
        assert_eq!(instance_mutex_names(None), instance_mutex_names(Some(" ")));
        assert_eq!(
            ipc_pipe_name("SID", Some("test")),
            r"\\.\pipe\ClearDesk.SID.test"
        );
        assert_eq!(
            log_file_name(Some("test"), PREVIOUS_LOG),
            "cleardesk.test.prev.log"
        );
    }
}
