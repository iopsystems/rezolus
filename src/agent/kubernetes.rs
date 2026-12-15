//! Kubernetes names for cgroups.
//!
//! On a Kubernetes node the kubelet puts every pod in a cgroup of its own and
//! every container in a cgroup below it, but the cgroup tree carries only
//! ids. This module gives the per-cgroup metrics the names:
//!
//! * From the cgroup path: `qos` (`guaranteed`, `burstable` or
//!   `besteffort`), `pod_uid` and, for a container's cgroup, `container_id`.
//!   [`parse_cgroup`] reads both kubelet layouts: the systemd cgroup driver's
//!   (`/kubepods.slice/kubepods-burstable.slice/kubepods-burstable-pod<uid>.slice/cri-containerd-<id>.scope`,
//!   with `crio-` for CRI-O and `docker-` for cri-dockerd) and the cgroupfs
//!   driver's (`/kubepods/burstable/pod<uid>/<id>`).
//! * From the kubelet's log directories: `namespace`, `pod` and, for a
//!   container, `container`. The kubelet links every container's log as
//!   `/var/log/containers/<pod>_<namespace>_<container>-<container id>.log`
//!   and keeps each pod's logs in `/var/log/pods/<namespace>_<pod>_<pod uid>/`,
//!   whatever the runtime. Pod names and namespaces cannot contain `_`, so the
//!   names parse unambiguously ([`parse_container_log`], [`parse_pod_dir`]).
//!   Reading them needs only the directories: no runtime socket and no
//!   credentials. A kubelet whose `podLogsDir` is moved, or a runtime that
//!   does not use the kubelet's log layout, leaves the names unresolved and
//!   the ids published.
//!
//! The ids are known when the cgroup is created; the names only once the
//! kubelet has linked the log, which is after the container's cgroup exists.
//! A cgroup labelled before its names are known is kept in a pending list and
//! labelled again by [`retry`] once they are. The labels change then, so the
//! cgroup's slot gets a new `__uid__` and its series before and after are two
//! series. A pod recreated under the same name has a new pod UID and new
//! container ids, and new cgroups, so it is a new series too.
//!
//! The directories are read only when a name is missing (a new cgroup, or
//! one pending) and either directory's mtime has moved since the last read:
//! a symlink added or removed in `/var/log/containers`, a pod directory in
//! `/var/log/pods`, or changed within a second of the last read (directory
//! mtimes come from a coarse clock, so a change in the same tick as a read
//! leaves the mtime as it was). The mtimes are checked at most once per
//! [`RESCAN_INTERVAL`], so the reads cost at most two `stat` calls and two
//! directory listings per second however many cgroups ask, and the pending
//! list is looked up again only after a read. A cgroup that never gets a log
//! (a pod's sandbox container, which has a cgroup and no log) stays pending,
//! labelled with its pod's names and its ids, so on a Kubernetes node the
//! pending list is never empty while a pod runs and [`retry`] takes the lock
//! on each BPF refresh. Names once assigned are never taken back: when the
//! kubelet removes a deleted pod's log directory, a cgroup still pending keeps
//! the names it has and leaves the pending list ([`loses_names`]). A BPF
//! cgroup slot is never released (it is reassigned when the kernel reuses the
//! cgroup id), so a removed sandbox's slot keeps its last labels until then.
//! These reads run on the thread of whichever sampler asks: the BPF cgroup
//! samplers' refresh threads, the cpuset walker's thread and
//! `memory_cgroup`'s blocking worker. At one listing per second of a few
//! hundred entries they are not throttled further (principle 17).
//!
//! One resolver serves every cgroup sampler: the BPF ones through
//! [`assign`] (from `process_cgroup_info`), the cpuset walker through
//! [`assign`] and [`release`], and `memory_cgroup`, which writes its own
//! metadata, through [`labels`].

#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

use metriken::group::SlotIdentity;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

/// The kubelet's container log symlinks.
pub const CONTAINERS_DIR: &str = "/var/log/containers";

/// The kubelet's per-pod log directories.
pub const PODS_DIR: &str = "/var/log/pods";

/// The least time between two reads of the log directories for the pending
/// list.
pub const RESCAN_INTERVAL: Duration = Duration::from_secs(1);

/// The fewest hex digits of a container id or pod UID matched by prefix. The
/// BPF samplers see each path component cut to 63 bytes, which leaves 48 of
/// a containerd id's 64 digits.
const MIN_ID_PREFIX: usize = 12;

/// A pod's QoS class, from its cgroup's place in the tree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Qos {
    Guaranteed,
    Burstable,
    BestEffort,
}

impl Qos {
    pub fn as_str(self) -> &'static str {
        match self {
            Qos::Guaranteed => "guaranteed",
            Qos::Burstable => "burstable",
            Qos::BestEffort => "besteffort",
        }
    }
}

/// What a Kubernetes cgroup's path says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KubeCgroup {
    pub qos: Qos,
    /// The pod UID with `-` separators, as the API spells it, or as much of
    /// it as the path held.
    pub pod_uid: String,
    /// The container id (lowercase hex) for a container's cgroup, or as much
    /// of it as the path held; `None` for the pod's own cgroup.
    pub container_id: Option<String>,
}

/// Parse a cgroup path, or the display `name` the cgroup samplers give it
/// (its last three components, after `...` when it is deeper). Only the last
/// three components are read: a container's cgroup is the pod's cgroup's
/// child, and the pod's QoS class is in the pod's component (systemd driver)
/// or its parent's (cgroupfs driver). Each component may have been cut to 63
/// bytes; an id cut short is kept as the prefix it is.
pub fn parse_cgroup(path: &str) -> Option<KubeCgroup> {
    let parts: Vec<&str> = path.split('/').filter(|c| !c.is_empty()).collect();
    let n = parts.len();
    let last = *parts.last()?;
    let parent = n.checked_sub(2).map(|i| parts[i]);
    if let Some((qos, uid)) = pod_component(last, parent) {
        return Some(KubeCgroup {
            qos,
            pod_uid: uid,
            container_id: None,
        });
    }
    let grandparent = n.checked_sub(3).map(|i| parts[i]);
    // crun under CRI-O with the systemd cgroup manager runs the container's
    // tasks in a `container` child of the container's scope.
    if last == "container" {
        let id = container_component(parent?)?;
        let (qos, uid) = pod_component(grandparent?, None)?;
        return Some(KubeCgroup {
            qos,
            pod_uid: uid,
            container_id: Some(id),
        });
    }
    let (qos, uid) = pod_component(parent?, grandparent)?;
    let id = container_component(last)?;
    Some(KubeCgroup {
        qos,
        pod_uid: uid,
        container_id: Some(id),
    })
}

/// A pod's cgroup component, with its parent's for the cgroupfs layout:
/// `kubepods-burstable-pod<uid>.slice`, `kubepods-pod<uid>.slice` (any
/// prefix before `kubepods`, as kind's `kubelet-kubepods-...` has), or
/// `pod<uid>` under `burstable`, `besteffort` or `kubepods`.
fn pod_component(name: &str, parent: Option<&str>) -> Option<(Qos, String)> {
    // A cut component may have lost any part of `.slice`.
    if let Some(at) = name.rfind("kubepods-") {
        let rest = &name[at + "kubepods-".len()..];
        let rest = trim_cut_suffix(rest, ".slice");
        let (qos, uid) = if let Some(uid) = rest.strip_prefix("burstable-pod") {
            (Qos::Burstable, uid)
        } else if let Some(uid) = rest.strip_prefix("besteffort-pod") {
            (Qos::BestEffort, uid)
        } else {
            (Qos::Guaranteed, rest.strip_prefix("pod")?)
        };
        return pod_uid(uid).map(|uid| (qos, uid));
    }
    let uid = name.strip_prefix("pod")?;
    let qos = match parent? {
        "burstable" => Qos::Burstable,
        "besteffort" => Qos::BestEffort,
        "kubepods" => Qos::Guaranteed,
        _ => return None,
    };
    pod_uid(uid).map(|uid| (qos, uid))
}

/// `name` less `suffix`, or less the leading part of `suffix` it ends with,
/// for a component cut short: `x.sli` is `x`, and so is `x.`.
fn trim_cut_suffix<'a>(name: &'a str, suffix: &str) -> &'a str {
    for len in (1..=suffix.len()).rev() {
        if let Some(stripped) = name.strip_suffix(&suffix[..len]) {
            return stripped;
        }
    }
    name
}

/// A pod UID from a cgroup component: hex digits with `-` (cgroupfs) or `_`
/// (systemd, which reserves `-`) between groups. A static pod's UID is 32
/// hex digits with no separators.
fn pod_uid(uid: &str) -> Option<String> {
    let digits = uid.chars().filter(|c| c.is_ascii_hexdigit()).count();
    let valid = uid
        .chars()
        .all(|c| c.is_ascii_hexdigit() || c == '-' || c == '_');
    (valid && digits >= MIN_ID_PREFIX).then(|| uid.replace('_', "-").to_ascii_lowercase())
}

/// A container's cgroup component: `<prefix><id>.scope` for the systemd
/// driver, with prefix `cri-containerd-`, `crio-` or `docker-`, or the bare
/// id for the cgroupfs driver. CRI-O's `crio-conmon-<id>.scope` is the
/// monitor, not the container, and is not matched.
fn container_component(name: &str) -> Option<String> {
    let name = trim_cut_suffix(name, ".scope");
    let id = ["cri-containerd-", "crio-", "docker-"]
        .iter()
        .find_map(|prefix| name.strip_prefix(prefix))
        .unwrap_or(name);
    let valid = id.len() >= MIN_ID_PREFIX && id.len() <= 64 && is_hex(id);
    valid.then(|| id.to_ascii_lowercase())
}

fn is_hex(s: &str) -> bool {
    s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// A container's names, from its log symlink.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContainerNames {
    pub namespace: String,
    pub pod: String,
    pub container: String,
}

/// Parse `<pod>_<namespace>_<container>-<64 hex digit id>.log`, the name of a
/// symlink in `/var/log/containers`, to the container id and its names.
pub fn parse_container_log(file: &str) -> Option<(String, ContainerNames)> {
    let stem = file.strip_suffix(".log")?;
    let split = stem.len().checked_sub(65)?;
    let (names, id) = (stem.get(..split)?, stem.get(split..)?);
    let id = id.strip_prefix('-')?;
    if !is_hex(id) {
        return None;
    }
    let mut parts = names.split('_');
    let (pod, namespace, container) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some() || pod.is_empty() || namespace.is_empty() || container.is_empty() {
        return None;
    }
    Some((
        id.to_ascii_lowercase(),
        ContainerNames {
            namespace: namespace.to_string(),
            pod: pod.to_string(),
            container: container.to_string(),
        },
    ))
}

/// Parse `<namespace>_<pod>_<pod uid>`, a directory in `/var/log/pods`, to
/// the pod UID and the pod's `(namespace, name)`.
pub fn parse_pod_dir(dir: &str) -> Option<(String, (String, String))> {
    let mut parts = dir.split('_');
    let (namespace, pod, uid) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some() || namespace.is_empty() || pod.is_empty() {
        return None;
    }
    let valid = uid.len() >= 32 && uid.chars().all(|c| c.is_ascii_hexdigit() || c == '-');
    valid.then(|| {
        (
            uid.to_ascii_lowercase(),
            (namespace.to_string(), pod.to_string()),
        )
    })
}

/// The names read from the log directories, by id.
#[derive(Default)]
struct Names {
    containers: BTreeMap<String, ContainerNames>,
    pods: BTreeMap<String, (String, String)>,
}

/// The entry of `map` whose key starts with `prefix`, when exactly one does.
fn by_prefix<'a, V>(map: &'a BTreeMap<String, V>, prefix: &str) -> Option<(&'a str, &'a V)> {
    let mut range = map
        .range(prefix.to_string()..)
        .take_while(|(k, _)| k.starts_with(prefix));
    let found = range.next()?;
    range
        .next()
        .is_none()
        .then_some((found.0.as_str(), found.1))
}

/// The labels the names add, and whether every name the cgroup can have was
/// found: the pod's, and the container's for a container's cgroup.
fn kube_labels(names: &Names, kube: &KubeCgroup) -> (BTreeMap<String, String>, bool) {
    let mut labels = BTreeMap::from([("qos".to_string(), kube.qos.as_str().to_string())]);
    let pod = by_prefix(&names.pods, &kube.pod_uid);
    let pod_uid = pod.map(|(uid, _)| uid).unwrap_or(&kube.pod_uid);
    labels.insert("pod_uid".to_string(), pod_uid.to_string());
    let mut complete = pod.is_some();
    if let Some((_, (namespace, name))) = pod {
        labels.insert("namespace".to_string(), namespace.clone());
        labels.insert("pod".to_string(), name.clone());
    }
    if let Some(id) = &kube.container_id {
        match by_prefix(&names.containers, id) {
            Some((full, c)) => {
                labels.insert("container_id".to_string(), full.to_string());
                labels.insert("namespace".to_string(), c.namespace.clone());
                labels.insert("pod".to_string(), c.pod.clone());
                labels.insert("container".to_string(), c.container.clone());
                complete = true;
            }
            None => {
                labels.insert("container_id".to_string(), id.clone());
                complete = false;
            }
        }
    }
    (labels, complete)
}

/// A cgroup labelled before its names were known.
struct Pending {
    identity: &'static SlotIdentity,
    slot: usize,
    base: BTreeMap<String, String>,
    kube: KubeCgroup,
    /// The labels last assigned.
    labels: BTreeMap<String, String>,
}

/// The names, where they are read from, and the cgroups waiting for theirs.
pub(crate) struct Resolver {
    containers_dir: PathBuf,
    pods_dir: PathBuf,
    names: Names,
    /// The directories' mtimes at the last read, `None` before the first.
    read_at: Option<(Option<SystemTime>, Option<SystemTime>)>,
    /// The wall-clock time of the last read.
    read_wall: Option<SystemTime>,
    /// When the mtimes were last checked, and the least time between checks.
    checked: Option<Instant>,
    interval: Duration,
    /// How many times the directories have been read, and the count at the
    /// last retry: the pending list is looked up again only after a read.
    reads: u64,
    retried_at: u64,
    pending: Vec<Pending>,
}

impl Resolver {
    pub(crate) const fn new_static() -> Self {
        Self {
            containers_dir: PathBuf::new(),
            pods_dir: PathBuf::new(),
            names: Names {
                containers: BTreeMap::new(),
                pods: BTreeMap::new(),
            },
            read_at: None,
            read_wall: None,
            checked: None,
            interval: RESCAN_INTERVAL,
            reads: 0,
            retried_at: 0,
            pending: Vec::new(),
        }
    }

    #[cfg(test)]
    fn new(log_root: &Path) -> Self {
        let mut r = Self::new_static();
        r.containers_dir = log_root.join("containers");
        r.pods_dir = log_root.join("pods");
        r.interval = Duration::ZERO;
        r
    }

    fn dirs(&mut self) {
        if self.containers_dir.as_os_str().is_empty() {
            self.containers_dir = PathBuf::from(CONTAINERS_DIR);
            self.pods_dir = PathBuf::from(PODS_DIR);
        }
    }

    /// Read the directories again if either has changed since the last read.
    /// The mtimes are checked at most once per `interval`, whoever asks.
    fn rescan(&mut self) {
        if self.checked.is_some_and(|t| t.elapsed() < self.interval) {
            return;
        }
        self.checked = Some(Instant::now());
        self.dirs();
        let mtime = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
        let now = (mtime(&self.containers_dir), mtime(&self.pods_dir));
        // A directory changed within a second of the last read may have
        // changed again in the same clock tick (directory mtimes come from a
        // coarse clock), leaving its mtime equal: read it again.
        let recent = |m: Option<SystemTime>| {
            m.zip(self.read_wall)
                .is_some_and(|(m, read)| m + Duration::from_secs(1) >= read)
        };
        if self.read_at == Some(now) && !recent(now.0) && !recent(now.1) {
            return;
        }
        let wall = SystemTime::now();
        let start = Instant::now();
        // An absent directory has no names. Any other failure (no file
        // descriptors, no memory) says nothing about the pods, so the names
        // read before are kept and the read is not counted: the next check
        // reads again, and no pending cgroup is relabelled from a listing
        // that failed.
        // An error partway through a listing is a failed listing too: a
        // shorter list would read as pods that are gone.
        let names = |dir: &Path| -> Option<Vec<String>> {
            let listed = std::fs::read_dir(dir).and_then(|entries| {
                entries
                    .filter_map(|e| match e {
                        Ok(e) => e.file_name().into_string().ok().map(Ok),
                        Err(e) => Some(Err(e)),
                    })
                    .collect::<std::io::Result<Vec<String>>>()
            });
            match listed {
                Ok(names) => Some(names),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(Vec::new()),
                Err(e) => {
                    tracing::debug!("kubernetes: cannot list {}: {e}", dir.display());
                    None
                }
            }
        };
        let (Some(containers), Some(pods)) = (names(&self.containers_dir), names(&self.pods_dir))
        else {
            return;
        };
        self.names.containers = containers
            .iter()
            .filter_map(|f| parse_container_log(f))
            .collect();
        self.names.pods = pods.iter().filter_map(|d| parse_pod_dir(d)).collect();
        self.read_at = Some(now);
        self.read_wall = Some(wall);
        self.reads += 1;
        tracing::debug!(
            "kubernetes: read {} containers and {} pods in {} us",
            self.names.containers.len(),
            self.names.pods.len(),
            start.elapsed().as_micros()
        );
    }

    /// The labels for a cgroup whose own labels are `base`: `base`, plus the
    /// Kubernetes labels when its path is a pod's or a container's. The
    /// second value is false when a name is still unknown.
    fn labels(&mut self, base: &BTreeMap<String, String>) -> (BTreeMap<String, String>, bool) {
        let Some(kube) = cgroup_of(base) else {
            return (base.clone(), true);
        };
        let (mut labels, mut complete) = kube_labels(&self.names, &kube);
        if !complete {
            self.rescan();
            (labels, complete) = kube_labels(&self.names, &kube);
        }
        labels.extend(base.clone());
        (labels, complete)
    }

    fn assign(
        &mut self,
        identity: &'static SlotIdentity,
        slot: usize,
        base: BTreeMap<String, String>,
    ) {
        self.forget(identity, slot);
        let (labels, complete) = self.labels(&base);
        if !complete {
            if let Some(kube) = cgroup_of(&base) {
                self.pending.push(Pending {
                    identity,
                    slot,
                    base,
                    kube,
                    labels: labels.clone(),
                });
            }
        }
        identity.assign(slot, labels);
    }

    fn forget(&mut self, identity: &'static SlotIdentity, slot: usize) {
        self.pending
            .retain(|p| !(std::ptr::eq(p.identity, identity) && p.slot == slot));
    }

    /// Label again each pending cgroup whose labels changed with the last
    /// read: a container whose link appeared, or a sandbox whose pod's
    /// directory did. A cgroup stays pending until every name is known.
    fn retry(&mut self) {
        if self.pending.is_empty() {
            return;
        }
        self.rescan();
        if self.reads == self.retried_at {
            return;
        }
        self.retried_at = self.reads;
        let names = &self.names;
        self.pending.retain_mut(|p| {
            let (mut labels, complete) = kube_labels(names, &p.kube);
            labels.extend(p.base.clone());
            if loses_names(|k| p.labels.contains_key(k), &labels) {
                // The kubelet removed the pod's log directory: the pod is
                // gone. Keep the names it had and stop waiting.
                return false;
            }
            if labels != p.labels {
                p.identity.assign(p.slot, labels.clone());
                p.labels = labels;
            }
            !complete
        });
    }
}

/// The labels holding names, which are never taken back once assigned.
const NAME_KEYS: [&str; 3] = ["namespace", "pod", "container"];

/// Whether `new` lacks a name the old labels had (`had` asks them). A
/// cgroup's names go away only when the kubelet removes its pod's logs, after
/// the pod is gone; relabelling it then would start a new series with fewer
/// labels. A listing that fails is not a removal: `Resolver::rescan` keeps
/// the names it read before.
pub(crate) fn loses_names(had: impl Fn(&str) -> bool, new: &BTreeMap<String, String>) -> bool {
    NAME_KEYS.iter().any(|k| had(k) && !new.contains_key(*k))
}

/// The cgroup a label set names: its `path` when it has one, which is never
/// cut short, else its `name`.
fn cgroup_of(base: &BTreeMap<String, String>) -> Option<KubeCgroup> {
    base.get("path")
        .or_else(|| base.get("name"))
        .and_then(|p| parse_cgroup(p))
}

static RESOLVER: Mutex<Resolver> = Mutex::new(Resolver::new_static());

/// How many cgroups are pending, so [`retry`] costs one load when none is.
static PENDING: AtomicUsize = AtomicUsize::new(0);

fn resolver() -> std::sync::MutexGuard<'static, Resolver> {
    RESOLVER.lock().unwrap_or_else(|e| e.into_inner())
}

/// Assign `slot` of `identity` the cgroup labels `base`, with the Kubernetes
/// labels when the cgroup is a pod's or a container's. A cgroup whose names
/// are not known yet is labelled again by [`retry`] once they are.
///
/// Every assignment to and release of a slot of an identity this labels must
/// go through [`assign`] and [`release`], whose lock keeps [`retry`] from
/// relabelling a slot that changed hands.
pub(crate) fn assign(identity: &'static SlotIdentity, slot: usize, base: BTreeMap<String, String>) {
    let mut r = resolver();
    r.assign(identity, slot, base);
    PENDING.store(r.pending.len(), Ordering::Relaxed);
}

/// Release `slot` of `identity`, dropping it from the pending list.
pub(crate) fn release(identity: &'static SlotIdentity, slot: usize) {
    let mut r = resolver();
    r.forget(identity, slot);
    identity.release(slot);
    PENDING.store(r.pending.len(), Ordering::Relaxed);
}

/// Label again the pending cgroups whose names are now known. Called on
/// every BPF sampler's refresh: one atomic load when nothing is pending, and
/// a read of the log directories at most once per [`RESCAN_INTERVAL`], only
/// when one of them changed.
pub(crate) fn retry() {
    if PENDING.load(Ordering::Relaxed) == 0 {
        return;
    }
    // Another thread holding the lock is assigning or retrying; the next
    // refresh tries again.
    let mut r = match RESOLVER.try_lock() {
        Ok(r) => r,
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => return,
    };
    r.retry();
    PENDING.store(r.pending.len(), Ordering::Relaxed);
}

/// The labels for a cgroup whose own labels are `base`, for a sampler that
/// writes its own metadata, and whether every name was found. The caller
/// asks again for a cgroup whose names were not, on its own cadence.
pub(crate) fn labels(base: &BTreeMap<String, String>) -> (BTreeMap<String, String>, bool) {
    resolver().labels(base)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    const UID: &str = "8d3e9b8f-1c2a-4b7e-9f00-1a2b3c4d5e6f";
    const UID_SYSTEMD: &str = "8d3e9b8f_1c2a_4b7e_9f00_1a2b3c4d5e6f";

    fn container(qos: Qos, id: &str) -> Option<KubeCgroup> {
        Some(KubeCgroup {
            qos,
            pod_uid: UID.to_string(),
            container_id: Some(id.to_string()),
        })
    }

    fn pod(qos: Qos) -> Option<KubeCgroup> {
        Some(KubeCgroup {
            qos,
            pod_uid: UID.to_string(),
            container_id: None,
        })
    }

    #[test]
    fn systemd_layout_with_each_runtime_prefix() {
        for prefix in ["cri-containerd-", "crio-", "docker-"] {
            let path = format!(
                "/kubepods.slice/kubepods-burstable.slice/kubepods-burstable-pod{UID_SYSTEMD}.slice/{prefix}{ID}.scope"
            );
            assert_eq!(parse_cgroup(&path), container(Qos::Burstable, ID), "{path}");
            let path = format!(
                "/kubepods.slice/kubepods-besteffort.slice/kubepods-besteffort-pod{UID_SYSTEMD}.slice/{prefix}{ID}.scope"
            );
            assert_eq!(
                parse_cgroup(&path),
                container(Qos::BestEffort, ID),
                "{path}"
            );
            let path =
                format!("/kubepods.slice/kubepods-pod{UID_SYSTEMD}.slice/{prefix}{ID}.scope");
            assert_eq!(
                parse_cgroup(&path),
                container(Qos::Guaranteed, ID),
                "{path}"
            );
        }
    }

    #[test]
    fn systemd_pod_cgroups_have_no_container() {
        let path = format!(
            "/kubepods.slice/kubepods-burstable.slice/kubepods-burstable-pod{UID_SYSTEMD}.slice"
        );
        assert_eq!(parse_cgroup(&path), pod(Qos::Burstable));
        let path = format!("/kubepods.slice/kubepods-pod{UID_SYSTEMD}.slice");
        assert_eq!(parse_cgroup(&path), pod(Qos::Guaranteed));
        // kind nests the kubelet's tree under its own slice.
        let path = format!(
            "/kubelet.slice/kubelet-kubepods.slice/kubelet-kubepods-besteffort.slice/kubelet-kubepods-besteffort-pod{UID_SYSTEMD}.slice"
        );
        assert_eq!(parse_cgroup(&path), pod(Qos::BestEffort));
    }

    #[test]
    fn cgroupfs_layout() {
        for (qos, path) in [
            (Qos::Burstable, format!("/kubepods/burstable/pod{UID}/{ID}")),
            (
                Qos::BestEffort,
                format!("/kubepods/besteffort/pod{UID}/{ID}"),
            ),
            (Qos::Guaranteed, format!("/kubepods/pod{UID}/{ID}")),
        ] {
            assert_eq!(parse_cgroup(&path), container(qos, ID), "{path}");
        }
        assert_eq!(
            parse_cgroup(&format!("/kubepods/burstable/pod{UID}")),
            pod(Qos::Burstable)
        );
        assert_eq!(
            parse_cgroup(&format!("/kubepods/pod{UID}")),
            pod(Qos::Guaranteed)
        );
    }

    /// The BPF samplers' display name: the last three components, each cut
    /// to 63 bytes, after `...` when the cgroup is deeper.
    #[test]
    fn display_names_cut_short() {
        let cut = |s: String| s[..s.len().min(63)].to_string();
        let name = format!(
            ".../{}/{}/{}",
            cut("kubepods-besteffort.slice".into()),
            cut(format!("kubepods-besteffort-pod{UID_SYSTEMD}.slice")),
            cut(format!("cri-containerd-{ID}.scope")),
        );
        assert_eq!(
            parse_cgroup(&name),
            container(Qos::BestEffort, &ID[..48]),
            "{name}"
        );
        let name = format!(".../burstable/pod{UID}/{}", cut(ID.to_string()));
        assert_eq!(parse_cgroup(&name), container(Qos::Burstable, &ID[..63]));
        // The pod component cut inside `.slice`.
        let name = format!(
            "/kubepods.slice/kubepods-besteffort.slice/{}",
            cut(format!("kubepods-besteffort-pod{UID_SYSTEMD}.slice"))
        );
        assert_eq!(parse_cgroup(&name), pod(Qos::BestEffort));
    }

    /// crun under CRI-O runs a container's tasks in a `container` child of
    /// the scope.
    #[test]
    fn crun_container_child() {
        let path = format!(
            "/kubepods.slice/kubepods-burstable.slice/kubepods-burstable-pod{UID_SYSTEMD}.slice/crio-{ID}.scope/container"
        );
        assert_eq!(parse_cgroup(&path), container(Qos::Burstable, ID));
        assert_eq!(parse_cgroup("/system.slice/foo.scope/container"), None);
    }

    #[test]
    fn other_cgroups_are_not_kubernetes() {
        for path in [
            "/",
            "/system.slice",
            "/system.slice/containerd.service",
            "/kubepods.slice",
            "/kubepods.slice/kubepods-burstable.slice",
            "/kubepods/burstable",
            "/user.slice/user-1000.slice/session-3.scope",
            "/system.slice/docker-0123456789abcdef.scope",
            // CRI-O's monitor process, beside the container.
            &format!("/kubepods.slice/kubepods-pod{UID_SYSTEMD}.slice/crio-conmon-{ID}.scope"),
            // A pod component under a parent that is no QoS class.
            &format!("/elsewhere/pod{UID}/{ID}"),
            // Too short to be an id.
            &format!("/kubepods/pod{UID}/abc"),
            &format!("/kubepods/pod{UID}/notanid"),
            "/kubepods/podxyz",
            // Hex, but too short to be a UID.
            "/kubepods/podabc123",
            // Long enough, but not hex.
            &format!("/kubepods/pod{UID}/{}", "z".repeat(64)),
        ] {
            assert_eq!(parse_cgroup(path), None, "{path}");
        }
    }

    #[test]
    fn container_log_names() {
        assert_eq!(
            parse_container_log(&format!(
                "coredns-7b98449c4-x2b9q_kube-system_coredns-{ID}.log"
            )),
            Some((
                ID.to_string(),
                ContainerNames {
                    namespace: "kube-system".into(),
                    pod: "coredns-7b98449c4-x2b9q".into(),
                    container: "coredns".into(),
                }
            ))
        );
        // `-` and `.` in every name; the container name's own `-` is not the
        // separator before the id.
        assert_eq!(
            parse_container_log(&format!("web.v2-0_team-a.prod_side-car-{ID}.log")),
            Some((
                ID.to_string(),
                ContainerNames {
                    namespace: "team-a.prod".into(),
                    pod: "web.v2-0".into(),
                    container: "side-car".into(),
                }
            ))
        );
        for bad in [
            format!("a_b_c-{ID}"),
            format!("a_b_c_{ID}.log"),
            format!("a_b-{ID}.log"),
            format!("a_b_c_d-{ID}.log"),
            format!("_b_c-{ID}.log"),
            format!("a_b_c-{}.log", &ID[1..]),
            format!("a_b_c-{}g.log", &ID[1..]),
            "short.log".to_string(),
        ] {
            assert_eq!(parse_container_log(&bad), None, "{bad}");
        }
    }

    #[test]
    fn pod_dir_names() {
        assert_eq!(
            parse_pod_dir(&format!("team-a.prod_web.v2-0_{UID}")),
            Some((UID.to_string(), ("team-a.prod".into(), "web.v2-0".into())))
        );
        // A static pod's UID: 32 hex digits.
        let hash = "0123456789abcdef0123456789abcdef";
        assert_eq!(
            parse_pod_dir(&format!("kube-system_etcd-node_{hash}")),
            Some((hash.to_string(), ("kube-system".into(), "etcd-node".into())))
        );
        for bad in [
            "ns_pod".to_string(),
            format!("ns_pod_{}", &UID[..20]),
            format!("ns_pod_x_{UID}"),
            format!("_pod_{UID}"),
            format!("ns_pod_{UID}z"),
        ] {
            assert_eq!(parse_pod_dir(&bad), None, "{bad}");
        }
    }

    #[test]
    fn prefix_lookup_needs_one_match() {
        let map = BTreeMap::from([
            ("abc1".to_string(), 1),
            ("abc2".to_string(), 2),
            ("abd".to_string(), 3),
        ]);
        assert_eq!(by_prefix(&map, "abc1"), Some(("abc1", &1)));
        assert_eq!(by_prefix(&map, "abd"), Some(("abd", &3)));
        assert_eq!(by_prefix(&map, "abc"), None);
        assert_eq!(by_prefix(&map, "abe"), None);
    }

    static TEST_GROUP: metriken::CounterGroup = metriken::CounterGroup::new(8);
    static TEST_IDENTITY: SlotIdentity = SlotIdentity::new(&[&TEST_GROUP]);

    fn link(root: &Path, name: &str) {
        std::os::unix::fs::symlink("/dev/null", root.join("containers").join(name)).unwrap();
    }

    fn touch_later(dir: &Path) {
        // Directory mtimes can be coarse; make the change visible.
        let later = SystemTime::now() + Duration::from_secs(5);
        std::fs::File::open(dir)
            .unwrap()
            .set_modified(later)
            .unwrap();
    }

    /// A container whose log symlink appears after its cgroup is labelled
    /// with its ids first and its names on a later retry.
    #[test]
    fn a_link_that_appears_later_names_the_cgroup() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("containers")).unwrap();
        std::fs::create_dir(root.path().join("pods")).unwrap();
        let mut r = Resolver::new(root.path());

        let name = format!(
            ".../kubepods-burstable.slice/kubepods-burstable-pod{UID_SYSTEMD}.slice/cri-containerd-{}",
            &ID[..48]
        );
        let base = BTreeMap::from([("name".to_string(), name.clone())]);
        r.assign(&TEST_IDENTITY, 3, base.clone());
        let labels = TEST_GROUP.load_metadata(3).unwrap();
        assert_eq!(labels["name"], name);
        assert_eq!(labels["qos"], "burstable");
        assert_eq!(labels["pod_uid"], UID);
        assert_eq!(labels["container_id"], &ID[..48]);
        assert!(!labels.contains_key("container"));
        assert_eq!(r.pending.len(), 1);
        let first_uid = TEST_IDENTITY.uid(3).unwrap();

        // Nothing changed: retry relabels nothing.
        r.retry();
        assert_eq!(TEST_IDENTITY.uid(3).unwrap(), first_uid);

        std::fs::create_dir(
            root.path()
                .join("pods")
                .join(format!("default_web-0_{UID}")),
        )
        .unwrap();
        link(root.path(), &format!("web-0_default_app-server-{ID}.log"));
        touch_later(&root.path().join("containers"));
        r.retry();
        let labels = TEST_GROUP.load_metadata(3).unwrap();
        assert_eq!(labels["namespace"], "default");
        assert_eq!(labels["pod"], "web-0");
        assert_eq!(labels["container"], "app-server");
        assert_eq!(labels["container_id"], ID);
        assert_eq!(labels["name"], name);
        assert!(r.pending.is_empty());
        assert_ne!(TEST_IDENTITY.uid(3).unwrap(), first_uid, "a new series");

        // A pod-level cgroup is complete with the pod's names.
        let pod_name = format!(
            "/kubepods.slice/kubepods-burstable.slice/kubepods-burstable-pod{UID_SYSTEMD}.slice"
        );
        r.assign(
            &TEST_IDENTITY,
            4,
            BTreeMap::from([("name".to_string(), pod_name)]),
        );
        let labels = TEST_GROUP.load_metadata(4).unwrap();
        assert_eq!(labels["pod"], "web-0");
        assert!(!labels.contains_key("container"));
        assert!(!labels.contains_key("container_id"));
        assert!(r.pending.is_empty());

        // A slot reassigned while pending is not relabelled as its old
        // occupant.
        let other = format!("/kubepods/pod{UID}/{}", "f".repeat(64));
        r.assign(
            &TEST_IDENTITY,
            5,
            BTreeMap::from([("path".to_string(), other)]),
        );
        assert_eq!(r.pending.len(), 1);
        r.assign(
            &TEST_IDENTITY,
            5,
            BTreeMap::from([("name".to_string(), "/system.slice".to_string())]),
        );
        assert!(r.pending.is_empty());
        let labels = TEST_GROUP.load_metadata(5).unwrap();
        assert!(!labels.contains_key("qos"));
    }

    /// A sandbox container has no log link, so it never completes; it still
    /// gets its pod's names when the pod's directory appears after it.
    #[test]
    fn a_sandbox_gets_its_pods_names_later() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("containers")).unwrap();
        std::fs::create_dir(root.path().join("pods")).unwrap();
        let mut r = Resolver::new(root.path());
        let sandbox = "e".repeat(64);
        let path = format!("/kubepods/besteffort/pod{UID}/{sandbox}");
        r.assign(
            &TEST_IDENTITY,
            6,
            BTreeMap::from([("path".to_string(), path)]),
        );
        assert!(!TEST_GROUP.load_metadata(6).unwrap().contains_key("pod"));
        std::fs::create_dir(root.path().join("pods").join(format!("batch_job-1_{UID}"))).unwrap();
        r.retry();
        let labels = TEST_GROUP.load_metadata(6).unwrap();
        assert_eq!(labels["namespace"], "batch");
        assert_eq!(labels["pod"], "job-1");
        assert_eq!(labels["container_id"], sandbox);
        assert!(!labels.contains_key("container"));
        assert_eq!(r.pending.len(), 1, "still waiting for a container name");
        let uid = TEST_IDENTITY.uid(6).unwrap();
        r.retry();
        assert_eq!(
            TEST_IDENTITY.uid(6).unwrap(),
            uid,
            "unchanged labels are not reassigned"
        );
    }

    /// When the kubelet removes a deleted pod's log directory, a sandbox
    /// still pending keeps its names and is not relabelled.
    #[test]
    fn a_deleted_pods_sandbox_keeps_its_names() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("containers")).unwrap();
        let pods = root.path().join("pods");
        std::fs::create_dir(&pods).unwrap();
        let pod_dir = pods.join(format!("batch_job-1_{UID}"));
        std::fs::create_dir(&pod_dir).unwrap();
        let mut r = Resolver::new(root.path());
        let path = format!("/kubepods/besteffort/pod{UID}/{}", "d".repeat(64));
        r.assign(
            &TEST_IDENTITY,
            7,
            BTreeMap::from([("path".to_string(), path)]),
        );
        let before = TEST_GROUP.load_metadata(7).unwrap();
        assert_eq!(before["pod"], "job-1");
        assert_eq!(r.pending.len(), 1);
        let uid = TEST_IDENTITY.uid(7).unwrap();

        std::fs::remove_dir(&pod_dir).unwrap();
        touch_later(&pods);
        r.retry();
        assert_eq!(TEST_GROUP.load_metadata(7).unwrap(), before);
        assert_eq!(TEST_IDENTITY.uid(7).unwrap(), uid, "not a new series");
        assert!(r.pending.is_empty(), "no longer waiting");
    }

    /// A listing that fails for a reason other than an absent directory
    /// keeps the names read before: the pending cgroup is not dropped, and
    /// a link that appears later still names it.
    #[test]
    fn a_failed_listing_does_not_drop_a_pending_cgroup() {
        let root = tempfile::tempdir().unwrap();
        let containers = root.path().join("containers");
        let pods = root.path().join("pods");
        std::fs::create_dir(&containers).unwrap();
        std::fs::create_dir(&pods).unwrap();
        std::fs::create_dir(pods.join(format!("default_web-1_{UID}"))).unwrap();
        let mut r = Resolver::new(root.path());
        let path = format!("/kubepods/burstable/pod{UID}/{ID}");
        r.assign(
            &TEST_IDENTITY,
            1,
            BTreeMap::from([("path".to_string(), path)]),
        );
        assert_eq!(TEST_GROUP.load_metadata(1).unwrap()["pod"], "web-1");
        assert_eq!(r.pending.len(), 1);

        // A file where the directory was: read_dir fails with ENOTDIR, also
        // when the tests run as root, where a chmod would not.
        let saved = root.path().join("pods.saved");
        std::fs::rename(&pods, &saved).unwrap();
        std::fs::write(&pods, b"").unwrap();
        touch_later(&containers);
        r.retry();
        assert_eq!(r.pending.len(), 1, "still waiting for the link");
        assert_eq!(TEST_GROUP.load_metadata(1).unwrap()["pod"], "web-1");

        std::fs::remove_file(&pods).unwrap();
        std::fs::rename(&saved, &pods).unwrap();
        link(root.path(), &format!("web-1_default_app-{ID}.log"));
        touch_later(&containers);
        r.retry();
        let labels = TEST_GROUP.load_metadata(1).unwrap();
        assert_eq!(labels["container"], "app");
        assert_eq!(labels["pod"], "web-1");
        assert!(r.pending.is_empty());
    }

    /// An absent pods directory (a node whose pod logs are elsewhere) is an
    /// empty one, not a failed listing: the read counts, and a container's
    /// link still names it.
    #[test]
    fn an_absent_pods_directory_is_empty() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("containers")).unwrap();
        let mut r = Resolver::new(root.path());
        let path = format!("/kubepods/besteffort/pod{UID}/{}", "e".repeat(64));
        r.assign(
            &TEST_IDENTITY,
            0,
            BTreeMap::from([("path".to_string(), path)]),
        );
        assert_eq!(r.reads, 1, "a missing directory still counts as a read");
        link(
            root.path(),
            &format!("job-2_batch_work-{}.log", "e".repeat(64)),
        );
        touch_later(&root.path().join("containers"));
        r.retry();
        let labels = TEST_GROUP.load_metadata(0).unwrap();
        assert_eq!(labels["container"], "work");
        assert_eq!(labels["pod"], "job-2");
        assert!(r.pending.is_empty());
    }

    /// A link added in the same mtime tick as a read leaves the directory's
    /// mtime as it was; a directory changed within a second of the last read
    /// is read again anyway.
    #[test]
    fn a_change_in_the_same_mtime_tick_is_read() {
        let root = tempfile::tempdir().unwrap();
        let containers = root.path().join("containers");
        let pods = root.path().join("pods");
        std::fs::create_dir(&containers).unwrap();
        std::fs::create_dir(&pods).unwrap();
        std::fs::create_dir(pods.join(format!("default_web-0_{UID}"))).unwrap();
        let tick = SystemTime::now() - Duration::from_millis(500);
        let set = |dir: &Path| {
            std::fs::File::open(dir)
                .unwrap()
                .set_modified(tick)
                .unwrap()
        };
        set(&containers);
        set(&pods);
        let mut r = Resolver::new(root.path());
        let path = format!("/kubepods/burstable/pod{UID}/{ID}");
        r.assign(
            &TEST_IDENTITY,
            2,
            BTreeMap::from([("path".to_string(), path)]),
        );
        assert!(!TEST_GROUP
            .load_metadata(2)
            .unwrap()
            .contains_key("container"));

        link(root.path(), &format!("web-0_default_app-{ID}.log"));
        set(&containers);
        r.retry();
        assert_eq!(TEST_GROUP.load_metadata(2).unwrap()["container"], "app");
        assert!(r.pending.is_empty());
    }
}
