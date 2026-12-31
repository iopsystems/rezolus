use crate::MetricsSource;
use crate::plot::*;

pub fn generate(data: &dyn MetricsSource, sections: Vec<Section>) -> View {
    let mut view = View::new(data, sections);

    let mut rezolus = Group::new("Rezolus", "rezolus");

    let resources = rezolus.subgroup("Resource Usage");
    resources.describe("CPU and memory consumed by the Rezolus agent itself.");
    resources.plot_promql(
        Plot::counter("CPU %", "cpu", Unit::Percentage).percentage_range(),
        "sum(irate(rezolus_cpu_usage[5m])) / 1000000000".to_string(),
    );
    resources.plot_promql(
        Plot::gauge("Memory (RSS)", "memory", Unit::Bytes),
        "sum(rezolus_memory_usage_resident_set_size)".to_string(),
    );

    let perf = rezolus.subgroup("Performance");
    perf.describe("Rezolus's own IPC and syscall rate, measured via the rezolus.service cgroup.");
    perf.plot_promql(
        Plot::counter("IPC", "ipc", Unit::Count),
        "sum(irate(cgroup_cpu_instructions{name=\"/system.slice/rezolus.service\"}[5m])) / sum(irate(cgroup_cpu_cycles{name=\"/system.slice/rezolus.service\"}[5m]))".to_string(),
    );
    perf.plot_promql(
        Plot::counter("Syscalls", "syscalls", Unit::Rate),
        "sum(irate(cgroup_syscall{name=\"/system.slice/rezolus.service\"}[5m]))".to_string(),
    );

    let bpf = rezolus.subgroup("BPF Overhead");
    bpf.describe("Time spent in BPF programs — total agent overhead and per-sampler breakdown.");
    bpf.plot_promql_full(
        Plot::counter("Total BPF Overhead", "bpf-overhead", Unit::Count),
        "sum(irate(rezolus_bpf_run_time[5m])) / 1000000000".to_string(),
    );
    bpf.plot_promql(
        Plot::counter(
            "BPF Per-Sampler Overhead",
            "bpf-sampler-overhead",
            Unit::Count,
        ),
        "sum by (sampler) (irate(rezolus_bpf_run_time[5m])) / 1000000000".to_string(),
    );
    bpf.plot_promql(
        Plot::counter(
            "BPF Per-Sampler Execution Time",
            "bpf-execution-time",
            Unit::Time,
        ),
        "(sum by (sampler) (irate(rezolus_bpf_run_time[5m])) / sum by (sampler) (irate(rezolus_bpf_run_count[5m]))) / 1000000000".to_string(),
    );
    bpf.plot_promql(
        Plot::counter("BPF Recursion Misses", "bpf-recursion-misses", Unit::Rate)
            .with_description("Runs of each BPF program that the kernel skipped because a recursion guard was already held on that CPU: for a tp_btf, raw_tp, fentry or fexit program, by a run of the same program; for a kprobe or tracepoint program, by any kprobe, tracepoint or perf event program or a bpf() map operation. The events of those runs are missing from the sampler's metrics. From Linux 7.0 a tp_btf or raw_tp program at a preemptible hook can skip runs while a run of it is preempted (sys_enter and sys_exit from 7.2), and fentry/fexit programs on any preemptible kernel. Absent on kernels older than 5.12, and for kprobe and tracepoint programs on kernels older than 6.7."),
        "sum by (sampler, program) (irate(rezolus_bpf_recursion_misses[5m]))".to_string(),
    );

    let clock = rezolus.subgroup("Clock");
    clock.describe(
        "Whether the kernel considers the system clock synchronized, and the error bounds it \
         holds. A clock step after the agent started does not correct this recording's \
         timestamps.",
    );
    clock.plot_promql_full(
        Plot::gauge("Clock Synchronized", "clock-synchronized", Unit::Count)
            .with_description("1 when the kernel says the clock is synchronized (adjtimex did not return TIME_ERROR and STA_UNSYNC is clear). chrony leaves STA_UNSYNC set unless rtcsync is configured, so a 0 with a small Maximum Error can be a synchronized clock."),
        "min(clock_synchronized)".to_string(),
    );
    clock.plot_promql(
        Plot::gauge("Clock Maximum Error", "clock-maximum-error", Unit::Time)
            .with_description("The kernel's maximum error: the time daemon's bound plus 500 us for each second since it last wrote one. 16 s is the kernel's ceiling and means the error is unknown, as on a host with no time daemon."),
        "max(clock_maximum_error) / 1000000000".to_string(),
    );
    clock.plot_promql(
        Plot::gauge("Clock Estimated Error", "clock-estimated-error", Unit::Time)
            .with_description("The time daemon's own estimate of the clock's error. 16 s means there is no estimate: no daemon has written one since boot or the last clock step, or the daemon reports that it is not synchronized. systemd-timesyncd always writes 0, which is not an estimate."),
        "max(clock_estimated_error) / 1000000000".to_string(),
    );

    view.group(rezolus);

    view
}

#[cfg(test)]
mod tests {
    use super::*;
    use metriken_query::MemoryStore;

    #[test]
    fn the_clock_card_plots_every_clock_sync_metric() {
        let store = MemoryStore::builder().sampling_interval_ms(1000).build();
        let json = serde_json::to_string(&generate(&store, Vec::new())).unwrap();
        for query in [
            "min(clock_synchronized)",
            "max(clock_maximum_error) / 1000000000",
            "max(clock_estimated_error) / 1000000000",
        ] {
            let quoted = serde_json::to_string(query).unwrap();
            assert!(json.contains(&quoted), "no plot queries {query}");
        }
    }

    #[test]
    fn the_bpf_card_plots_recursion_misses_per_program() {
        let store = MemoryStore::builder().sampling_interval_ms(1000).build();
        let json = serde_json::to_string(&generate(&store, Vec::new())).unwrap();
        let query = "sum by (sampler, program) (irate(rezolus_bpf_recursion_misses[5m]))";
        let quoted = serde_json::to_string(query).unwrap();
        assert!(json.contains(&quoted), "no plot queries {query}");
    }
}
