"""Compare rezolus cgroup_cpuset_cpus against the sysfs log of run.sh.

usage: python3 -I analyze.py OUTDIR VIEWER_URL [PARENT]
OUTDIR is the extracted out/ of one arm; VIEWER_URL a `rezolus view OUTDIR/run.dendro`.
PARENT is the cgroup parent the run used (default /hotplug-test; the first
runs used another name).
"""
import json, sys, urllib.parse, urllib.request
from collections import defaultdict

out, url = sys.argv[1], sys.argv[2]
PARENT = sys.argv[3] if len(sys.argv) > 3 else "/hotplug-test"
STEP = 0.1
BOUND = 11.0  # walker interval 10 s + one 1 s refresh

def cpus(s):
    n = 0
    for part in s.split(","):
        part = part.strip()
        if not part:
            continue
        a, _, b = part.partition("-")
        n += (int(b) - int(a) + 1) if b else 1
    return n

ev = {}
for line in open(f"{out}/events.txt"):
    f = line.split()
    if len(f) >= 2 and f[0] != "record":
        ev[f[0] + ("" if f[0].startswith("quiet") else " " + f[1])] = float(f[1] if f[0].startswith("quiet") else f[2])
begins = {}
for line in open(f"{out}/events.txt"):
    f = line.split()
    if len(f) >= 3 and f[1] in ("offline_begin", "online_begin"):
        begins[f[0] + " " + f[1].split("_")[0]] = float(f[2])
trans = []
for i in range(1, 6):
    trans.append((f"c{i} offline", ev[f"c{i} offline_done"]))
    trans.append((f"c{i} online", ev[f"c{i} online_done"]))
qs, qe = ev["quiet_start"], ev["quiet_end"]

sysfs = defaultdict(list)  # path -> [(t, count, raw)]
iso, changes = [], []
for line in open(f"{out}/sysfs.log"):
    f = line.rstrip("\n").split(" ", 3)
    if len(f) < 3:
        continue
    t = float(f[0])
    if f[1] == "cg":
        path = f[2].rsplit("/cpuset.cpus.effective", 1)[0] or "/"
        raw = f[3] if len(f) > 3 else ""
        sysfs[path].append((t, cpus(raw), raw))
    elif f[1] == "isolated":
        iso.append((t, " ".join(f[2:])))
    elif f[1] == "changes":
        try:
            changes.append((t, json.loads(" ".join(f[2:]))[0]["formatted"]["value"]))
        except Exception:
            pass

def q(expr, start, end):
    p = urllib.parse.urlencode({"query": expr, "start": start, "end": end, "step": STEP})
    return json.load(urllib.request.urlopen(f"{url}/api/v1/query_range?{p}"))["data"]["result"]

start, end = qs - 30, trans[-1][1] + 30
met = {}
for s in q("cgroup_cpuset_cpus", start, end):
    met[s["metric"]["path"]] = [(float(t), float(v)) for t, v in s["values"]]

# sysfs is sampled once a second; a cgroup is live at t when it was read
# within 1.5 s before t and had been read by t. A removed cgroup keeps its last
# sysfs value, and the last metric value, forever; comparing those is not a check.
first_seen = {p: min(ts for ts, _, _ in v) for p, v in sysfs.items()}
last_seen = {p: max(ts for ts, _, _ in v) for p, v in sysfs.items()}

def live(p, t):
    return first_seen[p] <= t <= last_seen[p] + 1.5

def at(series, t):
    v = None
    for ts, x in series:
        if ts <= t:
            v = x
        else:
            break
    return v

def sys_at(path, t):
    return at([(ts, c) for ts, c, _ in sysfs[path]], t)

print(f"== {out}")
need = [PARENT + "/" + c for c in "ABC"]
absent = [p for p in need if p not in sysfs]
if absent:
    sys.exit(f"error: {absent} never appear in {out}/sysfs.log; pass the run's parent cgroup as the third argument "
             f"(seen: {sorted(p for p in sysfs if p.endswith('/C'))})")
paths_sys = sorted(p for p in sysfs if p != "/")
missing = [p for p in paths_sys if p not in met]
extra = [p for p in met if p not in sysfs]
print(f"cgroups in sysfs (excluding root): {len(paths_sys)}; published: {len(met)}; "
      f"in sysfs, not published: {missing}; published, not in sysfs: {extra}")

# 1. After the bound, every published cgroup equals sysfs: check at T+BOUND
#    and at the end of each hold (next transition - 0.5 s).
mism = []
checks = 0
stale = 0
bounds = [t for _, t in trans] + [end - 25]
for k, (name, t) in enumerate(trans):
    for when in (t + BOUND, bounds[k + 1] - 0.5):
        for p in paths_sys:
            if p not in met:
                continue
            if not live(p, when):
                stale += 1
                continue
            m, s = at(met[p], when), sys_at(p, when)
            checks += 1
            if m is None or s is None or m != s:
                mism.append((name, round(when - t, 1), p, m, s))
live_paths = sorted({p for p in paths_sys if p in met and live(p, trans[-1][1])})
print(f"metric == sysfs checks (live cgroups only): {checks}, mismatches: {len(mism)}; "
      f"skipped as not live in sysfs at the check time: {stale}; "
      f"cgroups live at the last transition: {len(live_paths)}; "
      f"cgroups ever checked: {len({p for p in paths_sys if p in met and any(live(p, t) for _, t in trans)})}")
for x in mism[:20]:
    print("  MISMATCH", x)

# 1b. Every query point, every live cgroup: the metric against sysfs, and the
# longest time after the start of a hotplug write at which any point disagrees.
wb = sorted(begins.values())
pts = disagree = 0
worst = 0.0
t = qs  # from the start of the quiet hold, after the agent's startup churn
while t <= end:
    for p in paths_sys:
        if p not in met or not live(p, t):
            continue
        m, s = at(met[p], t), sys_at(p, t)
        pts += 1
        if m != s:
            disagree += 1
            prior = [b for b in wb if b <= t]
            worst = max(worst, t - prior[-1]) if prior else float("inf")
    t = round(t + STEP, 6)
print(f"every-point check, step {STEP} s: {pts} comparisons, {disagree} disagree; "
      f"latest disagreement {worst:.2f} s after the start of a write")

# 2. Per transition: the cgroups whose count changed and the latency.
lat_all = []
print("transition | changed cgroups | before->after (A,B,C,parent) | latency min..max s")
for name, t in trans:
    lats, changed = [], 0
    for p in paths_sys:
        if p not in met:
            continue
        b, a = sys_at(p, t - 0.5), sys_at(p, t + 1.5)
        if b == a:
            continue
        changed += 1
        first = next((ts for ts, v in met[p] if ts >= t and v == a), None)
        lats.append(None if first is None else first - t)
    vals = []
    for p in (PARENT + "/A", PARENT + "/B", PARENT + "/C", PARENT):
        vals.append(f"{sys_at(p, t - 0.5)}->{sys_at(p, t + 1.5)} m{at(met.get(p, []), t - 0.5)}->{at(met.get(p, []), t + BOUND)}")
    good = [x for x in lats if x is not None]
    lat_all += good
    print(f"{name} | {changed} | {'; '.join(vals)} | "
          f"{min(good):.1f}..{max(good):.1f} (never updated: {lats.count(None)})" if good else f"{name} | {changed} | none")
    raws = {p: [r for ts, _, r in sysfs[p] if t < ts < t + 2][:1] for p in (PARENT + "/A", PARENT + "/B", PARENT + "/C")}
    print("   sysfs effective after:", raws)
if lat_all:
    print(f"latency over all changed cgroups, all transitions: min {min(lat_all):.1f} s, max {max(lat_all):.1f} s, n={len(lat_all)}")
# Latency per transition taken as the first changed cgroup to update, and the last.
# 3. Control C.
cvals = sorted({v for _, v in met.get(PARENT + "/C", [])})
craw = sorted({r for _, _, r in sysfs[PARENT + "/C"]})
print(f"control C: metric values {cvals}, sysfs values {craw}")
# 4. Quiet hold.
qch = sorted({v for t, v in changes if qs <= t <= qe})
print(f"quiet hold {qe - qs:.0f} s: cpuset_changes values {qch}")
per = []
for name, t in trans:
    b = at(changes, t - 0.2); a = at(changes, t + 1.5)
    per.append(a - b if a is not None and b is not None else None)
print(f"cpuset_changes increase per transition: {per}")
print(f"cpuset_changes first/last: {changes[0][1]} / {changes[-1][1]}")
# 5. isolated.
print(f"sysfs isolated values: {sorted({v for _, v in iso})}")
for s in q("count by (isolated) (irate(cpu_usage[5s]))", start, end):
    vs = [float(v) for _, v in s["values"]]
    print(f"cpu_usage series by isolated={s['metric'].get('isolated')}: count min {min(vs)} max {max(vs)} points {len(vs)}")
for s in q("count by (isolated, id) (irate(cpu_usage[5s]))", start, end):
    print(f"  id={s['metric'].get('id')} isolated={s['metric'].get('isolated')} points={len(s['values'])}")
