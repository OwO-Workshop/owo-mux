use std::process::Command;

use owo_mux_app::MacOsPowerAssertion;
use owo_mux_core::{
    CoreError, KeepAliveController, PowerAssertion, PowerAssertionHandle, PowerSource,
};

fn read_pmset_assertions() -> Result<String, CoreError> {
    let output = Command::new("/usr/bin/pmset")
        .args(["-g", "assertions"])
        .output()
        .map_err(|err| CoreError::backend("pmset", err.to_string()))?;
    if !output.status.success() {
        return Err(CoreError::backend(
            "pmset",
            format!("pmset exited with status {}", output.status),
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

#[test]
fn macos_power_assertion_acquires_visible_pmset_assertion_and_releases_cleanly()
-> Result<(), CoreError> {
    let mut provider = MacOsPowerAssertion::new();

    // Reject empty reason and unknown handle with exact errors and unchanged state (PROG-006, PROG-019).
    assert_eq!(
        provider.acquire_idle_sleep_assertion("   "),
        Err(CoreError::BackendFailure {
            context: "acquire_idle_sleep_assertion".into(),
            message: "assertion reason cannot be empty".into(),
        })
    );
    assert_eq!(provider.active_handle_count(), 0);

    let bogus = PowerAssertionHandle::new(u32::MAX);
    assert_eq!(
        provider.release_assertion(bogus),
        Err(CoreError::BackendFailure {
            context: "release_assertion".into(),
            message: format!("unknown power assertion handle {}", u32::MAX),
        })
    );
    assert_eq!(provider.active_handle_count(), 0);

    let unique_reason = format!(
        "owo-mux integration test acquire/release pid={}",
        std::process::id()
    );
    let handle = provider.acquire_idle_sleep_assertion(&unique_reason)?;
    assert_eq!(provider.active_handle_count(), 1);

    let assertions_while_active = read_pmset_assertions()?;
    assert!(
        assertions_while_active.contains("PreventUserIdleSystemSleep")
            && assertions_while_active.contains(&unique_reason),
        "expected pmset assertions to include active PreventUserIdleSystemSleep with reason {unique_reason:?}, got:\n{assertions_while_active}"
    );
    for assertion_type in ["PreventUserIdleSystemSleep", "PreventSystemSleep"] {
        assert!(
            assertions_while_active.lines().any(|line| {
                line.contains(&format!(" {assertion_type} ")) && line.contains(&unique_reason)
            }),
            "#351: Keep Alive must hold {assertion_type} (AC lid-close) with reason {unique_reason:?}, got:\n{assertions_while_active}"
        );
    }

    provider.release_assertion(handle)?;
    assert_eq!(provider.active_handle_count(), 0);

    let assertions_after_release = read_pmset_assertions()?;
    assert!(
        !assertions_after_release.contains(&unique_reason),
        "expected pmset assertions not to contain released reason {unique_reason:?}, got:\n{assertions_after_release}"
    );

    Ok(())
}

#[test]
fn keep_alive_controller_releases_real_macos_assertion_on_drop() -> Result<(), CoreError> {
    let unique_reason = format!(
        "owo-mux integration test drop-raii pid={}",
        std::process::id()
    );

    {
        let mut controller =
            KeepAliveController::with_reason(MacOsPowerAssertion::new(), unique_reason.clone());
        let state = controller.enable()?;
        assert!(state.enabled);

        let assertions_while_active = read_pmset_assertions()?;
        assert!(
            assertions_while_active.contains(&unique_reason),
            "expected pmset assertions to contain {unique_reason:?} while controller is alive"
        );
    }

    let assertions_after_drop = read_pmset_assertions()?;
    assert!(
        !assertions_after_drop.contains(&unique_reason),
        "expected pmset assertions to clear {unique_reason:?} immediately after Drop"
    );

    Ok(())
}

#[test]
fn macos_power_assertion_drop_and_long_utf8_reason_do_not_leak_or_panic() -> Result<(), CoreError> {
    let marker = format!("owo-mux long-utf8 pid={}", std::process::id());
    let long_reason = format!("{marker} — {}", "é".repeat(90));

    {
        let mut provider = MacOsPowerAssertion::new();
        let _handle = provider.acquire_idle_sleep_assertion(&long_reason)?;
        assert_eq!(provider.active_handle_count(), 1);

        let assertions_while_active = read_pmset_assertions()?;
        assert!(
            assertions_while_active.contains(&marker),
            "expected pmset assertions to contain truncated UTF-8 marker {marker:?}"
        );
    }

    let assertions_after_drop = read_pmset_assertions()?;
    assert!(
        !assertions_after_drop.contains(&marker),
        "expected MacOsPowerAssertion::drop to release assertion for {marker:?}"
    );

    Ok(())
}

#[test]
fn macos_power_probe_environment_succeeds_without_panicking() -> Result<(), CoreError> {
    let provider = MacOsPowerAssertion::new();
    let environment = provider.probe_environment()?;

    assert!(matches!(
        environment.source,
        PowerSource::Ac | PowerSource::Battery | PowerSource::Ups | PowerSource::Unknown
    ));
    Ok(())
}
