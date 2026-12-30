use crate::MetricsSource;
use crate::plot::*;

/// True iff the recording has more than one CPU. Per-core charts are
/// suppressed when this is false because they degenerate to the aggregate.
fn has_multiple_cpus(data: &dyn MetricsSource) -> bool {
    ["scheduler_runqueue_wait", "scheduler_context_switch"]
        .iter()
        .any(|m| metric_unique_label_count(data, m, "id") > 1)
}

pub fn generate(data: &dyn MetricsSource, sections: Vec<Section>) -> View {
    let mut view = View::new(data, sections);
    let multi_cpu = has_multiple_cpus(data);

    let mut scheduler = Group::new("Scheduler", "scheduler");

    let queueing = scheduler.subgroup("Runqueue Latency");
    queueing.describe("How long tasks waited on the runqueue before getting CPU time, including time throttled by a cgroup CPU quota.");
    queueing.histogram_rate_mean(
        "Runqueue",
        "scheduler-runqueue-latency",
        "scheduler_runqueue_latency",
        RateSource::FromHistogram,
        Unit::Time,
    );
    queueing.plot_promql_full(
        Plot::histogram_latency("Runqueue Latency", "scheduler-runqueue-latency")
            .with_axis_label("Latency")
            .with_unit_system(Unit::Time),
        "scheduler_runqueue_latency".to_string(),
    );

    let wait = scheduler.subgroup("Runqueue Wait");
    wait.describe(
        "Accumulated runqueue wait time, averaged across CPUs and broken out per-CPU. \
         A value of 1s/s means one task was waiting for the entire interval; values above \
         1s/s mean multiple tasks were queued concurrently. The wait includes time a task \
         spent on a runqueue throttled by its cgroup's CPU quota, so a high value can come \
         from one cgroup at its CPU limit rather than from contention for CPUs. Compare with \
         CPU Throttled Time on the Cgroups page.",
    );
    if multi_cpu {
        wait.plot_promql(
            Plot::counter("Wait", "scheduler-runqueue-wait", Unit::Time)
                .with_unit_system(Unit::Time),
            "sum(irate(scheduler_runqueue_wait[5m])) / cpu_cores".to_string(),
        );
        wait.plot_promql(
            Plot::counter(
                "Wait (Per-CPU)",
                "scheduler-runqueue-wait-per-cpu",
                Unit::Time,
            )
            .with_unit_system(Unit::Time),
            "sum by (id) (irate(scheduler_runqueue_wait[5m]))".to_string(),
        );
    } else {
        wait.plot_promql_full(
            Plot::counter("Wait", "scheduler-runqueue-wait", Unit::Time)
                .with_unit_system(Unit::Time),
            "sum(irate(scheduler_runqueue_wait[5m])) / cpu_cores".to_string(),
        );
    }

    let timing = scheduler.subgroup("Task Timing");
    timing.describe("Time tasks spent off-CPU (blocked, waiting) and on-CPU (running).");
    timing.histogram_rate_mean(
        "Off CPU",
        "off-cpu-time",
        "scheduler_offcpu",
        RateSource::FromHistogram,
        Unit::Time,
    );
    timing.plot_promql(
        Plot::histogram_latency("Off CPU Time", "off-cpu-time")
            .with_axis_label("Time")
            .with_unit_system(Unit::Time),
        "scheduler_offcpu".to_string(),
    );
    timing.histogram_rate_mean(
        "Running",
        "running-time",
        "scheduler_running",
        RateSource::FromHistogram,
        Unit::Time,
    );
    timing.plot_promql(
        Plot::histogram_latency("Running Time", "running-time")
            .with_axis_label("Time")
            .with_unit_system(Unit::Time),
        "scheduler_running".to_string(),
    );

    let uninterruptible = scheduler.subgroup("Uninterruptible Sleep");
    uninterruptible.describe(
        "Time tasks spent off-CPU in uninterruptible sleep (D state): waiting on disk IO, \
         some locks, or page faults on slow storage. A sleep is added in full when the task \
         next runs, so Tasks is the mean number of tasks in D state only over windows much \
         longer than the sleeps: a long sleep shows as a spike when it ends, and a task still \
         blocked is not counted yet.",
    );
    uninterruptible.histogram_rate_mean(
        "Uninterruptible",
        "uninterruptible-time",
        "scheduler_uninterruptible",
        RateSource::FromHistogram,
        Unit::Time,
    );
    uninterruptible.plot_promql(
        Plot::histogram_latency("Uninterruptible Time", "uninterruptible-time")
            .with_axis_label("Time")
            .with_unit_system(Unit::Time),
        "scheduler_uninterruptible".to_string(),
    );
    uninterruptible.plot_promql(
        Plot::counter("Tasks", "uninterruptible-tasks", Unit::Count),
        "sum(irate(scheduler_uninterruptible_wait[5m])) / 1000000000".to_string(),
    );

    let switches = scheduler.subgroup("Context Switches");
    switches.describe("Involuntary context-switch rate, aggregate and per-core.");
    if multi_cpu {
        switches.plot_promql(
            Plot::counter("Context Switch", "cswitch", Unit::Rate),
            "sum(irate(scheduler_context_switch{kind=\"involuntary\"}[5m]))".to_string(),
        );
        switches.plot_promql(
            Plot::counter("Context Switch (Per-CPU)", "cswitch-per-cpu", Unit::Rate),
            "sum by (id) (irate(scheduler_context_switch{kind=\"involuntary\"}[5m]))".to_string(),
        );
    } else {
        switches.plot_promql_full(
            Plot::counter("Context Switch", "cswitch", Unit::Rate),
            "sum(irate(scheduler_context_switch{kind=\"involuntary\"}[5m]))".to_string(),
        );
    }

    let lifecycle = scheduler.subgroup("Process Lifecycle");
    lifecycle.describe(
        "New tasks (threads and processes together), successful execs, and processes that \
         ended, by how they ended. A process's exit is counted once, when its last thread \
         exits; a signal is named for SIGKILL, SIGSEGV, SIGBUS and SIGABRT. Execs and exits \
         come from the cpu_usage sampler, new tasks from the scheduler sampler; kernel \
         threads are counted as new tasks but not as exits.",
    );
    lifecycle.plot_promql(
        Plot::counter("Tasks Created", "task-create", Unit::Rate),
        "sum(irate(task_create[5m]))".to_string(),
    );
    lifecycle.plot_promql(
        Plot::counter("Execs", "process-exec", Unit::Rate),
        "sum(irate(process_exec[5m]))".to_string(),
    );
    lifecycle.plot_promql_full(
        Plot::counter("Process Exits", "process-exit", Unit::Rate),
        "sum by (cause) (irate(process_exit[5m]))".to_string(),
    );

    if data.has_counter("scheduler_discarded_samples") {
        let discarded = scheduler.subgroup("Discarded Timing Samples");
        discarded.describe(
            "Scheduler timing samples discarded because their two timestamps arrived out of \
             order across CPUs. While this is above zero, the Runqueue Latency, Running, Off CPU \
             and Uninterruptible distributions, the Runqueue Wait plots and the Uninterruptible \
             Sleep Tasks plot, and the per-cgroup Runqueue Wait, Off-CPU Time and \
             Uninterruptible Tasks plots leave those samples out.",
        );
        discarded.plot_promql_full(
            Plot::counter(
                "Discarded Samples",
                "scheduler-discarded-samples",
                Unit::Rate,
            ),
            "sum(irate(scheduler_discarded_samples[5m]))".to_string(),
        );
    }

    view.group(scheduler);

    view
}

#[cfg(test)]
mod tests {
    use super::*;
    use metriken_query::MemoryStore;

    #[test]
    fn scheduler_histograms_get_from_histogram_rate_mean() {
        let view = generate(&MemoryStore::builder().build(), vec![]);
        let json = serde_json::to_string(&view).unwrap().replace("\\\"", "\"");
        assert!(json.contains("sum(histogram_irate(scheduler_runqueue_latency))"));
        assert!(json.contains("histogram_mean(scheduler_runqueue_latency)\""));
        assert!(json.contains("sum(histogram_irate(scheduler_offcpu))"));
        assert!(json.contains("histogram_mean(scheduler_offcpu)\""));
        assert!(json.contains("sum(histogram_irate(scheduler_running))"));
        assert!(json.contains("histogram_mean(scheduler_running)\""));
        assert!(json.contains("sum(histogram_irate(scheduler_uninterruptible))"));
        assert!(json.contains("histogram_mean(scheduler_uninterruptible)\""));
        assert!(json.contains("sum(irate(scheduler_uninterruptible_wait[5m])) / 1000000000"));
        // runqueue_wait must NOT become a rate source.
        assert!(!json.contains("histogram_irate(scheduler_runqueue_wait"));
        // percentile histograms still present
        assert!(json.contains("scheduler_runqueue_latency"));
        assert!(json.contains("scheduler_offcpu"));
        assert!(json.contains("scheduler_running"));
    }

    #[test]
    fn process_lifecycle_is_plotted() {
        let view = generate(&MemoryStore::builder().build(), vec![]);
        let json = serde_json::to_string(&view).unwrap();
        assert!(json.contains("sum(irate(task_create[5m]))"));
        assert!(json.contains("sum(irate(process_exec[5m]))"));
        assert!(json.contains("sum by (cause) (irate(process_exit[5m]))"));
    }
}
