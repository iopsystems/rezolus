use crate::MetricsSource;
use crate::plot::*;

/// The caches whose object counts `memory_slabinfo` follows, as a PromQL
/// alternation. The Kernel subgroup draws these one line each and sums the
/// rest: with every cache published a host has a few hundred, and the query
/// engine has no `topk` to pick the largest.
const METADATA_CACHES: &str = "dentry|inode_cache|ext4_inode_cache|ext4_extent_status|\
                               jbd2_journal_head|buffer_head|xfs_inode|radix_tree_node";

pub fn generate(data: &dyn MetricsSource, sections: Vec<Section>) -> View {
    let mut view = View::new(data, sections);

    let mut usage = Group::new("Usage", "usage");

    let capacity = usage.subgroup("Capacity");
    capacity.describe("How much memory exists and how much of it is unclaimed.");
    capacity.plot_promql(
        Plot::gauge("Total", "total", Unit::Bytes),
        "memory_total".to_string(),
    );
    capacity.plot_promql(
        Plot::gauge("Available", "available", Unit::Bytes),
        "memory_available".to_string(),
    );
    capacity.plot_promql(
        Plot::gauge("Free", "free", Unit::Bytes),
        "memory_free".to_string(),
    );

    let breakdown = usage.subgroup("Breakdown");
    breakdown.describe("Where allocated memory is going — kernel buffers, page cache, anonymous use — with overall utilization.");
    if has_metric(data, "memory_buffers") {
        breakdown.plot_promql(
            Plot::gauge("Buffers", "buffers", Unit::Bytes),
            "memory_buffers".to_string(),
        );
    }
    breakdown.plot_promql(
        Plot::gauge("Cached", "cached", Unit::Bytes),
        "memory_cached".to_string(),
    );
    breakdown.plot_promql(
        Plot::gauge("Used", "used", Unit::Bytes),
        "memory_total - memory_available".to_string(),
    );
    breakdown.plot_promql(
        Plot::gauge("Utilization %", "utilization-pct", Unit::Percentage).percentage_range(),
        "(memory_total - memory_available) / memory_total".to_string(),
    );

    // The subgroups below exist only for recordings from an agent that
    // exports the wider /proc/meminfo set; older recordings render as before.
    if has_metric(data, "memory_dirty") {
        let writeback = usage.subgroup("Writeback");
        writeback.describe(
            "Dirty is page cache written by processes and not yet on storage; it grows between \
             flusher runs and is what the writeback throttle acts on when it nears the dirty \
             limits. Writeback is the part in flight to the device right now.",
        );
        writeback.plot_promql(
            Plot::gauge("Dirty", "dirty", Unit::Bytes),
            "memory_dirty".to_string(),
        );
        writeback.plot_promql(
            Plot::gauge("Writeback", "writeback", Unit::Bytes),
            "memory_writeback".to_string(),
        );
        if has_metric(data, "memory_dirty_threshold") {
            writeback.plot_promql(
                Plot::gauge("Dirty Limits", "dirty-thresholds", Unit::Bytes),
                "sum by (kind) (memory_dirty_threshold)".to_string(),
            );
        }
    }

    if has_metric(data, "writeback_runs") {
        let throttle = usage.subgroup("Writeback Throttle");
        throttle.describe(
            "Once dirty pages pass the free-run ceiling (midway between the background and hard \
             limits) the kernel evaluates each writer in balance_dirty_pages and may make it \
             sleep. The sleep lands on the writer's own thread, so this is where a write \
             path's tail comes from when writeback cannot keep up; zero checks means dirty \
             pages never came near the limit.",
        );
        throttle.plot_promql(
            Plot::counter("Throttle Events", "throttle-events", Unit::Count),
            "sum(irate(writeback_throttle_events[5m]))".to_string(),
        );
        throttle.plot_promql(
            Plot::histogram_latency("Throttle Sleep", "throttle-latency"),
            "writeback_throttle_latency".to_string(),
        );
        throttle.plot_promql(
            Plot::counter("Throttle Evaluations", "throttle-checks", Unit::Count),
            "sum(irate(writeback_throttle_checks[5m]))".to_string(),
        );
        // Per cgroup of the throttled writer, with the sampler's
        // `cgroup_attribution` on.
        if has_metric(data, "cgroup_writeback_throttle_events") {
            throttle.plot_promql(
                Plot::counter(
                    "Throttle Events (Per-Cgroup)",
                    "throttle-events-per-cgroup",
                    Unit::Count,
                )
                .with_style(ChartStyle::Multi),
                "sum by (name) (irate(cgroup_writeback_throttle_events[5m]))".to_string(),
            );
            throttle.plot_promql(
                Plot::counter(
                    "Mean Throttle Sleep (Per-Cgroup)",
                    "throttle-mean-sleep-per-cgroup",
                    Unit::Time,
                )
                .with_style(ChartStyle::Multi),
                "sum by (name) (irate(cgroup_writeback_throttled_time[5m])) / \
                 sum by (name) (irate(cgroup_writeback_throttle_events[5m]))"
                    .to_string(),
            );
        }

        let flusher = usage.subgroup("Flusher");
        flusher.describe(
            "Flusher passes by why their work ran: periodic is the dirty_writeback_centisecs \
             cadence, background is dirty pages over the background threshold, sync is an \
             explicit sync, vmscan is memory reclaim. Pages written is what the flushers \
             reported writing.",
        );
        flusher.plot_promql(
            Plot::counter("Runs by Reason", "writeback-runs", Unit::Count),
            "sum by (reason) (irate(writeback_runs[5m]))".to_string(),
        );
        flusher.plot_promql(
            Plot::counter("Pages Written (flusher)", "writeback-pages", Unit::Count),
            "sum(irate(writeback_pages_written[5m]))".to_string(),
        );
        if has_metric(data, "memory_pages_written") {
            flusher.plot_promql(
                Plot::counter("Pages Written (all)", "pages-written", Unit::Count),
                "sum(irate(memory_pages_written[5m]))".to_string(),
            );
            flusher.plot_promql(
                Plot::counter("Pages Dirtied", "pages-dirtied", Unit::Count),
                "sum(irate(memory_pages_dirtied[5m]))".to_string(),
            );
        }
    }

    if has_metric(data, "memory_active") {
        let cache = usage.subgroup("Page Cache");
        cache.describe(
            "File-backed memory by LRU list: inactive is reclaimed first, active last. A working \
             set that fits shows a stable active list; Shmem and Mapped are the parts of the \
             cache that are tmpfs or mmap'd into processes. tmpfs Used splits the tmpfs part \
             by mount.",
        );
        cache.plot_promql(
            Plot::gauge("Active (file)", "active-file", Unit::Bytes),
            "memory_active{kind=\"file\"}".to_string(),
        );
        cache.plot_promql(
            Plot::gauge("Inactive (file)", "inactive-file", Unit::Bytes),
            "memory_inactive{kind=\"file\"}".to_string(),
        );
        cache.plot_promql(
            Plot::gauge("Shmem", "shmem", Unit::Bytes),
            "memory_shmem".to_string(),
        );
        cache.plot_promql(
            Plot::gauge("Mapped", "mapped", Unit::Bytes),
            "memory_mapped".to_string(),
        );
        if has_metric(data, "filesystem_tmpfs_used") {
            cache.plot_promql(
                Plot::gauge("tmpfs Used", "tmpfs-used", Unit::Bytes),
                "sum by (mount) (filesystem_tmpfs_used)".to_string(),
            );
            cache.plot_promql(
                Plot::gauge("tmpfs Used %", "tmpfs-used-pct", Unit::Percentage).percentage_range(),
                "sum by (mount) (filesystem_tmpfs_used) / sum by (mount) (filesystem_tmpfs_size)"
                    .to_string(),
            );
            cache.plot_promql(
                Plot::gauge("tmpfs Inodes Used %", "tmpfs-inodes-pct", Unit::Percentage)
                    .percentage_range(),
                "sum by (mount) (filesystem_tmpfs_inodes_used) / \
                 sum by (mount) (filesystem_tmpfs_inodes_total)"
                    .to_string(),
            );
        }
    }

    if has_metric(data, "memory_anon") {
        let anon = usage.subgroup("Anonymous");
        anon.describe(
            "Process heaps, stacks and private data, with the anonymous active and inactive LRU \
             lists and memory the kernel cannot reclaim where the recording has them. A macOS \
             agent records only Anonymous, because macOS does not split its active and inactive \
             queues into anonymous and file pages.",
        );
        anon.plot_promql(
            Plot::gauge("Anonymous", "anon", Unit::Bytes),
            "memory_anon".to_string(),
        );
        if has_metric(data, "memory_active") {
            anon.plot_promql(
                Plot::gauge("Active (anon)", "active-anon", Unit::Bytes),
                "memory_active{kind=\"anon\"}".to_string(),
            );
            anon.plot_promql(
                Plot::gauge("Inactive (anon)", "inactive-anon", Unit::Bytes),
                "memory_inactive{kind=\"anon\"}".to_string(),
            );
        }
        if has_metric(data, "memory_unevictable") {
            anon.plot_promql(
                Plot::gauge("Unevictable", "unevictable", Unit::Bytes),
                "memory_unevictable".to_string(),
            );
        }
    }

    if has_metric(data, "pagecache_reads") {
        let traffic = usage.subgroup("Page Cache Traffic");
        traffic.describe(
            "From the memory_pagecache sampler. Reads into the cache and the bytes they ask \
             for, per mount; pages filled by what the filling task was doing (a read syscall, a \
             write, an mmap fault, or something else) and pages evicted. The read miss ratio is \
             pages filled during reads, as bytes, over bytes read: what fraction of what was read \
             came from the device, readahead included.",
        );
        traffic.plot_promql(
            Plot::counter("Read Calls", "pagecache-reads", Unit::Rate),
            "sum by (mount) (irate(pagecache_reads[5m]))".to_string(),
        );
        traffic.plot_promql(
            Plot::counter("Read Bytes", "pagecache-read-bytes", Unit::Datarate),
            "sum by (mount) (irate(pagecache_read_bytes[5m]))".to_string(),
        );
        traffic.plot_promql(
            Plot::counter("Pages Filled by Reason", "pagecache-filled", Unit::Rate),
            "sum by (reason) (irate(pagecache_pages_added[5m]))".to_string(),
        );
        traffic.plot_promql(
            Plot::counter("Pages Evicted", "pagecache-evicted", Unit::Rate),
            "sum by (mount) (irate(pagecache_pages_evicted[5m]))".to_string(),
        );
        traffic.plot_promql(
            Plot::counter("Read Miss Ratio", "pagecache-miss-ratio", Unit::Count),
            "sum by (mount) (irate(pagecache_pages_added{reason=\"read\"}[5m])) * 4096 / \
             sum by (mount) (irate(pagecache_read_bytes[5m]))"
                .to_string(),
        );
        traffic.plot_promql(
            Plot::counter("mmap Faults", "pagecache-faults", Unit::Rate),
            "sum by (mount) (irate(pagecache_faults[5m]))".to_string(),
        );
    }

    if has_metric(data, "memory_slab") {
        let kernel = usage.subgroup("Kernel");
        kernel.describe(
            "Kernel allocations. Reclaimable slab is mostly the dentry and inode caches, which \
             the kernel drops under pressure at the cost of re-reading metadata from disk; \
             unreclaimable slab, kernel stacks and page tables are not recoverable. Metadata \
             Slab Caches draws the filesystem metadata caches one line each; Other Slab \
             Caches is every other cache summed. The query engine has no topk, so to find \
             which cache grew, break slab cache bytes down by cache in the metric \
             explorer.",
        );
        kernel.plot_promql(
            Plot::gauge("Slab (reclaimable)", "slab-reclaimable", Unit::Bytes),
            "memory_slab{kind=\"reclaimable\"}".to_string(),
        );
        kernel.plot_promql(
            Plot::gauge("Slab (unreclaimable)", "slab-unreclaimable", Unit::Bytes),
            "memory_slab{kind=\"unreclaimable\"}".to_string(),
        );
        kernel.plot_promql(
            Plot::gauge("Page Tables", "page-tables", Unit::Bytes),
            "memory_page_tables".to_string(),
        );
        kernel.plot_promql(
            Plot::gauge("Kernel Stacks", "kernel-stack", Unit::Bytes),
            "memory_kernel_stack".to_string(),
        );
        if has_metric(data, "memory_slab_cache_bytes") {
            kernel.plot_promql(
                Plot::gauge("Metadata Slab Caches", "slab-caches", Unit::Bytes),
                format!("sum by (cache) (memory_slab_cache_bytes{{cache=~\"{METADATA_CACHES}\"}})"),
            );
            kernel.plot_promql(
                Plot::gauge("Other Slab Caches", "slab-caches-other", Unit::Bytes),
                format!("sum(memory_slab_cache_bytes{{cache!~\"{METADATA_CACHES}\"}})"),
            );
            kernel.plot_promql(
                Plot::gauge(
                    "Slab Cache Objects (active)",
                    "slab-cache-objects",
                    Unit::Count,
                ),
                "sum by (cache) (memory_slab_cache_objects{state=\"active\"})".to_string(),
            );
        }
    }

    if has_metric(data, "memory_swap_total") {
        let swap = usage.subgroup("Swap");
        swap.describe(
            "Swap in use and the overcommit position. Committed is every allocation processes \
             could touch; it exceeding the commit limit only matters under strict overcommit.",
        );
        swap.plot_promql(
            Plot::gauge("Swap Used", "swap-used", Unit::Bytes),
            "memory_swap_total - memory_swap_free".to_string(),
        );
        if has_metric(data, "memory_swap_cached") {
            swap.plot_promql(
                Plot::gauge("Swap Cached", "swap-cached", Unit::Bytes),
                "memory_swap_cached".to_string(),
            );
        }
        if has_metric(data, "memory_committed") {
            swap.plot_promql(
                Plot::gauge("Committed", "committed", Unit::Bytes),
                "memory_committed".to_string(),
            );
        }
        if has_metric(data, "memory_commit_limit") {
            swap.plot_promql(
                Plot::gauge("Commit Limit", "commit-limit", Unit::Bytes),
                "memory_commit_limit".to_string(),
            );
        }
        if has_metric(data, "memory_swap_in") {
            swap.plot_promql(
                Plot::counter("Swap In", "swap-in", Unit::Count),
                "sum(irate(memory_swap_in[5m]))".to_string(),
            );
            swap.plot_promql(
                Plot::counter("Swap Out", "swap-out", Unit::Count),
                "sum(irate(memory_swap_out[5m]))".to_string(),
            );
        }
    }

    // macOS-only page classes and the compressor. No compression ratio is
    // drawn: memory_compressed excludes swapped-out segments and
    // memory_compressed_stored includes them.
    if ["memory_wired", "memory_purgeable", "memory_speculative"]
        .iter()
        .any(|m| has_metric(data, m))
    {
        let classes = usage.subgroup("Wired and Purgeable");
        classes.describe(
            "Wired is wire_count: memory that cannot be paged out or compressed, plus \
             throttled pages and free low-memory pages. Purgeable is anonymous memory in \
             volatile objects that the kernel may discard without saving. Speculative is file \
             read-ahead not yet used. Purgeable and speculative are counted in Available.",
        );
        if has_metric(data, "memory_wired") {
            classes.plot_promql(
                Plot::gauge("Wired", "wired", Unit::Bytes),
                "memory_wired".to_string(),
            );
        }
        if has_metric(data, "memory_purgeable") {
            classes.plot_promql(
                Plot::gauge("Purgeable", "purgeable", Unit::Bytes),
                "memory_purgeable".to_string(),
            );
        }
        if has_metric(data, "memory_speculative") {
            classes.plot_promql(
                Plot::gauge("Speculative", "speculative", Unit::Bytes),
                "memory_speculative".to_string(),
            );
        }
    }

    if [
        "memory_compressed",
        "memory_compressed_stored",
        "memory_compressions",
    ]
    .iter()
    .any(|m| has_metric(data, m))
    {
        let compressor = usage.subgroup("Compressor");
        compressor.describe(
            "macOS compresses anonymous pages in memory before swapping them. Compressed is \
             the space the compressed data occupies in memory; Stored is the uncompressed size \
             of every page the compressor holds, including pages in segments swapped out. \
             Compressions and decompressions are pages per second.",
        );
        if has_metric(data, "memory_compressed") {
            compressor.plot_promql(
                Plot::gauge("Compressed", "compressed", Unit::Bytes),
                "memory_compressed".to_string(),
            );
        }
        if has_metric(data, "memory_compressed_stored") {
            compressor.plot_promql(
                Plot::gauge("Stored", "compressed-stored", Unit::Bytes),
                "memory_compressed_stored".to_string(),
            );
        }
        if has_metric(data, "memory_compressions") {
            compressor.plot_promql(
                Plot::counter("Compressions", "compressions", Unit::Count),
                "sum(irate(memory_compressions[5m]))".to_string(),
            );
            compressor.plot_promql(
                Plot::counter("Decompressions", "decompressions", Unit::Count),
                "sum(irate(memory_decompressions[5m]))".to_string(),
            );
        }
    }

    if has_metric(data, "memory_pageins") {
        let paging = usage.subgroup("Paging");
        paging.describe(
            "Page faults count every call into the fault handler, including zero-fill and \
             copy-on-write faults that need no I/O and faults made to wire memory. Page-ins are \
             file pages read from disk on a fault or by read-ahead; pages a read() call fetches \
             directly are not counted. Page-outs are dirty file pages the pageout daemon wrote \
             back to free memory; write(), fsync and msync writeback are not counted. Anonymous \
             memory is not counted here: it is compressed (Compressions, Decompressions), and the \
             compressor writes it to swap (Swap In, Swap Out, in pages of compressed data). All \
             three charts are pages per second.",
        );
        paging.plot_promql(
            Plot::counter("Page Faults", "page-faults", Unit::Count),
            "sum(irate(memory_page_faults[5m]))".to_string(),
        );
        paging.plot_promql(
            Plot::counter("Page Ins", "pageins", Unit::Count),
            "sum(irate(memory_pageins[5m]))".to_string(),
        );
        paging.plot_promql(
            Plot::counter("Page Outs", "pageouts", Unit::Count),
            "sum(irate(memory_pageouts[5m]))".to_string(),
        );
    }

    if has_metric(data, "memory_reclaim_scanned") {
        let reclaim = usage.subgroup("Reclaim");
        reclaim.describe(
            "kswapd reclaims in the background; direct reclaim and allocation stalls run on the \
             allocating thread and are a latency source on the request path. Page Faults counts \
             every fault, minor and major; Major Faults are the ones that read from storage, \
             each a synchronous read on the faulting thread.",
        );
        reclaim.plot_promql(
            Plot::counter("Scanned", "reclaim-scanned", Unit::Count),
            "sum by (kind) (irate(memory_reclaim_scanned[5m]))".to_string(),
        );
        reclaim.plot_promql(
            Plot::counter("Reclaimed", "reclaim-reclaimed", Unit::Count),
            "sum by (kind) (irate(memory_reclaim_reclaimed[5m]))".to_string(),
        );
        reclaim.plot_promql(
            Plot::counter("Allocation Stalls", "allocation-stalls", Unit::Count),
            "sum(irate(memory_allocation_stalls[5m]))".to_string(),
        );
        // macOS draws its page faults under Paging.
        if has_metric(data, "memory_page_faults") && !has_metric(data, "memory_pageins") {
            reclaim.plot_promql(
                Plot::counter("Page Faults", "page-faults", Unit::Count),
                "sum(irate(memory_page_faults[5m]))".to_string(),
            );
        }
        reclaim.plot_promql(
            Plot::counter("Major Faults", "major-faults", Unit::Count),
            "sum(irate(memory_major_page_faults[5m]))".to_string(),
        );
        reclaim.plot_promql(
            Plot::counter("OOM Kills", "oom-kills", Unit::Count),
            "sum(irate(memory_oom_kills[5m]))".to_string(),
        );
    }

    if has_metric(data, "memory_workingset_refaults") {
        let workingset = usage.subgroup("Working Set");
        workingset.describe(
            "A refault is a page that was evicted and then needed again soon enough that the \
             kernel still remembered it: the direct sign of a page cache or anonymous working \
             set that does not fit in memory. Activations are refaults the kernel promoted \
             straight to the active list.",
        );
        workingset.plot_promql(
            Plot::counter("Refaults", "workingset-refaults", Unit::Count),
            "sum by (kind) (irate(memory_workingset_refaults[5m]))".to_string(),
        );
        workingset.plot_promql(
            Plot::counter("Activations", "workingset-activations", Unit::Count),
            "sum by (kind) (irate(memory_workingset_activations[5m]))".to_string(),
        );
    }

    if has_metric(data, "memory_hugepages_anon") || has_metric(data, "memory_hugetlb") {
        let huge = usage.subgroup("Huge Pages");
        huge.describe(
            "Transparent huge pages by what they back, and the hugetlbfs pool: reserved memory \
             that is outside MemAvailable whether or not anything uses it.",
        );
        huge.plot_promql(
            Plot::gauge("THP (anon)", "thp-anon", Unit::Bytes),
            "memory_hugepages_anon".to_string(),
        );
        huge.plot_promql(
            Plot::gauge("THP (shmem)", "thp-shmem", Unit::Bytes),
            "memory_hugepages_shmem".to_string(),
        );
        huge.plot_promql(
            Plot::gauge("THP (file)", "thp-file", Unit::Bytes),
            "memory_hugepages_file".to_string(),
        );
        huge.plot_promql(
            Plot::gauge("hugetlb Reserved", "hugetlb", Unit::Bytes),
            "memory_hugetlb".to_string(),
        );
        huge.plot_promql(
            Plot::gauge("hugetlb Pages", "hugetlb-pages", Unit::Count),
            "sum by (state) (memory_hugetlb_pages)".to_string(),
        );
        if has_metric(data, "memory_thp_faults") {
            huge.plot_promql(
                Plot::counter("THP Faults", "thp-faults", Unit::Count),
                "sum by (outcome) (irate(memory_thp_faults[5m]))".to_string(),
            );
            huge.plot_promql(
                Plot::counter("THP Splits", "thp-splits", Unit::Count),
                "sum(irate(memory_thp_splits[5m]))".to_string(),
            );
            huge.plot_promql(
                Plot::counter("Compaction Stalls", "compaction-stalls", Unit::Count),
                "sum(irate(memory_compaction_stalls[5m]))".to_string(),
            );
        }
    }

    view.group(usage);

    if has_metric(data, "memory_errors_corrected") {
        let mut errors = Group::new("Errors", "errors");

        let edac = errors.subgroup("Memory Errors");
        edac.describe(
            "Memory errors the EDAC driver reported in the 5 minutes to each point, per memory \
             controller. A corrected count that keeps rising is the usual early sign of a \
             failing DIMM. Uncorrected errors (including deferred and fatal) were not \
             corrected by ECC; the kernel notes that some are in memory not in use or are \
             recovered by a retry. Absent where no EDAC driver is bound, and blind to errors \
             firmware handles without forwarding them to EDAC and, on x86, to corrected errors \
             the kernel's Corrected Errors Collector holds back.",
        );
        // increase, not irate: an error is rare, and a per-second rate shows
        // one as a spike a sample wide that a zoomed-out chart can drop. A
        // windowed count is a value at a point, so the plot is a gauge whose
        // unit is errors, not errors per second.
        edac.plot_promql(
            Plot::gauge("Corrected", "memory-errors-corrected", Unit::Count),
            "sum by (controller) (increase(memory_errors_corrected[5m]))".to_string(),
        );
        edac.plot_promql(
            Plot::gauge("Uncorrected", "memory-errors-uncorrected", Unit::Count),
            "sum by (controller) (increase(memory_errors_uncorrected[5m]))".to_string(),
        );

        view.group(errors);
    }

    if has_metric(data, "memory_numa_local") {
        let mut numa = Group::new("NUMA", "numa");

        // Two questions with different counters: where the allocating task ran
        // (local/other, which sum to every allocation), and whether the intended
        // node served it (hit/miss, which also sum to every allocation).
        let locality = numa.subgroup("Local vs Remote");
        locality.describe(
            "Allocations by where the allocating task ran: local allocations were made on the \
             task's own node (fast); remote ones on another node, across the interconnect (slow). \
             The two sum to every allocation.",
        );
        locality.plot_promql(
            Plot::counter("Local Rate", "numa-local-rate", Unit::Rate),
            "irate(memory_numa_local[5m])".to_string(),
        );
        locality.plot_promql(
            Plot::counter("Remote Rate", "numa-remote-rate", Unit::Rate),
            "irate(memory_numa_other[5m])".to_string(),
        );

        let policy = numa.subgroup("Memory Policy");
        policy.describe(
            "Allocations by whether the intended node (the memory policy's choice, or the node the \
             caller asked for) served them. Hits were served by the intended node; misses by \
             another node, usually because the intended node was short of free pages. Interleave \
             counts allocations under the interleave policy that landed on their intended node.",
        );
        policy.plot_promql(
            Plot::counter("Hit Rate", "numa-hit-rate", Unit::Rate),
            "irate(memory_numa_hit[5m])".to_string(),
        );
        policy.plot_promql(
            Plot::counter("Miss Rate", "numa-miss-rate", Unit::Rate),
            "irate(memory_numa_miss[5m])".to_string(),
        );
        policy.plot_promql(
            Plot::counter("Interleave Rate", "numa-interleave-rate", Unit::Rate),
            "irate(memory_numa_interleave[5m])".to_string(),
        );

        view.group(numa);
    }

    view
}

#[cfg(test)]
mod tests {
    use super::*;
    use metriken_query::MemoryStore;
    use std::collections::HashMap;
    use std::time::{Duration, SystemTime};

    /// A store holding one sample of each named gauge, unlabeled.
    fn store_with(metrics: &[&str]) -> MemoryStore {
        let store = MemoryStore::builder().sampling_interval_ms(1000).build();
        let gauges = metrics
            .iter()
            .map(|name| metriken_exposition::Gauge::new(name.to_string(), 1, HashMap::new()))
            .collect();
        store.ingest_snapshot(metriken_exposition::Snapshot::V2(
            metriken_exposition::SnapshotV2 {
                systemtime: SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000),
                duration: Duration::from_secs(0),
                metadata: HashMap::new(),
                counters: vec![],
                gauges,
                histograms: vec![],
                gauge_histograms: Vec::new(),
            },
        ));
        store
    }

    fn json(view: &View) -> String {
        serde_json::to_string(view).unwrap().replace("\\\"", "\"")
    }

    /// Local vs Remote pairs the two counters that sum to every allocation;
    /// the policy counters have their own subgroup.
    #[test]
    fn numa_locality_pairs_local_with_other_and_policy_has_its_own_plots() {
        let j = json(&generate(
            &store_with(&["memory_total", "memory_numa_local"]),
            vec![],
        ));
        assert!(j.contains("irate(memory_numa_local[5m])"));
        assert!(j.contains("irate(memory_numa_other[5m])"));
        assert!(!j.contains("memory_numa_foreign"));
        assert!(j.contains("irate(memory_numa_hit[5m])"));
        assert!(j.contains("irate(memory_numa_miss[5m])"));
        assert!(j.contains("irate(memory_numa_interleave[5m])"));
    }

    #[test]
    fn a_host_without_numa_counters_has_no_numa_group() {
        let j = json(&generate(&store_with(&["memory_total"]), vec![]));
        assert!(!j.contains("memory_numa"));
    }

    #[test]
    fn an_old_recording_renders_only_the_original_plots() {
        let view = generate(&store_with(&["memory_total", "memory_free"]), vec![]);
        let j = json(&view);
        assert!(j.contains("memory_total - memory_available"));
        assert!(!j.contains("memory_dirty"));
        assert!(!j.contains("memory_slab"));
        assert!(!j.contains("memory_swap"));
        assert!(!j.contains("memory_hugetlb"));
    }

    #[test]
    fn the_wider_meminfo_set_adds_gated_subgroups() {
        let view = generate(
            &store_with(&[
                "memory_total",
                "memory_dirty",
                "memory_active",
                "memory_slab",
                "memory_swap_total",
                "memory_hugetlb",
            ]),
            vec![],
        );
        let j = json(&view);
        assert!(j.contains("\"memory_dirty\""));
        // No filesystem sampler in this recording: no tmpfs plot.
        assert!(!j.contains("filesystem_tmpfs_used"));
        assert!(j.contains("memory_active{kind=\"file\"}"));
        assert!(j.contains("memory_slab{kind=\"reclaimable\"}"));
        assert!(j.contains("memory_swap_total - memory_swap_free"));
        assert!(j.contains("sum by (state) (memory_hugetlb_pages)"));
        // No writeback sampler in this recording: its subgroups stay out.
        assert!(!j.contains("writeback_throttle"));
    }

    #[test]
    fn the_vmstat_pressure_counters_add_reclaim_and_working_set_subgroups() {
        let view = generate(
            &store_with(&[
                "memory_total",
                "memory_dirty",
                "memory_dirty_threshold",
                "memory_swap_total",
                "memory_swap_in",
                "memory_hugetlb",
                "memory_thp_faults",
                "memory_reclaim_scanned",
                "memory_workingset_refaults",
            ]),
            vec![],
        );
        let j = json(&view);
        assert!(j.contains("sum by (kind) (memory_dirty_threshold)"));
        assert!(j.contains("sum(irate(memory_swap_in[5m]))"));
        assert!(j.contains("sum by (kind) (irate(memory_reclaim_scanned[5m]))"));
        assert!(j.contains("sum(irate(memory_allocation_stalls[5m]))"));
        assert!(j.contains("sum by (kind) (irate(memory_workingset_refaults[5m]))"));
        assert!(j.contains("sum by (outcome) (irate(memory_thp_faults[5m]))"));
        // Without them, none of these plots appear.
        let without = generate(&store_with(&["memory_total", "memory_dirty"]), vec![]);
        assert!(!json(&without).contains("memory_reclaim"));
        assert!(!json(&without).contains("memory_dirty_threshold"));
    }

    #[test]
    fn slab_caches_appear_under_kernel_when_the_recording_has_them() {
        let with = generate(
            &store_with(&["memory_total", "memory_slab", "memory_slab_cache_bytes"]),
            vec![],
        );
        let j = json(&with);
        assert!(j.contains(&format!(
            "sum by (cache) (memory_slab_cache_bytes{{cache=~\"{METADATA_CACHES}\"}})"
        )));
        assert!(j.contains(&format!(
            "sum(memory_slab_cache_bytes{{cache!~\"{METADATA_CACHES}\"}})"
        )));
        assert!(
            !j.contains("sum by (cache) (memory_slab_cache_bytes)"),
            "no plot draws every cache"
        );
        assert!(j.contains("sum by (cache) (memory_slab_cache_objects{state=\"active\"})"));
        let without = generate(&store_with(&["memory_total", "memory_slab"]), vec![]);
        assert!(!json(&without).contains("memory_slab_cache"));
    }

    #[test]
    fn tmpfs_use_by_mount_appears_beside_shmem_when_the_recording_has_it() {
        let view = generate(
            &store_with(&["memory_total", "memory_active", "filesystem_tmpfs_used"]),
            vec![],
        );
        let j = json(&view);
        assert!(j.contains("sum by (mount) (filesystem_tmpfs_used)"));
        assert!(j.contains(
            "sum by (mount) (filesystem_tmpfs_used) / sum by (mount) (filesystem_tmpfs_size)"
        ));
        assert!(j.contains(
            "sum by (mount) (filesystem_tmpfs_inodes_used) / \
             sum by (mount) (filesystem_tmpfs_inodes_total)"
        ));
    }

    #[test]
    fn the_writeback_sampler_adds_throttle_and_flusher_subgroups() {
        let view = generate(
            &store_with(&["memory_total", "memory_dirty", "writeback_runs"]),
            vec![],
        );
        let j = json(&view);
        assert!(j.contains("sum(irate(writeback_throttle_events[5m]))"));
        assert!(j.contains("\"writeback_throttle_latency\""));
        assert!(j.contains("sum by (reason) (irate(writeback_runs[5m]))"));
        assert!(j.contains("sum(irate(writeback_pages_written[5m]))"));
        // No per-cgroup series in this recording: no per-cgroup plots.
        assert!(!j.contains("cgroup_writeback"));
    }

    /// With the sampler's `cgroup_attribution` on, the throttle subgroup
    /// adds events and mean sleep by cgroup.
    #[test]
    fn per_cgroup_throttle_series_add_per_cgroup_plots() {
        let view = generate(
            &store_with(&[
                "memory_total",
                "writeback_runs",
                "cgroup_writeback_throttle_events",
            ]),
            vec![],
        );
        let j = json(&view);
        assert!(j.contains("sum by (name) (irate(cgroup_writeback_throttle_events[5m]))"));
        // The whole query: time over events is already in nanoseconds, the
        // base of `Unit::Time`, so any scaling would be wrong.
        assert!(j.contains(
            "\"promql_query\":\"sum by (name) (irate(cgroup_writeback_throttled_time[5m])) / \
             sum by (name) (irate(cgroup_writeback_throttle_events[5m]))\""
        ));
    }

    #[test]
    fn the_edac_sampler_adds_a_memory_errors_group() {
        let view = generate(
            &store_with(&["memory_total", "memory_errors_corrected"]),
            vec![],
        );
        let j = json(&view);
        assert!(j.contains("sum by (controller) (increase(memory_errors_corrected[5m]))"));
        assert!(j.contains("sum by (controller) (increase(memory_errors_uncorrected[5m]))"));

        let view = generate(&store_with(&["memory_total"]), vec![]);
        assert!(!json(&view).contains("memory_errors"));
    }
}
