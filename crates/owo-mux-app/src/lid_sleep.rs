//! Battery lid-close sleep override for Keep Alive (`#351`).
//!
//! On AC, `MacOsPowerAssertion` holds `PreventSystemSleep`. On battery, macOS ignores every
//! assertion for clamshell sleep, so the only lever is the root-only `pmset -a disablesleep 1`.
//! One admin prompt flips it and starts a root watchdog that flips it back once the marker
//! file disappears or the OwO pid exits, so restoring never depends on a clean shutdown.

use std::io::ErrorKind;
use std::path::Path;
use std::process::Command;

use owo_mux_core::{CoreError, Host, PowerSource, Session, SessionStatus};

/// Battery percentage below which the override is dropped so a closed lid cannot drain the Mac flat.
pub(crate) const LID_SLEEP_MIN_BATTERY_PERCENT: u8 = 20;

/// Marker file name under `~/Library/Application Support/owo/mux/` written while OwO owns `disablesleep`.
pub(crate) const LID_SLEEP_MARKER_FILE_NAME: &str = "lid-sleep-disabled.marker";

/// Upper bound for the watchdog to notice a removed marker (`sleep 2` poll plus slack).
pub(crate) const LID_SLEEP_WATCHDOG_GRACE: std::time::Duration = std::time::Duration::from_secs(3);

/// Dedupe key for the single Micro-Approval toast.
pub(crate) const LID_SLEEP_APPROVAL_DEDUPE_KEY: &str = "keep-alive-lid-sleep-approval";

/// Root watchdog loop: `$1` is the OwO pid, `$2` the marker path; restores sleep when either goes away.
// shortcut: a reused pid after a crash keeps sleep off until that process exits; check the process start time if it ever bites.
const WATCHDOG_SCRIPT: &str = "while /bin/kill -0 \"$1\" 2>/dev/null && [ -e \"$2\" ]; do /bin/sleep 2; done; /usr/bin/pmset -a disablesleep 0";

const PMSET: &str = "/usr/bin/pmset";
const OSASCRIPT: &str = "/usr/bin/osascript";

/// Where the battery override stands for this app run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum LidSleepState {
    /// Override not wanted, or not yet asked for.
    #[default]
    Off,
    /// Micro-Approval toast is pending a click.
    AwaitingApproval,
    /// Admin prompt is running off the main thread.
    Engaging,
    /// OwO flipped `disablesleep` to 1 and owns the restore.
    Engaged,
    /// `SleepDisabled` was already 1 before OwO touched it; never revert it.
    AlreadyDisabled,
    /// User cancelled or the prompt failed; don't re-ask until conditions reset.
    Declined,
}

impl LidSleepState {
    /// Returns `true` while a closed lid on battery keeps the Mac awake.
    pub(crate) const fn lid_sleep_disabled(self) -> bool {
        matches!(self, Self::Engaged | Self::AlreadyDisabled)
    }
}

/// Live facts the override depends on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct LidSleepInputs {
    pub keep_alive_enabled: bool,
    pub source: PowerSource,
    pub live_local_sessions: usize,
    pub battery_percent: Option<u8>,
}

/// Side effect the shell runs after `reconcile_lid_sleep`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LidSleepAction {
    None,
    RequestApproval,
    WithdrawApproval,
    Release,
}

/// Pure transition table for the battery override.
///
/// Asks only on battery; once engaged it stays through AC swaps and drops on Keep Alive off,
/// the last live local Session ending, or the battery falling below 20%.
pub(crate) fn reconcile_lid_sleep(
    state: LidSleepState,
    inputs: LidSleepInputs,
) -> (LidSleepState, LidSleepAction) {
    let battery_ok = inputs
        .battery_percent
        .is_none_or(|percent| percent >= LID_SLEEP_MIN_BATTERY_PERCENT);
    let needed = inputs.keep_alive_enabled && inputs.live_local_sessions > 0 && battery_ok;
    let ask = needed && inputs.source == PowerSource::Battery;
    match state {
        LidSleepState::Off if ask => (
            LidSleepState::AwaitingApproval,
            LidSleepAction::RequestApproval,
        ),
        LidSleepState::AwaitingApproval if !ask => {
            (LidSleepState::Off, LidSleepAction::WithdrawApproval)
        }
        LidSleepState::Engaged if !needed => (LidSleepState::Off, LidSleepAction::Release),
        LidSleepState::AlreadyDisabled | LidSleepState::Declined if !ask => {
            (LidSleepState::Off, LidSleepAction::None)
        }
        unchanged => (unchanged, LidSleepAction::None),
    }
}

/// Counts Running / NeedsAttention Sessions on Hosts that sleep with the lid (local, not lid-safe);
/// webview Sessions run no work, so they never count.
pub(crate) fn count_live_local_sessions(hosts: &[Host], sessions: &[Session]) -> usize {
    sessions
        .iter()
        .filter(|session| !session.is_webview())
        .filter(|session| {
            matches!(
                session.status,
                SessionStatus::Running | SessionStatus::NeedsAttention
            )
        })
        .filter(|session| {
            hosts
                .iter()
                .any(|host| host.id == session.host_id && !host.is_lid_safe)
        })
        .count()
}

/// Port seam over `pmset` reads and the admin-authorized `disablesleep` writes.
pub(crate) trait SleepOverride {
    /// Reads `SleepDisabled` from `pmset -g`.
    fn sleep_disabled(&self) -> Result<bool, CoreError>;
    /// Reads the internal battery percentage, `None` when the Mac has no battery.
    fn battery_percent(&self) -> Result<Option<u8>, CoreError>;
    /// Admin prompt: sets `disablesleep 1` and starts the root watchdog keyed on `marker`.
    fn disable_sleep_until_released(&mut self, marker: &Path) -> Result<(), CoreError>;
    /// Admin prompt: sets `disablesleep 0` (stale marker recovery only).
    fn restore_sleep(&mut self) -> Result<(), CoreError>;
}

/// Result of an approved engage attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EngageOutcome {
    Engaged,
    AlreadyDisabled,
}

/// Disables lid sleep unless the user already had it disabled; writes the marker before the prompt
/// so the watchdog never starts without it, and removes it again if the prompt fails.
pub(crate) fn engage_lid_sleep_override<S: SleepOverride>(
    port: &mut S,
    marker: &Path,
) -> Result<EngageOutcome, CoreError> {
    if port.sleep_disabled()? {
        return Ok(EngageOutcome::AlreadyDisabled);
    }
    owo_mux_core::write_text_file_atomic(marker, &std::process::id().to_string())
        .map_err(|(context, err)| io_error(&context, marker, &err))?;
    if let Err(err) = port.disable_sleep_until_released(marker) {
        if let Err(cleanup) = remove_marker(marker) {
            eprintln!("owo-mux failed to remove lid sleep marker after failed prompt: {cleanup}");
        }
        return Err(err);
    }
    Ok(EngageOutcome::Engaged)
}

/// Releases an engaged override: deleting the marker makes the root watchdog restore sleep.
pub(crate) fn release_lid_sleep_override(marker: &Path) -> Result<(), CoreError> {
    remove_marker(marker)
}

/// Launch-time cleanup for a marker left by a crash or reboot that killed the watchdog.
///
/// Returns `true` when a marker was found. Restores sleep only while it is still disabled.
pub(crate) fn recover_stale_lid_sleep_marker<S: SleepOverride>(
    port: &mut S,
    marker: &Path,
) -> Result<bool, CoreError> {
    let found_marker = match probe_regular_marker(marker)? {
        true => Some(marker.to_path_buf()),
        false => match owo_mux_core::legacy_app_support_fallback_path(marker) {
            Some(legacy) if probe_regular_marker(&legacy)? => Some(legacy),
            _ => None,
        },
    };
    let Some(active_marker) = found_marker else {
        return Ok(false);
    };
    if port.sleep_disabled()? {
        port.restore_sleep()?;
    }
    remove_marker(&active_marker)?;
    Ok(true)
}

fn probe_regular_marker(marker: &Path) -> Result<bool, CoreError> {
    match std::fs::symlink_metadata(marker) {
        Ok(meta) if meta.file_type().is_symlink() || !meta.file_type().is_file() => Err(io_error(
            "probe marker",
            marker,
            &std::io::Error::new(
                ErrorKind::InvalidInput,
                "lid sleep marker must be a regular file, not a symlink",
            ),
        )),
        Ok(_) => Ok(true),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(false),
        Err(err) => Err(io_error("probe marker", marker, &err)),
    }
}

fn remove_marker(marker: &Path) -> Result<(), CoreError> {
    match std::fs::remove_file(marker) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
        Err(err) => Err(io_error("remove marker", marker, &err)),
    }
}

fn io_error(context: &str, marker: &Path, err: &std::io::Error) -> CoreError {
    CoreError::backend(
        "lid_sleep_override",
        format!("{context} {}: {err}", marker.display()),
    )
}

/// Parses `SleepDisabled` from `pmset -g` output; a missing line means sleep is enabled.
pub(crate) fn parse_sleep_disabled(pmset_g: &str) -> bool {
    pmset_g
        .lines()
        .filter_map(|line| line.trim().strip_prefix("SleepDisabled"))
        .any(|value| value.trim() == "1")
}

/// Parses the first `NN%` from `pmset -g batt` output.
pub(crate) fn parse_battery_percent(pmset_batt: &str) -> Option<u8> {
    pmset_batt.lines().find_map(|line| {
        let (before, _) = line.split_once('%')?;
        before
            .rsplit(|c: char| !c.is_ascii_digit())
            .next()?
            .parse()
            .ok()
    })
}

/// Quotes `text` as one POSIX shell word.
fn shell_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

/// Escapes `text` for an AppleScript double-quoted string literal.
fn applescript_quote(text: &str) -> String {
    format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
}

/// Builds the `osascript` source that disables sleep and detaches the root watchdog.
pub(crate) fn disable_sleep_applescript(pid: u32, marker: &Path) -> String {
    let shell = format!(
        "{PMSET} -a disablesleep 1 && {{ /usr/bin/nohup /bin/sh -c {} owo-lid-watchdog {pid} {} </dev/null >/dev/null 2>&1 & }}",
        shell_quote(WATCHDOG_SCRIPT),
        shell_quote(&marker.to_string_lossy()),
    );
    format!(
        "do shell script {} with prompt {} with administrator privileges",
        applescript_quote(&shell),
        applescript_quote(
            "OwO Mux Keep Alive wants to keep your Mac awake with the lid closed on battery."
        ),
    )
}

/// Builds the `osascript` source that restores sleep after a stale marker.
pub(crate) fn restore_sleep_applescript() -> String {
    format!(
        "do shell script {} with prompt {} with administrator privileges",
        applescript_quote(&format!("{PMSET} -a disablesleep 0")),
        applescript_quote(
            "OwO Mux is restoring lid-close sleep that a previous run left disabled."
        ),
    )
}

/// Live `SleepOverride` backed by `/usr/bin/pmset` and `/usr/bin/osascript`.
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct LiveSleepOverride;

impl LiveSleepOverride {
    fn run(program: &str, args: &[&str], context: &str) -> Result<String, CoreError> {
        let output = Command::new(program)
            .args(args)
            .output()
            .map_err(|err| CoreError::backend(context, format!("spawn {program}: {err}")))?;
        if !output.status.success() {
            return Err(CoreError::backend(
                context,
                String::from_utf8_lossy(&output.stderr).trim().to_string(),
            ));
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }
}

impl SleepOverride for LiveSleepOverride {
    fn sleep_disabled(&self) -> Result<bool, CoreError> {
        Self::run(PMSET, &["-g"], "pmset -g").map(|out| parse_sleep_disabled(&out))
    }

    fn battery_percent(&self) -> Result<Option<u8>, CoreError> {
        Self::run(PMSET, &["-g", "batt"], "pmset -g batt").map(|out| parse_battery_percent(&out))
    }

    fn disable_sleep_until_released(&mut self, marker: &Path) -> Result<(), CoreError> {
        let script = disable_sleep_applescript(std::process::id(), marker);
        Self::run(OSASCRIPT, &["-e", &script], "disable lid sleep").map(|_| ())
    }

    fn restore_sleep(&mut self) -> Result<(), CoreError> {
        Self::run(
            OSASCRIPT,
            &["-e", &restore_sleep_applescript()],
            "restore lid sleep",
        )
        .map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use owo_mux_core::{BuddyId, DetectedAgentKind, HostId, SessionId, SessionTelemetry};

    use super::*;

    #[derive(Default)]
    struct FakeSleepOverride {
        sleep_disabled: bool,
        fail_disable: Option<&'static str>,
        disable_calls: usize,
        restore_calls: usize,
        marker_present_during_prompt: bool,
    }

    impl SleepOverride for FakeSleepOverride {
        fn sleep_disabled(&self) -> Result<bool, CoreError> {
            Ok(self.sleep_disabled)
        }
        fn battery_percent(&self) -> Result<Option<u8>, CoreError> {
            Ok(Some(80))
        }
        fn disable_sleep_until_released(&mut self, marker: &Path) -> Result<(), CoreError> {
            self.disable_calls += 1;
            self.marker_present_during_prompt = marker.exists();
            if let Some(message) = self.fail_disable {
                return Err(CoreError::backend("disable lid sleep", message));
            }
            self.sleep_disabled = true;
            Ok(())
        }
        fn restore_sleep(&mut self) -> Result<(), CoreError> {
            self.restore_calls += 1;
            self.sleep_disabled = false;
            Ok(())
        }
    }

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Result<Self, CoreError> {
            let dir =
                std::env::temp_dir().join(format!("owo-lid-sleep-{name}-{}", std::process::id()));
            std::fs::create_dir_all(&dir)
                .map_err(|err| CoreError::backend("tempdir", err.to_string()))?;
            Ok(Self(dir))
        }
        fn marker(&self) -> PathBuf {
            self.0.join(LID_SLEEP_MARKER_FILE_NAME)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            if let Err(err) = std::fs::remove_dir_all(&self.0) {
                eprintln!("failed to remove test dir: {err}");
            }
        }
    }

    fn inputs(source: PowerSource, sessions: usize, percent: Option<u8>) -> LidSleepInputs {
        LidSleepInputs {
            keep_alive_enabled: true,
            source,
            live_local_sessions: sessions,
            battery_percent: percent,
        }
    }

    #[test]
    fn ac_never_asks_for_override_battery_asks_once() {
        let ac = inputs(PowerSource::Ac, 1, Some(90));
        assert_eq!(
            reconcile_lid_sleep(LidSleepState::Off, ac),
            (LidSleepState::Off, LidSleepAction::None)
        );
        let battery = inputs(PowerSource::Battery, 1, Some(90));
        assert_eq!(
            reconcile_lid_sleep(LidSleepState::Off, battery),
            (
                LidSleepState::AwaitingApproval,
                LidSleepAction::RequestApproval
            )
        );
        assert_eq!(
            reconcile_lid_sleep(LidSleepState::AwaitingApproval, battery),
            (LidSleepState::AwaitingApproval, LidSleepAction::None)
        );
        assert_eq!(
            reconcile_lid_sleep(LidSleepState::AwaitingApproval, ac),
            (LidSleepState::Off, LidSleepAction::WithdrawApproval)
        );
    }

    #[test]
    fn engaged_override_releases_on_keep_alive_off_last_session_and_low_battery() {
        let held = inputs(PowerSource::Battery, 2, Some(50));
        assert_eq!(
            reconcile_lid_sleep(LidSleepState::Engaged, held),
            (LidSleepState::Engaged, LidSleepAction::None)
        );
        assert_eq!(
            reconcile_lid_sleep(LidSleepState::Engaged, inputs(PowerSource::Ac, 2, Some(50))),
            (LidSleepState::Engaged, LidSleepAction::None),
            "plugging in keeps the override so unplugging again needs no new prompt"
        );
        let released = (LidSleepState::Off, LidSleepAction::Release);
        let keep_alive_off = LidSleepInputs {
            keep_alive_enabled: false,
            ..held
        };
        assert_eq!(
            reconcile_lid_sleep(LidSleepState::Engaged, keep_alive_off),
            released
        );
        assert_eq!(
            reconcile_lid_sleep(
                LidSleepState::Engaged,
                inputs(PowerSource::Battery, 0, Some(50))
            ),
            released
        );
        assert_eq!(
            reconcile_lid_sleep(
                LidSleepState::Engaged,
                inputs(PowerSource::Battery, 2, Some(19))
            ),
            released
        );
        assert_eq!(
            reconcile_lid_sleep(
                LidSleepState::Engaged,
                inputs(PowerSource::Battery, 2, Some(20))
            ),
            (LidSleepState::Engaged, LidSleepAction::None)
        );
        assert_eq!(
            reconcile_lid_sleep(
                LidSleepState::Off,
                inputs(PowerSource::Battery, 2, Some(10))
            ),
            (LidSleepState::Off, LidSleepAction::None),
            "never asks below 20%"
        );
    }

    #[test]
    fn declined_and_preexisting_reset_only_when_no_longer_asked() {
        let battery = inputs(PowerSource::Battery, 1, None);
        for state in [LidSleepState::Declined, LidSleepState::AlreadyDisabled] {
            assert_eq!(
                reconcile_lid_sleep(state, battery),
                (state, LidSleepAction::None)
            );
            assert_eq!(
                reconcile_lid_sleep(state, inputs(PowerSource::Ac, 1, None)),
                (LidSleepState::Off, LidSleepAction::None),
                "never Release a setting OwO did not flip"
            );
        }
        assert_eq!(
            reconcile_lid_sleep(LidSleepState::Engaging, inputs(PowerSource::Ac, 0, None)),
            (LidSleepState::Engaging, LidSleepAction::None)
        );
    }

    #[test]
    fn live_local_sessions_skip_lid_safe_hosts_and_idle_sessions() {
        let local = Host::local(HostId::new("local"), "Local");
        let remote = Host::remote_ssh(HostId::new("box"), "Box", "box");
        let session = |id, host: &str, status| Session {
            id: SessionId::new(id),
            title: "s".into(),
            host_id: HostId::new(host),
            working_directory: None,
            status,
            indicator: owo_mux_core::SessionIndicator::None,
            share_mode: owo_mux_core::SessionShareMode::None,
            error_message: None,
            buddy_id: BuddyId::new(id),
            linked_ticket_id: None,
            unread_attention: false,
            telemetry: SessionTelemetry::default(),
            detected_agent: DetectedAgentKind::Shell,
            agent_session_id: None,
            agent_profile: None,
            folder_id: None,
            external_app: None,
            adopted_prior_title: None,
            webview: None,
            built_in_webview: None,
            user_named: false,
            is_helper: false,
            pty_exited: false,
        };
        let sessions = [
            session(1, "local", SessionStatus::Running),
            session(2, "local", SessionStatus::NeedsAttention),
            session(3, "local", SessionStatus::Stopped),
            session(4, "box", SessionStatus::Running),
            Session {
                webview: Some(owo_mux_core::OwOUiWebViewTarget {
                    surface: owo_mux_core::OwOUiSurface::Mux,
                    path: None,
                }),
                ..session(5, "local", SessionStatus::Running)
            },
        ];
        assert_eq!(count_live_local_sessions(&[local, remote], &sessions), 2);
    }

    #[test]
    fn engage_writes_marker_before_prompt_and_release_removes_it() -> Result<(), CoreError> {
        let dir = TempDir::new("engage")?;
        let marker = dir.marker();
        let mut port = FakeSleepOverride::default();
        assert_eq!(
            engage_lid_sleep_override(&mut port, &marker)?,
            EngageOutcome::Engaged
        );
        assert!(port.marker_present_during_prompt);
        assert!(marker.exists());
        release_lid_sleep_override(&marker)?;
        assert!(!marker.exists());
        release_lid_sleep_override(&marker)?;
        Ok(())
    }

    #[test]
    fn preexisting_sleep_disabled_is_never_touched() -> Result<(), CoreError> {
        let dir = TempDir::new("preexisting")?;
        let marker = dir.marker();
        let mut port = FakeSleepOverride {
            sleep_disabled: true,
            ..FakeSleepOverride::default()
        };
        assert_eq!(
            engage_lid_sleep_override(&mut port, &marker)?,
            EngageOutcome::AlreadyDisabled
        );
        assert_eq!(port.disable_calls, 0);
        assert!(
            !marker.exists(),
            "no marker means launch recovery never reverts it"
        );
        assert!(!recover_stale_lid_sleep_marker(&mut port, &marker)?);
        assert_eq!(port.restore_calls, 0);
        assert!(port.sleep_disabled);
        Ok(())
    }

    #[test]
    fn cancelled_prompt_errors_and_leaves_no_marker() -> Result<(), CoreError> {
        let dir = TempDir::new("cancel")?;
        let marker = dir.marker();
        let mut port = FakeSleepOverride {
            fail_disable: Some("User canceled. (-128)"),
            ..FakeSleepOverride::default()
        };
        let result = engage_lid_sleep_override(&mut port, &marker);
        assert!(matches!(result, Err(CoreError::BackendFailure { .. })));
        assert!(!marker.exists());
        assert!(!port.sleep_disabled);
        Ok(())
    }

    #[test]
    fn stale_marker_on_launch_restores_only_while_still_disabled() -> Result<(), CoreError> {
        let dir = TempDir::new("stale")?;
        let marker = dir.marker();
        std::fs::write(&marker, "1").map_err(|err| CoreError::backend("write", err.to_string()))?;
        let mut still_disabled = FakeSleepOverride {
            sleep_disabled: true,
            ..FakeSleepOverride::default()
        };
        assert!(recover_stale_lid_sleep_marker(
            &mut still_disabled,
            &marker
        )?);
        assert_eq!(still_disabled.restore_calls, 1);
        assert!(!still_disabled.sleep_disabled);
        assert!(!marker.exists());

        std::fs::write(&marker, "1").map_err(|err| CoreError::backend("write", err.to_string()))?;
        let mut watchdog_already_restored = FakeSleepOverride::default();
        assert!(recover_stale_lid_sleep_marker(
            &mut watchdog_already_restored,
            &marker
        )?);
        assert_eq!(watchdog_already_restored.restore_calls, 0);
        assert!(!marker.exists());
        Ok(())
    }

    #[test]
    fn parses_pmset_sleep_disabled_and_battery_percent() {
        let pmset_g = "System-wide power settings:\n SleepDisabled\t\t1\nCurrently in use:\n standby              1\n";
        assert!(parse_sleep_disabled(pmset_g));
        assert!(!parse_sleep_disabled(" SleepDisabled\t\t0\n"));
        assert!(!parse_sleep_disabled("Currently in use:\n sleep 1\n"));
        let batt = "Now drawing from 'Battery Power'\n -InternalBattery-0 (id=1234)\t87%; discharging; 5:12 remaining present: true\n";
        assert_eq!(parse_battery_percent(batt), Some(87));
        assert_eq!(parse_battery_percent("Now drawing from 'AC Power'\n"), None);
    }

    #[test]
    fn applescript_quotes_marker_path_for_shell_and_applescript() {
        let marker = Path::new("/Users/me/Library/Application Support/owo-mux/it's \"x\".marker");
        let script = disable_sleep_applescript(4242, marker);
        assert!(script.starts_with("do shell script \"/usr/bin/pmset -a disablesleep 1 && "));
        assert!(script.ends_with("with administrator privileges"));
        assert!(script.contains(" owo-lid-watchdog 4242 "));
        assert!(script.contains(
            "'/Users/me/Library/Application Support/owo-mux/it'\\\\''s \\\"x\\\".marker'"
        ));
        assert!(script.contains("/usr/bin/pmset -a disablesleep 0"));
        // Only the watchdog is backgrounded, so `do shell script` returns at once and a failed pmset fails the prompt.
        assert!(script.contains(" && { /usr/bin/nohup "));
        assert!(script.contains("</dev/null >/dev/null 2>&1 & }\""));
        assert!(
            restore_sleep_applescript()
                .starts_with("do shell script \"/usr/bin/pmset -a disablesleep 0\"")
        );
    }
}
