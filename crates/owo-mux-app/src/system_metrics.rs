use std::path::Path;
use std::process::{Command, Stdio};
use std::thread;
use std::time::Duration;

use owo_mux_core::{
    CoreError, CpuMetrics, CpuTicksSample, DEFAULT_TOP_MEMORY_PROCESS_LIMIT, HostId,
    RemoteHostConfig, SYSTEM_MONITOR_INITIAL_CPU_SAMPLE_MS, SystemMetricsSnapshot, UsageCacheState,
    build_remote_metrics_collection_script, build_remote_usage_cache_script,
    build_ssh_multiplexed_command_args, compute_cpu_metrics, current_epoch_ms,
    load_usage_cache_from_home, parse_collected_metrics_output, parse_collected_usage_output,
    parse_df_storage, parse_ps_memory_by_process, parse_top_cpu_usage,
};

use crate::macos_qos::{ScopedThreadQos, ThreadQosClass};

/// Target Host descriptor passed to the background Utility-QoS System Monitor collector.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MetricsHostTarget {
    /// Collect metrics locally on this machine using native Mach/sysctl/vm_stat/ps/df calls.
    Local {
        /// Registered local Host identifier.
        host_id: HostId,
    },
    /// Collect metrics over a remote Host's warm batch-mode OpenSSH connection.
    RemoteSsh {
        /// Registered remote Host identifier.
        host_id: HostId,
        /// OpenSSH host alias from `~/.ssh/config`.
        ssh_alias: String,
        /// Optional parsed `RemoteHostConfig` supplying the warm `ControlPath` and keepalive timeouts.
        remote_config: Option<Box<RemoteHostConfig>>,
    },
}

impl MetricsHostTarget {
    /// Returns the `HostId` targeted by this collector descriptor.
    pub fn host_id(&self) -> &HostId {
        match self {
            Self::Local { host_id } | Self::RemoteSsh { host_id, .. } => host_id,
        }
    }
}

/// Collects a live `SystemMetricsSnapshot` for `target` on `ThreadQosClass::Utility` (Apple Silicon E-cores).
///
/// Reuses `previous_cpu_ticks` when available for zero-sleep CPU deltas; otherwise samples a short
/// `SYSTEM_MONITOR_INITIAL_CPU_SAMPLE_MS` window so the initial snapshot shows accurate per-core CPU %.
pub fn collect_metrics_for_host(
    target: &MetricsHostTarget,
    previous_cpu_ticks: Option<&CpuTicksSample>,
) -> Result<SystemMetricsSnapshot, CoreError> {
    let _qos = ScopedThreadQos::new(ThreadQosClass::Utility);
    match target {
        MetricsHostTarget::Local { host_id } => {
            collect_local_metrics(host_id.clone(), previous_cpu_ticks)
        }
        MetricsHostTarget::RemoteSsh {
            host_id,
            ssh_alias,
            remote_config,
        } => collect_remote_metrics(
            host_id.clone(),
            ssh_alias,
            remote_config.as_deref(),
            previous_cpu_ticks,
        ),
    }
}

/// Returns current wall-clock Unix epoch seconds via `owo_mux_core::current_epoch_ms` (`RULE-027`).
pub(crate) fn current_epoch_secs() -> i64 {
    (current_epoch_ms() / 1_000) as i64
}

/// Reads and parses the local `$HOME` agent usage cache via `load_usage_cache_from_home` (`RULE-027`).
fn read_local_usage_cache() -> UsageCacheState {
    std::env::var("HOME")
        .ok()
        .filter(|home| !home.trim().is_empty())
        .map_or(UsageCacheState::Missing, |home| {
            load_usage_cache_from_home(Path::new(&home))
        })
}

/// Executes a remote POSIX shell probe over a Host's warm multiplexed SSH connection and returns stdout (`RULE-027`).
fn run_remote_ssh_script(
    op_name: &'static str,
    ssh_alias: &str,
    remote_config: Option<&RemoteHostConfig>,
    script: &str,
) -> Result<String, CoreError> {
    let ssh_args = build_ssh_multiplexed_command_args(ssh_alias, remote_config, script);
    let output = Command::new("ssh")
        .args(&ssh_args)
        .stdin(Stdio::null())
        .output()
        .map_err(|err| {
            CoreError::backend(
                op_name,
                format!("failed to launch ssh for `{ssh_alias}`: {err}"),
            )
        })?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let detail = if stderr.is_empty() {
            format!("exit status {}", output.status)
        } else {
            stderr
        };
        return Err(CoreError::backend(
            op_name,
            format!("ssh probe failed on `{ssh_alias}`: {detail}"),
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Collects only the agent usage cache TSV and Host wall-clock epoch for `target` on Apple Silicon E-cores (`ThreadQosClass::Utility`).
///
/// Local reads check `$HOME/context/cache/usage.txt` then `$HOME/.claude/statusline/usage.txt`.
/// Remote SSH reads run the minimal `build_remote_usage_cache_script` over the Host's warm multiplexed SSH socket.
pub fn collect_usage_cache_for_host(
    target: &MetricsHostTarget,
) -> Result<(UsageCacheState, i64), CoreError> {
    let _qos = ScopedThreadQos::new(ThreadQosClass::Utility);
    let now_epoch_secs = current_epoch_secs();
    match target {
        MetricsHostTarget::Local { .. } => Ok((read_local_usage_cache(), now_epoch_secs)),
        MetricsHostTarget::RemoteSsh {
            ssh_alias,
            remote_config,
            ..
        } => {
            let script = build_remote_usage_cache_script();
            let stdout = run_remote_ssh_script(
                "collect_usage_cache_for_host",
                ssh_alias,
                remote_config.as_deref(),
                &script,
            )?;
            Ok(parse_collected_usage_output(&stdout, now_epoch_secs))
        }
    }
}

/// Executes a local non-interactive utility command and returns UTF-8 stdout on zero exit status.
fn run_local_command(program: &str, args: &[&str]) -> Option<String> {
    let output = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Collects live metrics from the local machine using native Mach CPU ticks + OS tools.
fn collect_local_metrics(
    host_id: HostId,
    previous_cpu_ticks: Option<&CpuTicksSample>,
) -> Result<SystemMetricsSnapshot, CoreError> {
    let collected_at_epoch_secs = current_epoch_secs();
    let ticks_first = read_local_cpu_ticks();
    let (cpu, raw_cpu_ticks) = match (previous_cpu_ticks, ticks_first) {
        (Some(prev), Some(curr)) if !curr.per_core.is_empty() => {
            let computed = compute_cpu_metrics(prev, &curr).unwrap_or_default();
            (computed, Some(curr))
        }
        (None, Some(first)) if !first.per_core.is_empty() => {
            thread::sleep(Duration::from_millis(SYSTEM_MONITOR_INITIAL_CPU_SAMPLE_MS));
            if let Some(second) = read_local_cpu_ticks()
                && !second.per_core.is_empty()
            {
                let computed = compute_cpu_metrics(&first, &second).unwrap_or_default();
                (computed, Some(second))
            } else {
                (fallback_local_top_cpu(first.per_core.len()), Some(first))
            }
        }
        _ => (fallback_local_top_cpu(0), None),
    };

    let memory = collect_local_memory();
    let ps_raw = run_local_command("ps", &["-axo", "rss=,comm="]).unwrap_or_default();
    let top_processes = parse_ps_memory_by_process(&ps_raw, DEFAULT_TOP_MEMORY_PROCESS_LIMIT);

    let df_raw = run_local_command("df", &["-Pk"]).unwrap_or_default();
    let storage = parse_df_storage(&df_raw);

    let agent_usage = read_local_usage_cache();

    Ok(SystemMetricsSnapshot {
        host_id,
        collected_at_epoch_secs,
        cpu,
        memory,
        top_processes,
        storage,
        agent_usage,
        raw_cpu_ticks,
    })
}

/// Falls back to `top -l 1 -n 0` on macOS when Mach per-core ticks are unavailable.
fn fallback_local_top_cpu(core_count: usize) -> CpuMetrics {
    let global_percent = run_local_command("top", &["-l", "1", "-n", "0", "-stats", "pid"])
        .and_then(|stdout| parse_top_cpu_usage(&stdout))
        .unwrap_or(0.0);
    CpuMetrics {
        global_percent,
        per_core_percent: vec![0.0; core_count],
    }
}

/// Collects local RAM and Swap counters using macOS `sysctl` + `vm_stat` (or `/proc/meminfo` on Linux).
fn collect_local_memory() -> owo_mux_core::MemoryMetrics {
    #[cfg(target_os = "macos")]
    {
        let memsize_raw = run_local_command("sysctl", &["-n", "hw.memsize"]).unwrap_or_default();
        let swap_raw = run_local_command("sysctl", &["-n", "vm.swapusage"]).unwrap_or_default();
        let vm_stat_raw = run_local_command("vm_stat", &[]).unwrap_or_default();
        owo_mux_core::parse_macos_memory(&memsize_raw, &vm_stat_raw, &swap_raw).unwrap_or_default()
    }
    #[cfg(not(target_os = "macos"))]
    {
        std::fs::read_to_string("/proc/meminfo")
            .ok()
            .and_then(|raw| owo_mux_core::parse_linux_meminfo(&raw))
            .unwrap_or_default()
    }
}

/// Collects live metrics from a remote Host over its warm batch-mode OpenSSH connection (`RULE-027`).
fn collect_remote_metrics(
    host_id: HostId,
    ssh_alias: &str,
    remote_config: Option<&RemoteHostConfig>,
    previous_cpu_ticks: Option<&CpuTicksSample>,
) -> Result<SystemMetricsSnapshot, CoreError> {
    let script = build_remote_metrics_collection_script(previous_cpu_ticks.is_none());
    let stdout = run_remote_ssh_script("collect_remote_metrics", ssh_alias, remote_config, &script)?;
    parse_collected_metrics_output(host_id, &stdout, previous_cpu_ticks, current_epoch_secs())
}

#[cfg(target_os = "macos")]
mod macos_cpu_ffi {
    use std::ffi::{c_int, c_uint};
    use std::ptr;

    use owo_mux_core::{CpuCoreTicks, CpuTicksSample};

    /// Mach `PROCESSOR_CPU_LOAD_INFO` flavor selector from `<mach/processor_info.h>`.
    const PROCESSOR_CPU_LOAD_INFO: c_int = 2;
    /// Mach `CPU_STATE_MAX` ticks per core (`user`, `system`, `idle`, `nice`).
    const CPU_STATE_MAX: usize = 4;
    /// Mach `KERN_SUCCESS` return code.
    const KERN_SUCCESS: c_int = 0;

    // SAFETY: Signatures match Apple's macOS SDK headers `<mach/mach_host.h>`, `<mach/mach_init.h>`, `<mach/mach_port.h>`, and `<mach/vm_map.h>`.
    unsafe extern "C" {
        static mach_task_self_: c_uint;
        fn mach_host_self() -> c_uint;
        fn mach_port_deallocate(task: c_uint, name: c_uint) -> c_int;
        fn host_processor_info(
            host: c_uint,
            flavor: c_int,
            out_processor_count: *mut c_uint,
            out_processor_info: *mut *mut c_int,
            out_processor_info_cnt: *mut c_uint,
        ) -> c_int;
        fn vm_deallocate(target_task: c_uint, address: usize, size: usize) -> c_int;
    }

    /// Reads per-core cumulative Mach CPU tick counters directly from the kernel without spawning a subprocess.
    pub(super) fn read_macos_cpu_ticks() -> Option<CpuTicksSample> {
        let mut cpu_count: c_uint = 0;
        let mut info_ptr: *mut c_int = ptr::null_mut();
        let mut info_len: c_uint = 0;

        // SAFETY: `mach_host_self()` returns a send right that is immediately released via `mach_port_deallocate` after `host_processor_info`.
        let status = unsafe {
            let host = mach_host_self();
            let kr = host_processor_info(
                host,
                PROCESSOR_CPU_LOAD_INFO,
                &mut cpu_count,
                &mut info_ptr,
                &mut info_len,
            );
            let _ = mach_port_deallocate(mach_task_self_, host);
            kr
        };
        if status != KERN_SUCCESS || info_ptr.is_null() {
            return None;
        }

        let total_ints = info_len as usize;
        let expected_cores = cpu_count as usize;
        let readable_cores = expected_cores.min(total_ints / CPU_STATE_MAX);
        let mut per_core = Vec::with_capacity(readable_cores);

        // SAFETY: `info_ptr` points to `total_ints` initialized `c_int` values allocated by Mach until `vm_deallocate`.
        let slice = unsafe { std::slice::from_raw_parts(info_ptr, total_ints) };
        for core_idx in 0..readable_cores {
            let base = core_idx * CPU_STATE_MAX;
            per_core.push(CpuCoreTicks {
                user: u64::from(slice[base] as u32),
                system: u64::from(slice[base + 1] as u32),
                idle: u64::from(slice[base + 2] as u32),
                nice: u64::from(slice[base + 3] as u32),
            });
        }

        let byte_len = total_ints.saturating_mul(std::mem::size_of::<c_int>());
        // SAFETY: Releases the Mach-allocated buffer returned by `host_processor_info` in the current task's address space.
        let _ = unsafe { vm_deallocate(mach_task_self_, info_ptr as usize, byte_len) };

        Some(CpuTicksSample { per_core })
    }
}

/// Reads per-core cumulative CPU ticks locally (Mach `host_processor_info` on macOS, `/proc/stat` elsewhere).
fn read_local_cpu_ticks() -> Option<CpuTicksSample> {
    #[cfg(target_os = "macos")]
    {
        macos_cpu_ffi::read_macos_cpu_ticks()
    }
    #[cfg(not(target_os = "macos"))]
    {
        std::fs::read_to_string("/proc/stat")
            .ok()
            .map(|raw| owo_mux_core::parse_cpu_ticks(&raw))
            .filter(|sample| !sample.per_core.is_empty())
    }
}

#[cfg(test)]
mod tests {
    use owo_mux_core::HostId;

    use super::{MetricsHostTarget, collect_metrics_for_host, collect_usage_cache_for_host};

    #[test]
    fn collects_local_usage_cache_with_valid_epoch() -> Result<(), Box<dyn std::error::Error>> {
        let target = MetricsHostTarget::Local {
            host_id: HostId::new("local"),
        };
        let (_state, epoch_secs) = collect_usage_cache_for_host(&target)?;
        assert!(epoch_secs > 0);
        Ok(())
    }

    #[test]
    fn collects_local_metrics_snapshot_with_cpu_memory_processes_and_storage()
    -> Result<(), Box<dyn std::error::Error>> {
        let target = MetricsHostTarget::Local {
            host_id: HostId::new("local"),
        };
        let first = collect_metrics_for_host(&target, None)?;
        assert_eq!(first.host_id, HostId::new("local"));
        assert!(first.memory.ram_total_bytes > 0);
        assert!(first.memory.ram_used_bytes <= first.memory.ram_total_bytes);
        assert!(!first.top_processes.is_empty());
        assert!(!first.storage.is_empty());
        assert!((0.0..=100.0).contains(&first.cpu.global_percent));

        let second = collect_metrics_for_host(&target, first.raw_cpu_ticks.as_ref())?;
        assert!((0.0..=100.0).contains(&second.cpu.global_percent));
        assert_eq!(
            second.cpu.per_core_percent.len(),
            first.cpu.per_core_percent.len()
        );
        Ok(())
    }
}
