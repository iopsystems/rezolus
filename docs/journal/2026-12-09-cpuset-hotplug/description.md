# cpuset_cpus and isolated label across CPU hotplug, kernel 6.12

The context was created on 2026-12-09 with this description, before any
experiment in it was submitted. The description was edited after the runs, so
its timestamp does not show when the B bullet was written. That bullet is not
part of the prediction as filed, which predicted that every cgroup containing
CPU 1 would drop by one.

## Question
On kernel 6.12 (Debian 13, cgroup v2), x86 and arm64: does rezolus `cgroup_cpuset_cpus`
follow CPU 1 going offline and back online, for every cgroup, within one walker
interval (10 s) plus one refresh? Does `cpu_usage` keep `isolated="false"` on every CPU
throughout?

Build: rezolus v6.0.0-alpha.201 GitHub release .deb (includes the cpuset walker and the
isolated label).

## Arms (only the architecture varies)
1. x86: tag ec2-c7i-large (c7i.large, 2 vCPU, on-demand), Debian 13 amd64 image.
2. arm64: tag ec2-c6g-large-spot (c6g.large, 2 vCPU, spot), Debian 13 arm64 image.

One job per arm, identical script:
- cgroup v2: parent `hotplug-test` with cpuset enabled; children A cpuset 0-1, B cpuset 1, C cpuset 0.
- agent (log level debug) + `rezolus record --interval 1s`.
- 60 s quiet hold (control), then 5 cycles: offline CPU 1, hold 30 s, online CPU 1, hold 30 s.
- once a second: every cgroup's cpuset.cpus.effective, /sys/devices/system/cpu/{isolated,online},
  and the BPF map `cpuset_changes` (bpftool).

## Prediction
- At least one "cpuset: CPU hotplug" hook attaches on each arm (expected:
  `cpuset_update_active_cpus`; `cpuset_hotplug_workfn` is not expected in 6.12).
- After `echo 0 > cpu1/online`, every published cgroup whose effective set contained CPU 1
  reports one fewer CPU, matching sysfs, within 10 s + one refresh (1 s here); after
  `echo 1`, every value returns to its pre-offline value within the same bound.
- Exception, not in the prediction as filed: B (cpuset 1) on cgroup v2 inherits its
  parent's effective set when CPU 1 is offline, so its effective set should go 1 -> 0
  and its count stay 1. The check for every cgroup is metric == CPU count of sysfs
  `cpuset.cpus.effective`; B gives no latency sample.
- `isolated` stays "false" on every CPU (no isolcpus= on these hosts).

## Control
- C (cpuset 0) does not contain CPU 1: its value must not change in any cycle.
- 60 s quiet hold before the first cycle: `cpuset_changes` flat and no walk logged.

## Refuted by
- a metric value that differs from the sysfs count after the bound;
- no hotplug hook attaching on 6.12;
- a value that never updates without some other cpuset event to trigger a walk;
- any `isolated="true"` series.
