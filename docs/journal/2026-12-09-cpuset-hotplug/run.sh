#!/bin/bash
# Hotplug procedure, run as root on the host. $1 = output dir, $2 = .deb file name.
set -u
OUT=$1
DEB=$2
CG=/sys/fs/cgroup
CPU1=/sys/devices/system/cpu/cpu1/online
log() { echo "-- $(date -u +%FT%T.%NZ) $*"; }
cd "$OUT" || exit 2

log host
uname -a; nproc; grep PRETTY /etc/os-release; stat -fc %T $CG
if [ ! -e $CPU1 ]; then echo "NO $CPU1"; exit 3; fi
cat $CPU1

log install
export DEBIAN_FRONTEND=noninteractive
apt-get update -q >/dev/null
apt-get install -y -q curl bpftool >/dev/null || { echo "APT FAILED"; exit 4; }
curl -fsSLO "https://github.com/iopsystems/rezolus/releases/download/v6.0.0-alpha.201/$DEB" || { echo "DOWNLOAD FAILED"; exit 4; }
sha256sum "$DEB"
apt-get install -y -q "./$DEB" >/dev/null || { echo "DEB INSTALL FAILED"; exit 4; }
rezolus --version | tee version.txt
systemctl stop rezolus || true
cp /etc/rezolus/agent.toml agent.toml.orig
# No-op: the packaged agent.toml has no level line, so the agent ran at its
# default level. Debug logging needs a file in /etc/rezolus/agent.d/.
sed -i 's/^level = "info"/level = "debug"/' /etc/rezolus/agent.toml
grep -n '^level' /etc/rezolus/agent.toml
grep -c cpuset_update_active_cpus /proc/kallsyms | sed 's/^/kallsyms cpuset_update_active_cpus: /'
grep -c cpuset_hotplug_workfn /proc/kallsyms | sed 's/^/kallsyms cpuset_hotplug_workfn: /'

log cgroups
echo "root subtree_control before: $(cat $CG/cgroup.subtree_control)"
echo +cpuset > $CG/cgroup.subtree_control || { echo "ROOT CPUSET FAILED"; exit 5; }
mkdir -p $CG/hotplug-test
echo +cpuset > $CG/hotplug-test/cgroup.subtree_control || { echo "HOTPLUG CPUSET FAILED"; exit 5; }
mkdir -p $CG/hotplug-test/A $CG/hotplug-test/B $CG/hotplug-test/C
echo 0-1 > $CG/hotplug-test/A/cpuset.cpus || exit 5
echo 1 > $CG/hotplug-test/B/cpuset.cpus || exit 5
echo 0 > $CG/hotplug-test/C/cpuset.cpus || exit 5
for f in $(find $CG -name cpuset.cpus.effective); do echo "$f $(cat $f)"; done

# Once a second: every cpuset.cpus.effective, isolated, online, cpuset_changes.
sample() {
  while :; do
    t=$(date +%s.%N)
    for f in $(find $CG -name cpuset.cpus.effective); do echo "$t cg ${f#$CG} $(cat $f)"; done
    echo "$t isolated [$(cat /sys/devices/system/cpu/isolated)]"
    echo "$t online $(cat /sys/devices/system/cpu/online)"
    echo "$t changes $(bpftool -j map dump name cpuset_changes 2>&1 | tr -d '\n ')"
    sleep 1
  done
}
sample > sysfs.log 2>&1 &
SAMPLER=$!

log agent start
systemctl start rezolus
for i in $(seq 1 60); do curl -sf -o /dev/null http://localhost:4241/status && break; sleep 1; done
curl -s http://localhost:4241/status > status_start.json
rezolus status --json > status_cli_start.json 2>&1; echo "rezolus status exit $?"
bpftool prog show > progs.txt
grep -E 'cpuset_upd|cpuset_hot' progs.txt || echo "NO HOTPLUG PROG IN bpftool prog show"

log record start
rezolus record --interval 1s -o "$OUT/run.dendro" > record.log 2>&1 &
REC=$!
sleep 20
log "quiet hold start $(date +%s.%N)"
echo "quiet_start $(date +%s.%N)" > events.txt
sleep 60
echo "quiet_end $(date +%s.%N)" >> events.txt
log "quiet hold end"

fail=0
for i in 1 2 3 4 5; do
  echo "c$i offline_begin $(date +%s.%N)" >> events.txt
  echo 0 > $CPU1; rc=$?
  echo "c$i offline_done $(date +%s.%N) rc=$rc" >> events.txt
  log "cycle $i offline rc=$rc online=$(cat /sys/devices/system/cpu/online)"
  if [ $rc != 0 ]; then fail=1; fi
  sleep 30
  echo "c$i online_begin $(date +%s.%N)" >> events.txt
  echo 1 > $CPU1; rc=$?
  echo "c$i online_done $(date +%s.%N) rc=$rc" >> events.txt
  log "cycle $i online rc=$rc online=$(cat /sys/devices/system/cpu/online)"
  if [ $rc != 0 ]; then fail=1; fi
  sleep 30
done

log record stop
kill -INT $REC; wait $REC; echo "record exit $?" | tee -a events.txt
kill $SAMPLER
curl -s http://localhost:4241/status > status_end.json
journalctl -u rezolus --no-pager -o short-iso-precise > agent.log
grep -E 'cpu_bandwidth' agent.log | head -40
rezolus mcp query run.dendro 'cgroup_cpuset_cpus' > q_cpuset.txt 2>&1
rezolus mcp query run.dendro 'cpu_usage{isolated="true"}' > q_isolated_true.txt 2>&1
rezolus mcp query run.dendro 'count by (isolated) (cpu_usage)' > q_isolated_count.txt 2>&1
rezolus mcp describe-recording run.dendro > describe.txt 2>&1
head -c 3000 q_cpuset.txt
cat q_isolated_count.txt | head -20
cat events.txt
exit $fail
