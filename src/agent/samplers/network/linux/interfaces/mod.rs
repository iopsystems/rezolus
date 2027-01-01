//! Collects Network Traffic stats using BPF and traces:
//!
//! And produces these stats:
//!

const NAME: &str = "network_interfaces";

const QDISC_DROP_TRACEPOINT: &str = "qdisc_drop";
const QDISC_DROP_PROGRAM: &str = "qdisc_drop";
const QDISC_DROP_LABEL: &str = "qdisc drops by qdisc reason (qdisc:qdisc_drop)";

#[allow(clippy::module_inception)]
mod bpf {
    include!(concat!(env!("OUT_DIR"), "/network_interfaces.bpf.rs"));
}

mod reasons;
mod stats;

use bpf::*;
use reasons::*;
use stats::*;

use crate::agent::*;

use std::sync::Arc;

fn init(config: Arc<Config>) -> SamplerResult {
    if !config.enabled(NAME) {
        return Ok(None);
    }

    let reasons = drop_reason_table(config.general().btf_path());
    let attach_qdisc_drop = reasons.qdisc_subsys != 0;

    // Counters 0 to 3, then network_qdisc_congestion_drop by reason in
    // counters 4 to 6, each only where the kernel reports that reason: an
    // unpublished label keeps its slot with a counter that is never
    // exported.
    let mut counters = vec![
        &NETWORK_DROP,
        &NETWORK_TX_BUSY,
        &NETWORK_TX_COMPLETE,
        &NETWORK_TX_TIMEOUT,
    ];
    if reasons.congestion_published() {
        let labels = [
            &NETWORK_QDISC_CONGESTION_DROP_CONGESTED,
            &NETWORK_QDISC_CONGESTION_DROP_FLOOD,
            &NETWORK_QDISC_CONGESTION_DROP_STEP,
        ];
        for (counter, published) in labels.into_iter().zip(reasons.published) {
            counters.push(if published { counter } else { &UNPUBLISHED });
        }
    }

    let builder = BpfBuilder::new(
        &config,
        NAME,
        BpfProgStats {
            run_time: &BPF_RUN_TIME,
            run_count: &BPF_RUN_COUNT,
            recursion_misses: &BPF_RECURSION_MISSES,
            programs: &BPF_PROGRAMS_ACQ,
        },
        ModSkelBuilder::default,
    )
    .counters("counters", counters, &COUNTERS_ACQ)
    // Per-driver tx_timeout kprobes: only the driver(s) bound to present NICs
    // should attach. Keys are the BPF program (C function) names, which differ
    // from the SEC() kprobe targets for virtio/mlx4/mlx5.
    .driver_programs(&[
        ("virtio_tx_timeout", "virtio_net"),
        ("ena_tx_timeout", "ena"),
        ("gve_tx_timeout", "gve"),
        ("mlx4_tx_timeout", "mlx4_en"),
        ("mlx5_tx_timeout", "mlx5_core"),
        ("e1000_tx_timeout", "e1000e"),
        ("igb_tx_timeout", "igb"),
        ("ixgbe_tx_timeout", "ixgbe"),
        ("i40e_tx_timeout", "i40e"),
        ("ice_tx_timeout", "ice"),
        ("bnxt_tx_timeout", "bnxt_en"),
        ("tg3_tx_timeout", "tg3"),
    ]);

    // A program not attempted must not be named in an intent or label.
    let builder = if attach_qdisc_drop {
        builder.required_programs(&[(QDISC_DROP_PROGRAM, QDISC_DROP_LABEL)])
    } else {
        builder.disabled_programs(&[QDISC_DROP_PROGRAM])
    };

    let bpf = builder
        // The classes of the drop reasons, by the running kernel's values.
        // Read-only data: the verifier sees the tables the agent wrote here.
        .pre_load(move |open| {
            let rodata = open
                .maps
                .rodata_data
                .as_mut()
                .expect("the program declares read-only data");
            rodata.reason_class = reasons.core;
            rodata.qdisc_reason_class = reasons.qdisc;
            rodata.qdisc_subsys = reasons.qdisc_subsys;
        })
        .build()?;

    Ok(Some(Box::new(bpf)))
}

/// The classes of the drop reasons, from `enum skb_drop_reason` and, where
/// `qdisc:qdisc_drop` can be attached, `enum qdisc_drop_reason`, read in one
/// parse of the BTF the program is relocated against. With no BTF to read,
/// nothing is counted; libbpf then has none to relocate against either, and
/// the load fails.
fn drop_reason_table(btf_path: Option<&str>) -> ReasonTable {
    let enums = btf_enums_values(btf_path, [DROP_REASON_ENUM, QDISC_REASON_ENUM]);

    // qdisc:qdisc_drop (from 7.1) is attached only where BTF describes it
    // with the five arguments the program reads by position. `choose` asks
    // only on a kernel with the qdisc enum: the answer builds the index of
    // every BTF on the system, which other samplers may not need.
    let (table, note) = choose(enums.as_ref(), || {
        kernel_btf_tracepoint_arg_count(QDISC_DROP_TRACEPOINT) == Some(5)
    });

    match note {
        Note::NoBtf => {
            warn!("{NAME}: could not read the kernel's BTF; network_drop counts nothing");
            return table;
        }
        Note::QdiscWithoutTracepoint => info!(
            "{NAME}: the kernel has enum {QDISC_REASON_ENUM} but no qdisc_drop tracepoint \
             with five arguments in BTF; network_qdisc_congestion_drop is not published"
        ),
        Note::None => {}
    }
    let core_is_empty = matches!(&enums, Some([core, _]) if core.is_empty());

    if core_is_empty {
        debug!(
            "{NAME}: the kernel's BTF has no enum {DROP_REASON_ENUM}; network_drop counts nothing"
        );
    } else if !table.missing.is_empty() {
        debug!(
            "{NAME}: drop reasons this kernel does not define, not counted: {}",
            table.missing.join(", ")
        );
    }
    for (name, value) in &table.out_of_range {
        warn!("{NAME}: drop reason {name} is {value}, outside its table; not counted as such");
    }
    debug!("{NAME}: counting {} drop reasons", table.count());
    if table.congestion_published() {
        let labels: Vec<_> = Congestion::ALL
            .iter()
            .zip(table.published)
            .filter(|(_, p)| *p)
            .map(|(c, _)| c.label())
            .collect();
        debug!(
            "{NAME}: network_qdisc_congestion_drop reasons: {} ({})",
            labels.join(", "),
            if table.qdisc_subsys != 0 {
                "qdisc reasons, qdisc:qdisc_drop"
            } else {
                "core reasons, skb:kfree_skb"
            }
        );
    } else {
        debug!("{NAME}: the kernel does not report qdisc congestion drops; network_qdisc_congestion_drop is not published");
    }

    table
}

#[distributed_slice(SAMPLERS)]
static SAMPLER_ENTRY: crate::agent::samplers::SamplerEntry = crate::agent::samplers::SamplerEntry {
    name: NAME,
    module: module_path!(),
    init,
};

impl SkelExt for ModSkel<'_> {
    fn map(&self, name: &str) -> &libbpf_rs::Map<'_> {
        match name {
            "counters" => &self.maps.counters,
            _ => unimplemented!(),
        }
    }
}

impl OpenSkelExt for ModSkel<'_> {
    fn log_prog_instructions(&self) {
        debug!(
            "{NAME} kfree_skb() BPF instruction count: {}",
            self.progs.kfree_skb.insn_cnt()
        );
        debug!(
            "{NAME} net_dev_xmit() BPF instruction count: {}",
            self.progs.net_dev_xmit.insn_cnt()
        );
        debug!(
            "{NAME} qdisc_drop() BPF instruction count: {}",
            self.progs.qdisc_drop.insn_cnt()
        );
    }
}
