//! Collects Network Traffic stats using BPF and traces:
//!
//! And produces these stats:
//!

const NAME: &str = "network_interfaces";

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

    let counters = vec![
        &NETWORK_DROP,
        &NETWORK_TX_BUSY,
        &NETWORK_TX_COMPLETE,
        &NETWORK_TX_TIMEOUT,
    ];

    let bpf = BpfBuilder::new(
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
    ])
    // The drop reasons `kfree_skb` counts, by the running kernel's values.
    // Read-only data: the verifier sees the table the agent wrote here.
    .pre_load(move |open| {
        let rodata = open
            .maps
            .rodata_data
            .as_mut()
            .expect("the program declares read-only data");
        rodata.counted_reasons = reasons.counted;
    })
    .build()?;

    Ok(Some(Box::new(bpf)))
}

/// The drop reasons to count, from `enum skb_drop_reason` in the BTF the
/// program is relocated against. With no BTF to read, nothing is counted;
/// libbpf then has none to relocate against either, and the load fails.
fn drop_reason_table(btf_path: Option<&str>) -> ReasonTable {
    let Some(enumerators) = btf_enum_values(btf_path, DROP_REASON_ENUM) else {
        warn!("{NAME}: could not read the kernel's BTF; network_drop counts nothing");
        return ReasonTable::new(std::iter::empty());
    };

    let table = ReasonTable::new(enumerators.iter().map(|(n, v)| (n.as_str(), *v)));

    if enumerators.is_empty() {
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
        warn!("{NAME}: drop reason {name} is {value}, outside the table of {DROP_REASONS}; not counted");
    }
    debug!("{NAME}: counting {} drop reasons", table.count());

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
    }
}
