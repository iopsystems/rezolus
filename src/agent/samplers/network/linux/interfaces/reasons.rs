// The drop reasons `network_drop` and `network_qdisc_congestion_drop` count,
// and the tables the BPF programs read them from. Platform independent so
// that its tests run everywhere: on Linux it is a module of the sampler,
// elsewhere `network/mod.rs` includes it for its tests only.

/// The enum the core reasons are taken from: what `skb:kfree_skb` reports.
pub const DROP_REASON_ENUM: &str = "skb_drop_reason";

/// The qdisc subsystem's reasons, from v7.1 (`include/net/dropreason-qdisc.h`).
/// Their values carry the subsystem in the upper 16 bits. `qdisc:qdisc_drop`
/// reports them, and `skb:kfree_skb` reports the same drop as `QDISC_DROP`
/// (`__tcf_kfree_skb_list`, `net/sched/sch_generic.c`). A dequeue drop under
/// a software parent bypasses that list and reaches `kfree_skb` with the
/// qdisc reason itself (`qdisc_dequeue_drop`, `include/net/sch_generic.h`).
pub const QDISC_REASON_ENUM: &str = "qdisc_drop_reason";

/// The enums `choose` takes the enumerators of, in the order it takes them.
pub const REASON_ENUMS: [&str; 2] = [DROP_REASON_ENUM, QDISC_REASON_ENUM];

/// The enumerator of `enum qdisc_drop_reason` that is the subsystem's base
/// value (`SKB_DROP_REASON_SUBSYS_QDISC << 16`); a reason is the base plus
/// its index.
pub const QDISC_REASON_BASE: &str = "__QDISC_DROP_REASON";

/// Entries in the core table: the BPF program's `DROP_REASONS`. A core
/// reason value at or above it is not counted. The largest core reason is
/// 127 up to v7.4.
pub const DROP_REASONS: usize = 256;

/// Entries in the qdisc table: the BPF program's `QDISC_REASONS`, indexed by
/// the low 16 bits of a qdisc reason. v7.1 uses indices 0 to 10.
pub const QDISC_REASONS: usize = 32;

/// What a table entry tells the BPF programs to do with a reason. The values
/// are the BPF program's `CLASS_*`; for a counted class, the counter is the
/// class less one.
pub mod class {
    /// Not counted.
    pub const NONE: u8 = 0;
    /// `network_drop` (counter 0).
    pub const DROP: u8 = 1;
    /// `SKB_DROP_REASON_QDISC_DROP` at `kfree_skb` when `qdisc_drop` is
    /// attached: `network_drop`, unless `qdisc_drop` saw the same packet just
    /// before on this CPU and counted it by its qdisc reason.
    pub const QDISC_DROP: u8 = 2;
    /// `network_qdisc_congestion_drop{reason="congested"}` (counter 4).
    pub const CONGESTED: u8 = 5;
    /// `network_qdisc_congestion_drop{reason="flood"}` (counter 5).
    pub const FLOOD: u8 = 6;
    /// `network_qdisc_congestion_drop{reason="step"}` (counter 6).
    pub const STEP: u8 = 7;
}

/// The reasons `network_qdisc_congestion_drop` has a label for, in counter
/// order (counters 4, 5 and 6).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Congestion {
    /// The qdisc's AQM decided to drop: codel, fq_codel, cake, pie, fq_pie,
    /// red, sfb, gred, dualpi2.
    Congested,
    /// cake's drops of an unresponsive flow (BLUE).
    Flood,
    /// dualpi2 dropping a packet that is not ECN-capable over the L4S step.
    Step,
}

impl Congestion {
    pub const ALL: [Congestion; 3] = [Self::Congested, Self::Flood, Self::Step];

    /// The `reason` label.
    pub fn label(self) -> &'static str {
        match self {
            Self::Congested => "congested",
            Self::Flood => "flood",
            Self::Step => "step",
        }
    }

    pub fn class(self) -> u8 {
        match self {
            Self::Congested => class::CONGESTED,
            Self::Flood => class::FLOOD,
            Self::Step => class::STEP,
        }
    }

    fn index(self) -> usize {
        self as usize
    }
}

/// The core reasons for a congestion drop, 6.14 to 7.0
/// (`include/net/dropreason-core.h`: QDISC_CONGESTED and CAKE_FLOOD from
/// 6.14, DUALPI2_STEP_DROP from 6.17). 7.1 moved them to the qdisc enum.
pub const CONGESTION_CORE: &[(&str, Congestion)] = &[
    ("SKB_DROP_REASON_QDISC_CONGESTED", Congestion::Congested),
    ("SKB_DROP_REASON_CAKE_FLOOD", Congestion::Flood),
    ("SKB_DROP_REASON_DUALPI2_STEP_DROP", Congestion::Step),
];

/// The qdisc reasons for a congestion drop, from 7.1.
pub const CONGESTION_QDISC: &[(&str, Congestion)] = &[
    ("QDISC_DROP_CONGESTED", Congestion::Congested),
    ("QDISC_DROP_FLOOD_PROTECTION", Congestion::Flood),
    ("QDISC_DROP_L4S_STEP_NON_ECN", Congestion::Step),
];

/// Qdisc reasons counted nowhere. Every other qdisc reason, including one
/// a later kernel adds, is a `network_drop`: `kfree_skb` reports it as
/// `QDISC_DROP`, which `network_drop` counted before the qdisc reasons
/// existed. v7.1's are `GENERIC` (a qdisc that gives no reason of its own,
/// and tc filter drops on a classful qdisc), `OVERLIMIT`, `MAXFLOWS`,
/// `BAND_LIMIT` and `FLOW_LIMIT`.
pub const QDISC_NOT_COUNTED: &[&str] = &[
    // The base value and the end marker, never a packet's reason.
    QDISC_REASON_BASE,
    "QDISC_DROP_MAX",
    // fq refusing a packet timestamped beyond its horizon: a limit on how
    // far ahead a sender may schedule, not on room in the queue. Not
    // counted as FQ_HORIZON_LIMIT on 6.14 to 7.0 either.
    "QDISC_DROP_HORIZON_LIMIT",
];

/// The core reason that a qdisc drop on the free list is reported as.
pub const QDISC_DROP: &str = "SKB_DROP_REASON_QDISC_DROP";

/// The counted reasons, as enumerators of `enum skb_drop_reason`. A name the
/// running kernel does not define is not counted.
pub const COUNTED: &[&str] = &[
    // device/hardware issues
    "SKB_DROP_REASON_DEV_HDR",
    "SKB_DROP_REASON_DEV_READY",
    "SKB_DROP_REASON_FULL_RING",
    // memory/resource exhaustion
    "SKB_DROP_REASON_NOMEM",
    "SKB_DROP_REASON_SOCKET_RCVBUFF",
    "SKB_DROP_REASON_PROTO_MEM",
    "SKB_DROP_REASON_CPU_BACKLOG",
    // A qdisc dropped the packet at enqueue (5.18 to 6.13; on 6.14 to 7.0
    // only a qdisc that gives no reason of its own; from 7.1 any qdisc drop
    // that reaches the free list), or a tc filter on a classful qdisc did.
    // From 7.1, with `qdisc:qdisc_drop` attached, a packet that program saw
    // is counted there by its qdisc reason instead (`class::QDISC_DROP`).
    "SKB_DROP_REASON_QDISC_DROP",
    // 6.14 to 7.0, where qdiscs report their own reasons: a full queue. Set
    // by pfifo_fast (from 6.17), codel, fq_codel, cake, pie, fq_pie, red,
    // sfb, gred and dualpi2; see `docs/metrics.md` for the cases that are not
    // a full queue. From 7.1 the qdisc subsystem's QDISC_DROP_OVERLIMIT
    // replaces it and reaches kfree_skb as QDISC_DROP.
    "SKB_DROP_REASON_QDISC_OVERLIMIT",
    // 6.14 to 7.0: fq's per-band and per-flow packet limits.
    "SKB_DROP_REASON_FQ_BAND_LIMIT",
    "SKB_DROP_REASON_FQ_FLOW_LIMIT",
    // From 6.19: more than net.core.qdisc_max_burst packets waiting for a
    // contended qdisc lock (__dev_xmit_skb).
    "SKB_DROP_REASON_QDISC_BURST_DROP",
    // checksum/corruption errors
    "SKB_DROP_REASON_IP_CSUM",
    "SKB_DROP_REASON_TCP_CSUM",
    "SKB_DROP_REASON_UDP_CSUM",
    "SKB_DROP_REASON_ICMP_CSUM",
    "SKB_DROP_REASON_SKB_CSUM",
    // size/format issues
    "SKB_DROP_REASON_PKT_TOO_BIG",
    "SKB_DROP_REASON_PKT_TOO_SMALL",
    "SKB_DROP_REASON_HDR_TRUNC",
    "SKB_DROP_REASON_IP_INHDR",
    // network infrastructure issues
    "SKB_DROP_REASON_NEIGH_CREATEFAIL",
    "SKB_DROP_REASON_NEIGH_FAILED",
    "SKB_DROP_REASON_NEIGH_QUEUEFULL",
    "SKB_DROP_REASON_NEIGH_DEAD",
    "SKB_DROP_REASON_IP_OUTNOROUTES",
    "SKB_DROP_REASON_IP_INNOROUTES",
];

/// What the agent loads into the BPF programs' read-only tables.
#[derive(Debug)]
pub struct ReasonTable {
    /// `reason_class`: entry `v` is the class of the running kernel's core
    /// reason `v`.
    pub core: [u8; DROP_REASONS],
    /// `qdisc_reason_class`: entry `i` is the class of the qdisc reason
    /// whose low 16 bits are `i`. Unused while `qdisc_subsys` is 0.
    pub qdisc: [u8; QDISC_REASONS],
    /// `qdisc_subsys`: the qdisc subsystem's number, the upper 16 bits of
    /// its reasons, or 0 when qdisc reasons are not counted (no `enum
    /// qdisc_drop_reason`, or no `qdisc:qdisc_drop` to attach to).
    pub qdisc_subsys: u32,
    /// Whether each `Congestion` label (in `Congestion::ALL` order) is
    /// published: the kernel defines a reason for it that is counted. A
    /// label not published is absent rather than 0.
    pub published: [bool; 3],
    /// `COUNTED` reasons the kernel does not define.
    pub missing: Vec<&'static str>,
    /// Counted reasons whose value does not fit their table, with the
    /// value; these are not counted.
    pub out_of_range: Vec<(&'static str, i64)>,
}

impl ReasonTable {
    /// The tables for a kernel whose `enum skb_drop_reason` has `core`, as
    /// (name, value). `qdisc` is `enum qdisc_drop_reason`'s enumerators, given
    /// only when the agent will attach `qdisc:qdisc_drop`; with `None`,
    /// `QDISC_DROP` is a `network_drop` and qdisc reasons are not counted. An
    /// empty `core` (no such enum: a kernel before 5.17) counts nothing. Of
    /// two enumerators with one name, the first is taken.
    pub fn new<'a>(
        core: impl IntoIterator<Item = (&'a str, i64)>,
        qdisc: Option<&[(&'a str, i64)]>,
    ) -> Self {
        let mut table = Self {
            core: [class::NONE; DROP_REASONS],
            qdisc: [class::DROP; QDISC_REASONS],
            qdisc_subsys: 0,
            published: [false; 3],
            missing: Vec::new(),
            out_of_range: Vec::new(),
        };

        if let Some(qdisc) = qdisc {
            table.fill_qdisc(qdisc);
        }

        let mut found = vec![false; COUNTED.len()];
        let mut found_congestion = [false; 3];

        for (name, value) in core {
            let (static_name, class) = if let Some(i) = COUNTED.iter().position(|c| *c == name) {
                if std::mem::replace(&mut found[i], true) {
                    continue;
                }
                let class = if name == QDISC_DROP && table.qdisc_subsys != 0 {
                    class::QDISC_DROP
                } else {
                    class::DROP
                };
                (COUNTED[i], class)
            } else if let Some((n, c)) = CONGESTION_CORE.iter().find(|(n, _)| *n == name) {
                if std::mem::replace(&mut found_congestion[c.index()], true) {
                    continue;
                }
                (*n, c.class())
            } else {
                continue;
            };

            match usize::try_from(value) {
                Ok(v) if v < DROP_REASONS => {
                    table.core[v] = class;
                    if let Some(c) = Congestion::ALL.iter().find(|c| c.class() == class) {
                        table.published[c.index()] = true;
                    }
                }
                _ => table.out_of_range.push((static_name, value)),
            }
        }

        table.missing = COUNTED
            .iter()
            .zip(found)
            .filter(|(_, found)| !found)
            .map(|(name, _)| *name)
            .collect();

        table
    }

    /// Fills the qdisc table from `enum qdisc_drop_reason`. Without the base
    /// enumerator, or with one that is not a subsystem number shifted by 16,
    /// the qdisc reasons are left uncounted.
    fn fill_qdisc(&mut self, qdisc: &[(&str, i64)]) {
        let Some(base) = qdisc
            .iter()
            .find(|(n, _)| *n == QDISC_REASON_BASE)
            .map(|(_, v)| *v)
        else {
            return;
        };
        let subsys = base >> 16;
        if base & 0xffff != 0 || !(1..=0xffff).contains(&subsys) {
            return;
        }
        self.qdisc_subsys = subsys as u32;

        let mut seen = std::collections::HashSet::new();
        for (name, value) in qdisc {
            if value >> 16 != subsys || !seen.insert(*name) {
                continue;
            }
            let congestion = CONGESTION_QDISC.iter().find(|(n, _)| n == name);
            let index = (value & 0xffff) as usize;
            if index >= QDISC_REASONS {
                // Left at the program's default, a network_drop.
                if let Some((n, _)) = congestion {
                    self.out_of_range.push((n, *value));
                }
                continue;
            }
            self.qdisc[index] = if let Some((_, c)) = congestion {
                self.published[c.index()] = true;
                c.class()
            } else if QDISC_NOT_COUNTED.contains(name) {
                class::NONE
            } else {
                class::DROP
            };
        }
    }

    /// The number of core reason values counted as `network_drop`.
    pub fn count(&self) -> usize {
        self.core.iter().filter(|c| is_drop(**c)).count()
    }

    /// Whether any label of `network_qdisc_congestion_drop` is published.
    pub fn congestion_published(&self) -> bool {
        self.published.iter().any(|p| *p)
    }
}

/// What `choose` found that the sampler reports beside the table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Note {
    /// Nothing beyond the table.
    None,
    /// The BTF could not be read: nothing is counted.
    NoBtf,
    /// The kernel has `enum qdisc_drop_reason` (7.1 or later) but no
    /// `qdisc:qdisc_drop` the program can read: `QDISC_DROP` stays a
    /// `network_drop`, and the congestion drops cannot be told apart.
    QdiscWithoutTracepoint,
}

/// The tables for the enums one parse of the BTF gave (`None` when it
/// could not be read): `enum skb_drop_reason`'s and `enum
/// qdisc_drop_reason`'s enumerators. `qdisc_tracepoint` says whether
/// `qdisc:qdisc_drop` can be attached; it is asked only when the qdisc enum
/// exists, since only then does the answer change the tables, and answering
/// it indexes the BTF of vmlinux and of every module, kept until the agent
/// exits.
pub fn choose(
    enums: Option<&[Vec<(String, i64)>; 2]>,
    qdisc_tracepoint: impl FnOnce() -> bool,
) -> (ReasonTable, Note) {
    let Some([core, qdisc]) = enums else {
        return (ReasonTable::new(std::iter::empty(), None), Note::NoBtf);
    };

    let core = core.iter().map(|(n, v)| (n.as_str(), *v));
    let qdisc: Vec<(&str, i64)> = qdisc.iter().map(|(n, v)| (n.as_str(), *v)).collect();

    if qdisc.is_empty() {
        (ReasonTable::new(core, None), Note::None)
    } else if qdisc_tracepoint() {
        (ReasonTable::new(core, Some(&qdisc)), Note::None)
    } else {
        (ReasonTable::new(core, None), Note::QdiscWithoutTracepoint)
    }
}

/// Whether `class` counts into `network_drop`.
pub fn is_drop(class: u8) -> bool {
    class == class::DROP || class == class::QDISC_DROP
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The enumerators of a fixture: `NAME VALUE` lines, `#` comments. Each
    /// fixture was generated from the kernel header its first line names.
    fn fixture(text: &str) -> Vec<(&str, i64)> {
        text.lines()
            .filter(|line| !line.starts_with('#') && !line.trim().is_empty())
            .map(|line| {
                let (name, value) = line.split_once(' ').expect("NAME VALUE");
                (name, value.parse().expect("a number"))
            })
            .collect()
    }

    macro_rules! fixture {
        ($file:literal) => {
            fixture(include_str!(concat!("fixtures/", $file)))
        };
    }

    /// The names whose entry is set, read back through the fixture.
    fn counted_names<'a>(table: &ReasonTable, enumerators: &[(&'a str, i64)]) -> Vec<&'a str> {
        let mut names: Vec<&str> = enumerators
            .iter()
            .filter(|(_, v)| {
                (0..DROP_REASONS as i64).contains(v) && is_drop(table.core[*v as usize])
            })
            .map(|(n, _)| *n)
            .collect();
        names.sort_unstable();
        names.dedup();
        names
    }

    fn sorted(names: &[&'static str]) -> Vec<&'static str> {
        let mut names = names.to_vec();
        names.sort_unstable();
        names
    }

    /// The reasons each kernel counts, written out per release so that a
    /// reason dropped from `COUNTED`, or one added, fails here.
    const BASE_5_18: &[&str] = &[
        "SKB_DROP_REASON_DEV_HDR",
        "SKB_DROP_REASON_DEV_READY",
        "SKB_DROP_REASON_FULL_RING",
        "SKB_DROP_REASON_NOMEM",
        "SKB_DROP_REASON_SOCKET_RCVBUFF",
        "SKB_DROP_REASON_PROTO_MEM",
        "SKB_DROP_REASON_CPU_BACKLOG",
        "SKB_DROP_REASON_QDISC_DROP",
        "SKB_DROP_REASON_IP_CSUM",
        "SKB_DROP_REASON_TCP_CSUM",
        "SKB_DROP_REASON_UDP_CSUM",
        "SKB_DROP_REASON_SKB_CSUM",
        "SKB_DROP_REASON_PKT_TOO_SMALL",
        "SKB_DROP_REASON_HDR_TRUNC",
        "SKB_DROP_REASON_IP_INHDR",
        "SKB_DROP_REASON_NEIGH_CREATEFAIL",
        "SKB_DROP_REASON_NEIGH_FAILED",
        "SKB_DROP_REASON_NEIGH_QUEUEFULL",
        "SKB_DROP_REASON_NEIGH_DEAD",
        "SKB_DROP_REASON_IP_OUTNOROUTES",
    ];
    const ADDED_AFTER_5_18: &[&str] = &[
        "SKB_DROP_REASON_ICMP_CSUM",
        "SKB_DROP_REASON_PKT_TOO_BIG",
        "SKB_DROP_REASON_IP_INNOROUTES",
    ];
    const QDISC_6_14: &[&str] = &[
        "SKB_DROP_REASON_QDISC_OVERLIMIT",
        "SKB_DROP_REASON_FQ_BAND_LIMIT",
        "SKB_DROP_REASON_FQ_FLOW_LIMIT",
    ];
    const BURST_6_19: &str = "SKB_DROP_REASON_QDISC_BURST_DROP";

    fn check(enumerators: &[(&str, i64)], expected: Vec<&'static str>) {
        let table = ReasonTable::new(enumerators.iter().copied(), None);
        assert!(table.out_of_range.is_empty(), "{:?}", table.out_of_range);
        let expected = sorted(&expected);
        assert_eq!(counted_names(&table, enumerators), expected);
        assert_eq!(table.count(), expected.len());
        // Every counted name not found is reported missing, no more.
        let missing: Vec<_> = sorted(COUNTED)
            .into_iter()
            .filter(|n| !expected.contains(n))
            .collect();
        assert_eq!(sorted(&table.missing), missing);
    }

    #[test]
    fn v5_17_counts_three() {
        check(
            &fixture!("skb_drop_reason-v5.17.txt"),
            vec![
                "SKB_DROP_REASON_PKT_TOO_SMALL",
                "SKB_DROP_REASON_TCP_CSUM",
                "SKB_DROP_REASON_UDP_CSUM",
            ],
        );
    }

    #[test]
    fn v5_18_counts_twenty() {
        check(&fixture!("skb_drop_reason-v5.18.txt"), BASE_5_18.to_vec());
    }

    #[test]
    fn v6_1_to_v6_13_count_the_twenty_three() {
        let all: Vec<_> = [BASE_5_18, ADDED_AFTER_5_18].concat();
        check(&fixture!("skb_drop_reason-v6.1.txt"), all.clone());
        check(&fixture!("skb_drop_reason-v6.12.txt"), all.clone());
        check(&fixture!("skb_drop_reason-v6.13.txt"), all);
    }

    #[test]
    fn v6_14_to_v6_17_count_the_queue_limit_reasons() {
        let all: Vec<_> = [BASE_5_18, ADDED_AFTER_5_18, QDISC_6_14].concat();
        check(&fixture!("skb_drop_reason-v6.14.txt"), all.clone());
        check(&fixture!("skb_drop_reason-v6.17.txt"), all);
    }

    #[test]
    fn v6_19_and_v7_0_count_the_burst_drop_too() {
        let all: Vec<_> = [BASE_5_18, ADDED_AFTER_5_18, QDISC_6_14, &[BURST_6_19]].concat();
        check(&fixture!("skb_drop_reason-v6.19.txt"), all.clone());
        check(&fixture!("skb_drop_reason-v7.0.txt"), all);
    }

    /// 7.1 moved the qdisc reasons to their own enum; QDISC_DROP and
    /// QDISC_BURST_DROP remain core reasons.
    #[test]
    fn v7_1_has_no_core_qdisc_limit_reasons() {
        let all: Vec<_> = [BASE_5_18, ADDED_AFTER_5_18, &[BURST_6_19]].concat();
        check(&fixture!("skb_drop_reason-v7.1.txt"), all);
    }

    /// 7.4 removed HDR_TRUNC.
    #[test]
    fn v7_4_lacks_hdr_trunc() {
        let all: Vec<_> = [BASE_5_18, ADDED_AFTER_5_18, &[BURST_6_19]]
            .concat()
            .into_iter()
            .filter(|n| *n != "SKB_DROP_REASON_HDR_TRUNC")
            .collect();
        check(&fixture!("skb_drop_reason-v7.4.txt"), all);
    }

    /// The congestion reasons, FQ_HORIZON_LIMIT and other reasons that are not
    /// a lack of resources are never counted as `network_drop`, on any kernel.
    #[test]
    fn congestion_and_policy_reasons_are_not_drops() {
        for name in [
            "SKB_NOT_DROPPED_YET",
            "SKB_CONSUMED",
            "SKB_DROP_REASON_NOT_SPECIFIED",
            "SKB_DROP_REASON_QDISC_CONGESTED",
            "SKB_DROP_REASON_CAKE_FLOOD",
            "SKB_DROP_REASON_DUALPI2_STEP_DROP",
            "SKB_DROP_REASON_FQ_HORIZON_LIMIT",
            "SKB_DROP_REASON_NO_SOCKET",
            "SKB_DROP_REASON_TC_EGRESS",
            "SKB_DROP_REASON_MAX",
            "SKB_DROP_REASON_SUBSYS_MASK",
        ] {
            assert!(!COUNTED.contains(&name), "{name}");
        }
        let v7_0 = fixture!("skb_drop_reason-v7.0.txt");
        let table = ReasonTable::new(v7_0.iter().copied(), None);
        for (name, value) in &v7_0 {
            if !COUNTED.contains(name) && (0..DROP_REASONS as i64).contains(value) {
                assert!(!is_drop(table.core[*value as usize]), "{name}");
            }
        }
    }

    /// Every counted name is an enumerator of `enum skb_drop_reason` in some
    /// release: a misspelt name, or one from another enum, would never match.
    #[test]
    fn every_counted_name_is_a_core_reason() {
        let releases = [
            fixture!("skb_drop_reason-v6.13.txt"),
            fixture!("skb_drop_reason-v7.0.txt"),
            fixture!("skb_drop_reason-v7.4.txt"),
        ];
        for name in COUNTED {
            assert!(
                releases.iter().any(|r| r.iter().any(|(n, _)| n == name)),
                "{name}"
            );
        }
    }

    /// The table is filled from `enum skb_drop_reason` alone. Given 7.1's
    /// `enum qdisc_drop_reason` instead, nothing is counted: its
    /// QDISC_DROP_OVERLIMIT is not SKB_DROP_REASON_QDISC_OVERLIMIT, and its
    /// values are above the table.
    #[test]
    fn the_qdisc_enum_is_not_read_as_core_reasons() {
        let core = include_str!("fixtures/skb_drop_reason-v7.1.txt");
        assert!(core.starts_with(&format!("# enum {DROP_REASON_ENUM}, ")));

        let qdisc = fixture!("qdisc_drop_reason-v7.1.txt");
        let table = ReasonTable::new(qdisc.iter().copied(), None);
        assert_eq!(table.count(), 0);
        assert_eq!(table.missing.len(), COUNTED.len());
        assert!(qdisc
            .iter()
            .filter(|(n, _)| *n != "QDISC_DROP_UNSPEC")
            .all(|(_, v)| *v >= DROP_REASONS as i64));
    }

    /// A reason that does not fit the table is reported and left out; the
    /// rest are counted. A repeated name takes its first value.
    #[test]
    fn values_outside_the_table_are_reported() {
        let table = ReasonTable::new(
            [
                ("SKB_DROP_REASON_DEV_HDR", 256),
                ("SKB_DROP_REASON_NOMEM", -1),
                ("SKB_DROP_REASON_FULL_RING", 7),
                ("SKB_DROP_REASON_FULL_RING", 8),
            ],
            None,
        );
        assert_eq!(
            table.out_of_range,
            vec![
                ("SKB_DROP_REASON_DEV_HDR", 256),
                ("SKB_DROP_REASON_NOMEM", -1)
            ]
        );
        assert_eq!(table.count(), 1);
        assert_eq!(table.core[7], class::DROP);
        assert_eq!(table.core[8], class::NONE);
    }

    /// No enum (a kernel before 5.17) counts nothing.
    #[test]
    fn no_enum_counts_nothing() {
        let table = ReasonTable::new(std::iter::empty(), None);
        assert_eq!(table.count(), 0);
        assert_eq!(table.missing.len(), COUNTED.len());
    }

    /// The congestion labels each kernel publishes, in `Congestion::ALL`
    /// order, with `qdisc` the qdisc enum when `qdisc_drop` is attached.
    fn published(core: &[(&str, i64)], qdisc: Option<&[(&str, i64)]>) -> [bool; 3] {
        ReasonTable::new(core.iter().copied(), qdisc).published
    }

    /// Before 6.14 the kernel does not tell a congestion drop from a full
    /// queue: the metric is absent, not 0.
    #[test]
    fn no_congestion_metric_before_v6_14() {
        for core in [
            fixture!("skb_drop_reason-v5.17.txt"),
            fixture!("skb_drop_reason-v5.18.txt"),
            fixture!("skb_drop_reason-v6.1.txt"),
            fixture!("skb_drop_reason-v6.12.txt"),
            fixture!("skb_drop_reason-v6.13.txt"),
        ] {
            let table = ReasonTable::new(core.iter().copied(), None);
            assert!(!table.congestion_published());
            assert_eq!(table.qdisc_subsys, 0);
            assert!(table.core.iter().all(|c| *c == class::NONE || is_drop(*c)));
        }
    }

    /// 6.14 to 6.16 have QDISC_CONGESTED and CAKE_FLOOD; DUALPI2_STEP_DROP
    /// arrives with dualpi2 in 6.17, so `step` is absent before it.
    #[test]
    fn v6_14_to_v7_0_publish_the_core_congestion_reasons() {
        assert_eq!(
            published(&fixture!("skb_drop_reason-v6.14.txt"), None),
            [true, true, false]
        );
        for core in [
            fixture!("skb_drop_reason-v6.17.txt"),
            fixture!("skb_drop_reason-v6.19.txt"),
            fixture!("skb_drop_reason-v7.0.txt"),
        ] {
            assert_eq!(published(&core, None), [true, true, true]);
        }
    }

    /// The class of `name` in `table`, read through the fixture.
    fn core_class(table: &ReasonTable, core: &[(&str, i64)], name: &str) -> Option<u8> {
        core.iter()
            .find(|(n, _)| *n == name)
            .map(|(_, v)| table.core[*v as usize])
    }

    /// A congestion reason goes to its own counter and never to
    /// `network_drop`; a counted drop reason never goes to a congestion
    /// counter.
    #[test]
    fn congestion_and_drop_reasons_do_not_cross() {
        for core in [
            fixture!("skb_drop_reason-v6.14.txt"),
            fixture!("skb_drop_reason-v6.17.txt"),
            fixture!("skb_drop_reason-v6.19.txt"),
            fixture!("skb_drop_reason-v7.0.txt"),
            fixture!("skb_drop_reason-v7.1.txt"),
        ] {
            let table = ReasonTable::new(core.iter().copied(), None);
            for (name, congestion) in CONGESTION_CORE {
                if let Some(class) = core_class(&table, &core, name) {
                    assert_eq!(class, congestion.class(), "{name}");
                }
            }
            for name in COUNTED {
                if let Some(class) = core_class(&table, &core, name) {
                    assert!(is_drop(class), "{name}");
                }
            }
        }
    }

    /// 7.1 with `qdisc_drop` attached: QDISC_DROP at `kfree_skb` is a drop
    /// unless `qdisc_drop` counted the packet; the qdisc reasons are sorted
    /// into drops, congestion and neither.
    #[test]
    fn v7_1_with_qdisc_drop_counts_by_qdisc_reason() {
        let core = fixture!("skb_drop_reason-v7.1.txt");
        let qdisc = fixture!("qdisc_drop_reason-v7.1.txt");
        let table = ReasonTable::new(core.iter().copied(), Some(&qdisc));

        assert_eq!(table.qdisc_subsys, 3);
        assert_eq!(table.published, [true, true, true]);
        assert_eq!(
            core_class(&table, &core, QDISC_DROP),
            Some(class::QDISC_DROP)
        );
        assert!(table.out_of_range.is_empty(), "{:?}", table.out_of_range);

        let expected = [
            ("__QDISC_DROP_REASON", class::NONE),
            ("QDISC_DROP_GENERIC", class::DROP),
            ("QDISC_DROP_OVERLIMIT", class::DROP),
            ("QDISC_DROP_CONGESTED", class::CONGESTED),
            ("QDISC_DROP_MAXFLOWS", class::DROP),
            ("QDISC_DROP_FLOOD_PROTECTION", class::FLOOD),
            ("QDISC_DROP_BAND_LIMIT", class::DROP),
            ("QDISC_DROP_HORIZON_LIMIT", class::NONE),
            ("QDISC_DROP_FLOW_LIMIT", class::DROP),
            ("QDISC_DROP_L4S_STEP_NON_ECN", class::STEP),
            ("QDISC_DROP_MAX", class::NONE),
        ];
        for (name, class) in expected {
            let (_, value) = qdisc.iter().find(|(n, _)| *n == name).expect(name);
            assert_eq!(table.qdisc[(*value & 0xffff) as usize], class, "{name}");
        }
        // Every enumerator but UNSPEC (0, outside the subsystem) is listed.
        assert_eq!(qdisc.len(), expected.len() + 1);
        // An index no enumerator names is a drop, as QDISC_DROP would be.
        assert!(table.qdisc[11..].iter().all(|c| *c == class::DROP));
    }

    /// Without `qdisc_drop` (a kernel before 7.1, or a 7.1 whose BTF lacks
    /// the tracepoint), QDISC_DROP stays a plain `network_drop`, and on 7.1
    /// the congestion metric is absent.
    #[test]
    fn qdisc_drop_is_a_drop_without_the_qdisc_tracepoint() {
        for core in [
            fixture!("skb_drop_reason-v6.13.txt"),
            fixture!("skb_drop_reason-v7.0.txt"),
            fixture!("skb_drop_reason-v7.1.txt"),
            fixture!("skb_drop_reason-v7.4.txt"),
        ] {
            let table = ReasonTable::new(core.iter().copied(), None);
            assert_eq!(core_class(&table, &core, QDISC_DROP), Some(class::DROP));
            assert_eq!(table.qdisc_subsys, 0);
        }
        let v7_1 = fixture!("skb_drop_reason-v7.1.txt");
        assert_eq!(published(&v7_1, None), [false; 3]);
    }

    /// A qdisc enum with no usable base is ignored: QDISC_DROP stays a drop.
    #[test]
    fn a_qdisc_enum_without_a_base_is_ignored() {
        let core = fixture!("skb_drop_reason-v7.1.txt");
        let qdisc: Vec<_> = fixture!("qdisc_drop_reason-v7.1.txt")
            .into_iter()
            .filter(|(n, _)| *n != QDISC_REASON_BASE)
            .collect();
        let table = ReasonTable::new(core.iter().copied(), Some(&qdisc));
        assert_eq!(table.qdisc_subsys, 0);
        assert_eq!(core_class(&table, &core, QDISC_DROP), Some(class::DROP));
        assert!(!table.congestion_published());

        let odd = [
            (QDISC_REASON_BASE, 196609),
            ("QDISC_DROP_CONGESTED", 196611),
        ];
        let table = ReasonTable::new(core.iter().copied(), Some(&odd));
        assert_eq!(table.qdisc_subsys, 0);
    }

    /// A congestion reason beyond the qdisc table is reported; the program
    /// counts it as a drop.
    #[test]
    fn qdisc_reasons_outside_the_table_are_reported() {
        let qdisc = [
            (QDISC_REASON_BASE, 196608),
            ("QDISC_DROP_CONGESTED", 196608 + QDISC_REASONS as i64),
            ("QDISC_DROP_FLOOD_PROTECTION", 196613),
        ];
        let table = ReasonTable::new(std::iter::empty(), Some(&qdisc));
        assert_eq!(
            table.out_of_range,
            vec![("QDISC_DROP_CONGESTED", 196608 + QDISC_REASONS as i64)]
        );
        assert_eq!(table.published, [false, true, false]);
    }

    /// Every congestion name is an enumerator of its enum in some release.
    #[test]
    fn every_congestion_name_is_an_enumerator() {
        let core = fixture!("skb_drop_reason-v7.0.txt");
        for (name, _) in CONGESTION_CORE {
            assert!(core.iter().any(|(n, _)| n == name), "{name}");
        }
        let qdisc = fixture!("qdisc_drop_reason-v7.1.txt");
        for name in CONGESTION_QDISC
            .iter()
            .map(|(n, _)| *n)
            .chain(QDISC_NOT_COUNTED.iter().copied())
        {
            assert!(qdisc.iter().any(|(n, _)| *n == name), "{name}");
        }
    }

    /// The tables and classes have the sizes and values the BPF program
    /// declares.
    #[test]
    fn the_bpf_program_has_the_same_constants() {
        let bpf = include_str!("mod.bpf.c");
        for (define, value) in [
            ("DROP_REASONS", DROP_REASONS),
            ("QDISC_REASONS", QDISC_REASONS),
            ("CLASS_NONE", class::NONE as usize),
            ("CLASS_DROP", class::DROP as usize),
            ("CLASS_QDISC_DROP", class::QDISC_DROP as usize),
            ("CLASS_CONGESTED", class::CONGESTED as usize),
            ("CLASS_FLOOD", class::FLOOD as usize),
            ("CLASS_STEP", class::STEP as usize),
            ("DROP", class::DROP as usize - 1),
            ("CONGESTED", class::CONGESTED as usize - 1),
            ("FLOOD", class::FLOOD as usize - 1),
            ("STEP", class::STEP as usize - 1),
            ("LAST_QDISC_SKB", 7),
        ] {
            assert!(
                bpf.contains(&format!("#define {define} {value}\n")),
                "{define} differs from mod.bpf.c"
            );
        }
    }

    /// The enums as one parse of the BTF gives them, from the fixtures.
    fn enums(core: &[(&str, i64)], qdisc: &[(&str, i64)]) -> [Vec<(String, i64)>; 2] {
        let owned = |e: &[(&str, i64)]| e.iter().map(|(n, v)| (n.to_string(), *v)).collect();
        [owned(core), owned(qdisc)]
    }

    /// The tracepoint is asked about only on a kernel with the qdisc enum:
    /// the answer indexes every BTF on the system, and before 7.1 it cannot
    /// change the tables.
    #[test]
    fn the_tracepoint_is_asked_only_with_the_qdisc_enum() {
        // `choose` reads the pair by position, and both halves have one type.
        assert_eq!(REASON_ENUMS, ["skb_drop_reason", "qdisc_drop_reason"]);

        let asked = std::cell::Cell::new(0);
        let ask = |answer: bool| {
            let asked = &asked;
            move || {
                asked.set(asked.get() + 1);
                answer
            }
        };

        for core in [
            fixture!("skb_drop_reason-v5.17.txt"),
            fixture!("skb_drop_reason-v6.12.txt"),
            fixture!("skb_drop_reason-v6.14.txt"),
            fixture!("skb_drop_reason-v7.0.txt"),
        ] {
            let e = enums(&core, &[]);
            for answer in [true, false] {
                let (table, note) = choose(Some(&e), ask(answer));
                assert_eq!(note, Note::None);
                assert_eq!(table.qdisc_subsys, 0);
                let expected = ReasonTable::new(core.iter().copied(), None);
                assert_eq!(table.core, expected.core);
                assert_eq!(table.published, expected.published);
            }
        }
        // No BTF: nothing read, nothing asked.
        let (table, note) = choose(None, ask(true));
        assert_eq!(note, Note::NoBtf);
        assert_eq!(table.count(), 0);
        assert!(!table.congestion_published());
        assert_eq!(asked.get(), 0);

        // 7.1: asked once each, and the answer decides.
        let e = enums(
            &fixture!("skb_drop_reason-v7.1.txt"),
            &fixture!("qdisc_drop_reason-v7.1.txt"),
        );
        let (table, note) = choose(Some(&e), ask(true));
        assert_eq!(asked.get(), 1);
        assert_eq!(note, Note::None);
        assert_eq!(table.qdisc_subsys, 3);
        assert_eq!(table.published, [true, true, true]);

        let (table, note) = choose(Some(&e), ask(false));
        assert_eq!(asked.get(), 2);
        assert_eq!(note, Note::QdiscWithoutTracepoint);
        assert_eq!(table.qdisc_subsys, 0);
        assert_eq!(table.published, [false; 3]);
    }
}
