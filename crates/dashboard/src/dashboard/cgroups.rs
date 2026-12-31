use crate::MetricsSource;
use crate::plot::*;

/// Adds the standard cgroup metric plots for either aggregate or individual mode.
///
/// In aggregate mode, metrics are summed across non-selected cgroups.
/// In individual mode, metrics are broken down by cgroup name.
fn add_cgroup_metrics(group: &mut Group, individual: bool) {
    let prefix = if individual {
        "individual"
    } else {
        "aggregate"
    };

    let filter = if individual {
        "name=~\"__SELECTED_CGROUPS__\""
    } else {
        "name!~\"__SELECTED_CGROUPS__\""
    };

    // An individual plot draws a line per cgroup, named and coloured by the
    // cgroup, also when one cgroup is selected; inferred from the result, one
    // series would be a plain line in the accent colour.
    let plot = |group: &mut Group, opts: PlotBuilder, query: String| {
        group.plot_promql(
            if individual {
                opts.with_style(ChartStyle::Multi)
            } else {
                opts
            },
            query,
        )
    };

    let rate = |metric: &str| {
        if individual {
            format!("sum by (name) (irate({metric}{{{filter}}}[5m]))")
        } else {
            format!("sum(irate({metric}{{{filter}}}[5m]))")
        }
    };

    // Memory accounting includes descendants, so there is no aggregate (left
    // side) memory plot: summing non-selected ancestors and children would
    // double-count. In individual plots, `sum by (name)` gives one series per
    // name, summing cgroups whose abbreviated names collide (`path` tells them
    // apart), and is what lets the selector derive a
    // per-group query (cgroup_selection.js `cgroupQueryVariants`) for a unit
    // selected as one entry. That sum is exact when the group's members are
    // siblings and over-counts a member that contains another.
    if individual {
        plot(
            group,
            Plot::gauge(
                "Memory (Including Descendants)",
                "individual-memory",
                Unit::Bytes,
            ),
            format!("sum by (name) (cgroup_memory_usage{{{filter}}})"),
        );
        plot(
            group,
            Plot::gauge(
                "Swap (Including Descendants)",
                "individual-memory-swap",
                Unit::Bytes,
            ),
            format!("sum by (name) (cgroup_memory_swap_usage{{{filter}}})"),
        );
        for (kind, title) in [
            ("anon", "Anonymous Pages"),
            ("file", "File Cache (Includes Shared Memory)"),
            ("shmem", "Shared Memory / tmpfs"),
            ("kernel", "Kernel Memory"),
            ("sock", "Socket Buffers"),
            ("slab_reclaimable", "Reclaimable Slab"),
            ("slab_unreclaimable", "Unreclaimable Slab"),
            ("pagetables", "Page Tables"),
            ("kernel_stack", "Kernel Stacks"),
            ("file_dirty", "Dirty File Pages"),
            ("file_writeback", "File Pages Under Writeback"),
            ("file_mapped", "Mapped File Pages"),
            ("active_anon", "Active Anonymous Pages"),
            ("inactive_anon", "Inactive Anonymous Pages"),
            ("active_file", "Active File Pages"),
            ("inactive_file", "Inactive File Pages"),
            ("unevictable", "Unevictable Pages"),
            ("slab", "Slab (Total)"),
            ("sec_pagetables", "Secondary Page Tables"),
            ("percpu", "Per-CPU Allocations"),
            ("vmalloc", "vmalloc"),
            ("hugetlb", "HugeTLB Pages"),
            ("anon_thp", "Anonymous Transparent Huge Pages"),
            ("file_thp", "File Transparent Huge Pages"),
            ("shmem_thp", "Shared Memory Transparent Huge Pages"),
            ("swapcached", "Swap Cache"),
            ("zswap", "Zswap Compressed Pool"),
            ("zswapped", "Pages Backed by Zswap"),
        ] {
            plot(
                group,
                Plot::gauge(title, format!("individual-memory-{kind}"), Unit::Bytes),
                format!("sum by (name) (cgroup_memory_stat{{kind=\"{kind}\",{filter}}})"),
            );
        }
    }

    plot(
        group,
        Plot::counter(
            "Total CPU Cores",
            format!("{prefix}-total-cores"),
            Unit::Count,
        ),
        format!("{} / 1000000000", rate("cgroup_cpu_usage")),
    );

    plot(
        group,
        Plot::counter(
            "User CPU Cores",
            format!("{prefix}-user-cores"),
            Unit::Count,
        ),
        if individual {
            format!(
                "sum by (name) (irate(cgroup_cpu_usage{{state=\"user\",{filter}}}[5m])) / 1000000000"
            )
        } else {
            format!("sum(irate(cgroup_cpu_usage{{state=\"user\",{filter}}}[5m])) / 1000000000")
        },
    );

    plot(
        group,
        Plot::counter(
            "System CPU Cores",
            format!("{prefix}-system-cores"),
            Unit::Count,
        ),
        if individual {
            format!(
                "sum by (name) (irate(cgroup_cpu_usage{{state=\"system\",{filter}}}[5m])) / 1000000000"
            )
        } else {
            format!("sum(irate(cgroup_cpu_usage{{state=\"system\",{filter}}}[5m])) / 1000000000")
        },
    );

    plot(
        group,
        Plot::counter(
            "CPU Migrations",
            format!("{prefix}-cpu-migrations"),
            Unit::Rate,
        ),
        rate("cgroup_cpu_migrations"),
    );

    plot(
        group,
        Plot::counter("Execs", format!("{prefix}-process-exec"), Unit::Rate),
        rate("cgroup_process_exec"),
    );

    plot(
        group,
        Plot::counter(
            "Process Exits",
            format!("{prefix}-process-exit"),
            Unit::Rate,
        )
        .with_description(
            "Processes that ended in the cgroup, counted once per process when its last \
             thread exits.",
        ),
        rate("cgroup_process_exit"),
    );

    plot(
        group,
        Plot::counter(
            "Process Exits Not Zero",
            format!("{prefix}-process-exit-failed"),
            Unit::Rate,
        )
        .with_description(
            "Processes that ended with a nonzero exit status or were killed by a signal. \
             The Scheduler page breaks the host's exits down by cause.",
        ),
        if individual {
            format!(
                "sum by (name) (irate(cgroup_process_exit{{cause!=\"exit_zero\",{filter}}}[5m]))"
            )
        } else {
            format!("sum(irate(cgroup_process_exit{{cause!=\"exit_zero\",{filter}}}[5m]))")
        },
    );

    plot(
        group,
        Plot::counter(
            "CPU Throttled Time",
            format!("{prefix}-cpu-throttled-time"),
            Unit::Time,
        )
        .with_description(
            "Time the cgroup's per-CPU runqueues spent throttled, summed over CPUs, from \
             throttle to unthrottle whether or not a task was waiting. Bandwidth Throttled \
             Time on the Exceptions page is the kernel's figure, which from kernel 6.6 counts \
             only while a task was waiting, and on those kernels reads lower when the \
             cgroup's tasks are asleep for part of a throttle.",
        ),
        rate("cgroup_cpu_throttled_time"),
    );

    plot(
        group,
        Plot::counter(
            "CPU Throttle Events",
            format!("{prefix}-cpu-throttle-events"),
            Unit::Rate,
        )
        .with_description(
            "Throttles of the cgroup's per-CPU runqueues per second. A cgroup throttled \
             on N CPUs in one period counts N; Throttled Periods on the Exceptions page \
             counts it once.",
        ),
        rate("cgroup_cpu_throttled"),
    );

    // Throttled time over throttle events: separates many short throttles
    // from a few long ones, which the throttled time alone cannot.
    plot(
        group,
        Plot::counter(
            "Average Throttle Duration",
            format!("{prefix}-cpu-throttle-duration"),
            Unit::Time,
        )
        .with_description(
            "Throttled time divided by throttle events, per CPU runqueue. Both are added \
             when a throttle ends, so an interval in which no throttle ended shows a gap.",
        ),
        format!(
            "{} / {}",
            rate("cgroup_cpu_throttled_time"),
            rate("cgroup_cpu_throttled")
        ),
    );

    // A quota summed over cgroups is not a limit on anything, so only the
    // individual side has it. `> 0` drops cgroups with no quota, which report
    // -1.
    if individual {
        plot(
            group,
            Plot::gauge("CPU Quota (Cores)", "individual-cpu-quota", Unit::Count),
            format!(
                "sum by (name) ((cgroup_cpu_bandwidth_quota{{{filter}}} > 0) / cgroup_cpu_bandwidth_period_duration{{{filter}}})"
            ),
        );

        // Beside the quota: the smaller of the two bounds what the cgroup can
        // use. `max`, not `sum`: CPU counts of cgroups that share a name, or
        // of a selected group's members, do not add up. The selector folds a
        // selected group's members into one line by `max`
        // (cgroup_selection.js `cgroupQueryVariants`).
        plot(
            group,
            Plot::gauge("Cpuset CPUs", "individual-cpuset-cpus", Unit::Count).with_description(
                "The number of CPUs in the cgroup's cpuset.cpus.effective: the CPUs its \
                 tasks may run on. The smaller of this and CPU Quota (Cores) bounds the CPU \
                 time per second the cgroup can use. A cgroup group shows its largest \
                 member's count rather than the sum, since members can share CPUs. The \
                 members' cpusets together hold at least that many CPUs. A member with no \
                 tasks of its own, such as a VM's scope above its pinned vcpu cgroups, is \
                 counted too, so the group's tasks can be limited to fewer CPUs. Reported on cgroup v2 hosts only.",
            ),
            format!("max by (name) (cgroup_cpuset_cpus{{{filter}}})"),
        );

        // Both counters advance once per period of the cgroup's quota timer,
        // so the ratio is the fraction of periods that ended throttled. An
        // interval with no periods (no quota, or an idle cgroup whose timer
        // stopped) is 0/0, which the page draws as a gap.
        plot(
            group,
            Plot::counter(
                "Throttled Periods %",
                "individual-cpu-throttled-periods-pct",
                Unit::Percentage,
            )
            .percentage_range()
            .with_description(
                "The fraction of the cgroup's CFS bandwidth periods in which it was \
                 throttled, as cpu.stat nr_throttled over nr_periods. Periods advance only \
                 while the cgroup has a quota and runnable tasks, so an interval with no \
                 quota or no runnable tasks shows a gap.",
            ),
            format!(
                "{} / {}",
                rate("cgroup_cpu_bandwidth_throttled_periods"),
                rate("cgroup_cpu_bandwidth_periods")
            ),
        );
    }

    plot(
        group,
        Plot::counter(
            "Runqueue Wait",
            format!("{prefix}-runqueue-wait"),
            Unit::Time,
        )
        .with_description(
            "Time the cgroup's tasks spent runnable but not running, summed over tasks, so \
             N tasks waiting at once add N s/s. It includes time held on a runqueue \
             throttled by a CPU quota, the cgroup's own or an ancestor's, so a cgroup at a \
             CPU limit shows runqueue wait even when CPUs are idle. With its own quota and \
             one task per throttled runqueue that stays runnable, that is close to its CPU \
             Throttled Time.",
        ),
        rate("cgroup_scheduler_runqueue_wait"),
    );

    plot(
        group,
        Plot::counter("Off-CPU Time", format!("{prefix}-offcpu-time"), Unit::Time),
        rate("cgroup_scheduler_offcpu"),
    );

    plot(
        group,
        Plot::counter(
            "Involuntary Context Switches",
            format!("{prefix}-involuntary-cswitch"),
            Unit::Rate,
        ),
        if individual {
            format!(
                "sum by (name) (irate(cgroup_scheduler_context_switch{{kind=\"involuntary\",{filter}}}[5m]))"
            )
        } else {
            format!(
                "sum(irate(cgroup_scheduler_context_switch{{kind=\"involuntary\",{filter}}}[5m]))"
            )
        },
    );

    plot(
        group,
        Plot::counter(
            "Uninterruptible Tasks",
            format!("{prefix}-uninterruptible-tasks"),
            Unit::Count,
        ),
        format!(
            "{} / 1000000000",
            rate("cgroup_scheduler_uninterruptible_wait")
        ),
    );

    plot(
        group,
        Plot::counter(
            "ext4 Blocked Time",
            format!("{prefix}-ext4-blocked-time"),
            Unit::Time,
        ),
        rate("cgroup_ext4_op_time"),
    );

    plot(
        group,
        Plot::counter(
            "XFS Log Blocked Time",
            format!("{prefix}-xfs-log-blocked-time"),
            Unit::Time,
        ),
        rate("cgroup_xfs_log_wait_time"),
    );

    plot(
        group,
        Plot::counter("IPC", format!("{prefix}-ipc"), Unit::Count),
        if individual {
            format!(
                "sum by (name) (irate(cgroup_cpu_instructions{{{filter}}}[5m])) / sum by (name) (irate(cgroup_cpu_cycles{{{filter}}}[5m]))"
            )
        } else {
            format!(
                "sum(irate(cgroup_cpu_instructions{{{filter}}}[5m])) / sum(irate(cgroup_cpu_cycles{{{filter}}}[5m]))"
            )
        },
    );

    plot(
        group,
        Plot::counter("TLB Flushes", format!("{prefix}-tlb-flush"), Unit::Rate),
        rate("cgroup_cpu_tlb_flush"),
    );

    plot(
        group,
        Plot::counter("Syscalls", format!("{prefix}-syscall"), Unit::Rate),
        rate("cgroup_syscall"),
    );

    // Per-syscall operation breakdown
    for op in &[
        "Read",
        "Write",
        "Poll",
        "Socket",
        "Lock",
        "Time",
        "Sleep",
        "Yield",
        "Filesystem",
        "Metadata",
        "Sync",
        "Transfer",
        "Memory",
        "Process",
        "Exec",
        "Clone",
        "Query",
        "IPC",
        "Timer",
        "Event",
        "Other",
    ] {
        let op_lower = op.to_lowercase();
        plot(
            group,
            Plot::counter(
                format!("Syscall {op}"),
                format!("{prefix}-syscall-{op_lower}"),
                Unit::Rate,
            ),
            if individual {
                format!("sum by (name) (irate(cgroup_syscall{{op=\"{op_lower}\",{filter}}}[5m]))")
            } else {
                format!("sum(irate(cgroup_syscall{{op=\"{op_lower}\",{filter}}}[5m]))")
            },
        );
    }

    // Recorded only with `errors = true` in `[samplers.syscall]`.
    plot(
        group,
        Plot::counter(
            "Syscall Errors",
            format!("{prefix}-syscall-errors"),
            Unit::Rate,
        ),
        rate("cgroup_syscall_errors"),
    );
}

pub fn generate(data: &dyn MetricsSource, sections: Vec<Section>) -> View {
    let mut view = View::new(data, sections.clone());

    // Add metadata for cgroup selection UI
    view.metadata.insert(
        "cgroup_selector".to_string(),
        serde_json::json!({
            "enabled": true,
            "metrics": [
                "cgroup_cpu_usage",
                "cgroup_cpu_migrations",
                "cgroup_cpu_throttled_time",
                "cgroup_cpu_throttled",
                "cgroup_cpu_cycles",
                "cgroup_cpu_instructions",
                "cgroup_cpu_tlb_flush",
                "cgroup_syscall",
                "cgroup_memory_usage",
                "cgroup_memory_swap_usage",
                "cgroup_memory_stat"
            ]
        }),
    );

    // Aggregate (Left Side) - Sum of non-selected cgroups
    let mut aggregate = Group::new("Aggregate Cgroups", "aggregate");
    aggregate
        .metadata
        .insert("side".to_string(), serde_json::json!("left"));
    add_cgroup_metrics(&mut aggregate, false);
    view.group(aggregate);

    // Individual (Right Side) - Selected cgroups with one line per cgroup
    let mut individual = Group::new("Individual Cgroups", "individual");
    individual
        .metadata
        .insert("side".to_string(), serde_json::json!("right"));
    add_cgroup_metrics(&mut individual, true);
    view.group(individual);

    view
}

#[cfg(test)]
mod tests {
    use super::*;
    use metriken_query::MemoryStore;

    #[test]
    fn process_lifecycle_is_plotted_on_both_sides() {
        let view = generate(&MemoryStore::builder().build(), vec![]);
        let json = serde_json::to_string(&view).unwrap().replace("\\\"", "\"");
        for filter in [
            "name!~\"__SELECTED_CGROUPS__\"",
            "name=~\"__SELECTED_CGROUPS__\"",
        ] {
            assert!(json.contains(&format!("irate(cgroup_process_exec{{{filter}}}[5m])")));
            assert!(json.contains(&format!("irate(cgroup_process_exit{{{filter}}}[5m])")));
            assert!(json.contains(&format!(
                "irate(cgroup_process_exit{{cause!=\"exit_zero\",{filter}}}[5m])"
            )));
        }
    }
}
