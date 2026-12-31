// The drop reasons `network_drop` counts, and the table the BPF program reads
// them from. Platform independent so that its tests run everywhere: on Linux
// it is a module of the sampler, elsewhere `network/mod.rs` includes it for
// its tests only.

/// The enum the counted reasons are taken from. From v7.1 the kernel also has
/// `enum qdisc_drop_reason`, whose `QDISC_DROP_*` values carry the qdisc
/// subsystem in their upper bits; a qdisc passes those to `kfree_skb` only
/// for a congestion drop at dequeue (see `docs/metrics.md`).
pub const DROP_REASON_ENUM: &str = "skb_drop_reason";

/// Entries in the table: the BPF program's `DROP_REASONS`. A reason value at
/// or above it, such as one with a subsystem in its upper 16 bits, is not
/// counted. The largest core reason is 127 up to v7.4.
pub const DROP_REASONS: usize = 256;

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

/// What the agent loads into the BPF program's `counted_reasons`.
#[derive(Debug)]
pub struct ReasonTable {
    /// Entry `v` is 1 when the running kernel's reason `v` is counted.
    pub counted: [u8; DROP_REASONS],
    /// Counted reasons the kernel does not define.
    pub missing: Vec<&'static str>,
    /// Counted reasons whose value does not fit the table, with the value;
    /// these are not counted.
    pub out_of_range: Vec<(&'static str, i64)>,
}

impl ReasonTable {
    /// The table for a kernel whose `enum skb_drop_reason` has `enumerators`,
    /// as (name, value). An empty list (no such enum: a kernel before 5.17)
    /// gives an empty table. Of two enumerators with one name, the first is
    /// taken.
    pub fn new<'a>(enumerators: impl IntoIterator<Item = (&'a str, i64)>) -> Self {
        let mut counted = [0u8; DROP_REASONS];
        let mut found = vec![false; COUNTED.len()];
        let mut out_of_range = Vec::new();

        for (name, value) in enumerators {
            let Some(i) = COUNTED.iter().position(|c| *c == name) else {
                continue;
            };
            if std::mem::replace(&mut found[i], true) {
                continue;
            }
            match usize::try_from(value) {
                Ok(v) if v < DROP_REASONS => counted[v] = 1,
                _ => out_of_range.push((COUNTED[i], value)),
            }
        }

        let missing = COUNTED
            .iter()
            .zip(found)
            .filter(|(_, found)| !found)
            .map(|(name, _)| *name)
            .collect();

        Self {
            counted,
            missing,
            out_of_range,
        }
    }

    /// The number of reason values counted.
    pub fn count(&self) -> usize {
        self.counted.iter().filter(|c| **c != 0).count()
    }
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
                (0..DROP_REASONS as i64).contains(v) && table.counted[*v as usize] != 0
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
        let table = ReasonTable::new(enumerators.iter().copied());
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
    /// a lack of resources are never counted, on any kernel.
    #[test]
    fn congestion_and_policy_reasons_are_not_counted() {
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
        let table = ReasonTable::new(v7_0.iter().copied());
        for (name, value) in &v7_0 {
            if !COUNTED.contains(name) && (0..DROP_REASONS as i64).contains(value) {
                assert_eq!(table.counted[*value as usize], 0, "{name}");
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
        let table = ReasonTable::new(qdisc.iter().copied());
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
        let table = ReasonTable::new([
            ("SKB_DROP_REASON_DEV_HDR", 256),
            ("SKB_DROP_REASON_NOMEM", -1),
            ("SKB_DROP_REASON_FULL_RING", 7),
            ("SKB_DROP_REASON_FULL_RING", 8),
        ]);
        assert_eq!(
            table.out_of_range,
            vec![
                ("SKB_DROP_REASON_DEV_HDR", 256),
                ("SKB_DROP_REASON_NOMEM", -1)
            ]
        );
        assert_eq!(table.count(), 1);
        assert_eq!(table.counted[7], 1);
        assert_eq!(table.counted[8], 0);
    }

    /// No enum (a kernel before 5.17) counts nothing.
    #[test]
    fn no_enum_counts_nothing() {
        let table = ReasonTable::new(std::iter::empty());
        assert_eq!(table.count(), 0);
        assert_eq!(table.missing.len(), COUNTED.len());
    }

    /// The table has the size the BPF program declares.
    #[test]
    fn the_bpf_program_has_the_same_size() {
        let bpf = include_str!("mod.bpf.c");
        assert!(
            bpf.contains(&format!("#define DROP_REASONS {DROP_REASONS}\n")),
            "DROP_REASONS differs from mod.bpf.c"
        );
    }
}
