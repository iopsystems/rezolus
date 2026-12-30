import { expandLink, selectButton } from '../ui/chart_controls.js';
import { collectGroupPlots } from '../features/group_utils.js';
import { discoverCgroups, discoverEveryCapture } from '../features/cgroup_discovery.js';

// The KPI templates a recording's metadata carries, one per source:
// `per_source_metadata.<source>.<entry>.service_queries` (a combined parquet;
// the first entry with one, as dashboard::source_templates reads it), else
// the top-level `service_queries`.
const collectServiceQueries = (meta) => {
    const out = [];
    for (const [source, group] of Object.entries(meta.per_source_metadata || {})) {
        if (!group || typeof group !== 'object') continue;
        const entry = Object.values(group)
            .find((e) => e && typeof e === 'object' && e.service_queries);
        if (entry) out.push({ source, queries: entry.service_queries });
    }
    if (meta.service_queries && out.length === 0) {
        out.push({ source: meta.source || 'unknown', queries: meta.service_queries });
    }
    return out;
};

const createSystemInfoView = ({ CpuTopology, formatBytes }) => ({
    view({ attrs }) {
        const info = attrs.data;
        if (!info) {
            return m('div.systeminfo-section', [
                m('h1.section-title', 'System Info'),
                m('p.systeminfo-empty', 'No system information available in this recording.'),
            ]);
        }

        // Detect multi-node format: top-level values are objects with system fields
        const isMultiNode = !info.hostname && !info.cpus &&
            Object.values(info).some(v => v && typeof v === 'object' && (v.hostname || v.cpus));

        if (isMultiNode) {
            const nodeNames = Object.keys(info);
            return m('div.systeminfo-section', [
                m('h1.section-title', 'System Info'),
                m('div.systeminfo-node-nav', nodeNames.map(name =>
                    m('button.systeminfo-node-btn', {
                        onclick: () => {
                            const el = document.getElementById(`sysinfo-node-${name}`);
                            if (el) el.scrollIntoView({ behavior: 'smooth', block: 'start' });
                        },
                    }, name)
                )),
                ...nodeNames.map(nodeName =>
                    renderNodeInfo(nodeName, info[nodeName], CpuTopology, formatBytes)
                ),
            ]);
        }

        return m('div.systeminfo-section', [
            m('h1.section-title', 'System Info'),
            renderSingleNodeInfo(info, CpuTopology, formatBytes),
        ]);
    },
});

const renderSingleNodeInfo = (info, CpuTopology, formatBytes) => {
    const rows = (items) => items
        .filter(([, v]) => v != null && v !== '')
        .map(([label, value]) => m('tr', [
            m('td.sysinfo-label', label),
            m('td.sysinfo-value', String(value)),
        ]));

    const table = (title, items) => {
        const filtered = items.filter(([, v]) => v != null && v !== '');
        if (filtered.length === 0) return null;
        return m('div.sysinfo-group', [
            m('h2.sysinfo-group-title', title),
            m('table.sysinfo-table', m('tbody', rows(items))),
        ]);
    };

    return [
        m(CpuTopology, { data: info }),
        m('div.sysinfo-grid', [
            table('System', [
                ['Hostname', info.hostname],
                ['OS', info.os],
                ['Kernel', info.kernel],
                ['Architecture', info.arch],
            ]),
            table('CPU', [
                ['Model', info.cpu_model],
                ['Vendor', info.cpu_vendor],
                ['Logical CPUs', info.cpus],
                ['Physical Cores', info.cores],
                ['Packages', info.packages],
                ['SMT', info.smt != null ? (info.smt ? 'Enabled' : 'Disabled') : null],
            ]),
            table('Memory', [
                ['Total', formatBytes(info.memory_total_bytes)],
                ['NUMA Nodes', info.numa_nodes],
            ]),
            info.caches && info.caches.length > 0 && m('div.sysinfo-group', [
                m('h2.sysinfo-group-title', 'Cache Topology'),
                m('table.sysinfo-table', m('tbody',
                    info.caches.map((c) => m('tr', [
                        m('td.sysinfo-label', c.level),
                        m('td.sysinfo-value', [c.size || '', c.instances > 1 ? ` x ${c.instances}` : ''].join('')),
                    ])),
                )),
            ]),
            info.nics && info.nics.length > 0 && m('div.sysinfo-group', [
                m('h2.sysinfo-group-title', 'Network Interfaces'),
                m('table.sysinfo-table', m('tbody',
                    info.nics.map((nic) => m('tr', [
                        m('td.sysinfo-label', nic.name),
                        m('td.sysinfo-value', [
                            nic.speed ? `${nic.speed} Mbps` : '',
                            nic.driver ? ` (${nic.driver})` : '',
                            nic.numa_node != null ? ` NUMA ${nic.numa_node}` : '',
                        ].join('')),
                    ])),
                )),
            ]),
            info.gpus && info.gpus.length > 0 && m('div.sysinfo-group', [
                m('h2.sysinfo-group-title', 'GPUs'),
                m('table.sysinfo-table', m('tbody',
                    info.gpus.map((gpu) => m('tr', [
                        m('td.sysinfo-label', gpu.name || gpu.vendor),
                        // Absent memory means UNKNOWN, not integrated. The
                        // NVIDIA /proc fallback (used when the driver is
                        // present but NVML is not) reports no memory at all,
                        // and labelling those discrete cards "integrated" was
                        // simply wrong. `architecture` says it when the
                        // collector actually determined it.
                        m('td.sysinfo-value', [
                            gpu.memory_bytes ? formatBytes(gpu.memory_bytes)
                                : (gpu.architecture || ''),
                            gpu.driver ? ` (${gpu.driver})` : '',
                        ].join('')),
                    ])),
                )),
            ]),
            renderStorage(info.storage),
        ]),
    ];
};

// A capacity in decimal units, as drive vendors and `nvme list` state it.
const decimalBytes = (bytes) => {
    if (bytes == null) return null;
    const units = ['B', 'kB', 'MB', 'GB', 'TB', 'PB'];
    let value = bytes;
    let unit = 0;
    while (value >= 1000 && unit < units.length - 1) {
        value /= 1000;
        unit += 1;
    }
    return unit === 0 ? `${bytes} B` : `${value.toFixed(2)} ${units[unit]}`;
};

// The recorded mounts, and how many the agent left out past its cap.
const mountText = (mounts, omitted) => [
    ...(Array.isArray(mounts) ? mounts : [])
        .map((mt) => (mt.fstype ? `${mt.mountpoint} (${mt.fstype})` : mt.mountpoint)),
    ...(omitted ? [`and ${omitted} more not recorded`] : []),
].join(', ');

const STORAGE_COLUMNS = [
    'Device', 'Model', 'Serial', 'Firmware', 'NSID', 'Size', 'LBA', 'Media',
    'Scheduler', 'Queue', 'Controller', 'Mounts',
];

// One row per block device in `systeminfo.storage` (the agent's sysfs
// inventory: what `nvme list` shows except namespace usage, and the disks,
// partitions and mounts `lsblk` shows) and an indented row per partition. A field the agent could
// not read is absent from the JSON and renders as an empty cell. Returns null
// when there is no inventory: a recording made before storage was recorded,
// on macOS, or by an agent whose storage read took longer than a second.
export const renderStorage = (storage) => {
    if (!Array.isArray(storage) || storage.length === 0) return null;
    const cell = (v) => m('td.sysinfo-value', v == null ? '' : String(v));
    const lba = (d) => {
        const l = d.logical_block_size;
        const p = d.physical_block_size;
        if (l == null && p == null) return null;
        if (l != null && p != null && l !== p) return `${l} / ${p} B`;
        return `${l ?? p} B`;
    };
    const queue = (d) => [
        d.nr_requests != null ? `${d.nr_requests} req` : null,
        d.max_sectors_kb != null ? `max ${d.max_sectors_kb} KB` : null,
    ].filter(Boolean).join(', ') || null;
    const media = (d) => (d.rotational == null ? null : (d.rotational ? 'rotational' : 'solid state'));
    // A dm or md device has no controller: name what it is built on.
    const controller = (d) => [
        d.controller, d.transport, d.generic,
        d.dm_name ? `dm ${d.dm_name}` : null,
        Array.isArray(d.slaves) && d.slaves.length ? `on ${d.slaves.join(' ')}` : null,
    ].filter(Boolean).join(', ') || null;
    const mountCell = (v) => m('td.sysinfo-value.sysinfo-storage-mounts', v);
    const model = (d) => [d.vendor, d.model].filter(Boolean).join(' ') || null;

    const rows = [];
    for (const d of storage) {
        rows.push(m('tr.sysinfo-storage-device', [
            m('td.sysinfo-label', d.name),
            cell(model(d)),
            cell(d.serial),
            cell(d.firmware),
            cell(d.nsid),
            cell(decimalBytes(d.size_bytes)),
            cell(d.metadata_bytes != null ? `${lba(d) ?? ''} +${d.metadata_bytes} B md` : lba(d)),
            cell(media(d)),
            cell(d.scheduler),
            cell(queue(d)),
            cell(controller(d)),
            mountCell(mountText(d.mounts, d.mounts_omitted)),
        ]));
        for (const p of Array.isArray(d.partitions) ? d.partitions : []) {
            rows.push(m('tr.sysinfo-storage-partition', [
                m('td.sysinfo-label', `\u2514 ${p.name}`),
                ...Array(4).fill(null).map(() => cell(null)),
                cell(decimalBytes(p.size_bytes)),
                ...Array(5).fill(null).map(() => cell(null)),
                mountCell(mountText(p.mounts, p.mounts_omitted)),
            ]));
        }
    }

    return m('div.sysinfo-group.sysinfo-storage', [
        m('h2.sysinfo-group-title', 'Storage'),
        m('div.sysinfo-storage-scroll',
            m('table.sysinfo-table', [
                m('thead', m('tr', STORAGE_COLUMNS.map((c) => m('th.sysinfo-label', c)))),
                m('tbody', rows),
            ])),
    ]);
};

const renderNodeInfo = (nodeName, info, CpuTopology, formatBytes) => {
    return m('div.systeminfo-node', { id: `sysinfo-node-${nodeName}` }, [
        m('h2.systeminfo-node-title', nodeName),
        ...renderSingleNodeInfo(info, CpuTopology, formatBytes),
    ]);
};

// One row per recording shown beside a comparison: its name, and its source,
// version and sampling interval where its metadata has them.
export const besideRows = (meta) => Object.entries(meta?.beside_recordings || {})
    .map(([name, m_]) => {
        const parts = [
            m_?.source && `source ${Array.isArray(m_.source) ? m_.source.join(', ') : m_.source}`,
            m_?.version && `version ${m_.version}`,
            m_?.sampling_interval_ms && `${m_.sampling_interval_ms} ms`,
        ].filter(Boolean);
        return [name, parts.join(', ') || '—'];
    });

const createMetadataView = () => {
    let rawExpanded = false;
    let descFilter = '';

    return {
        view({ attrs }) {
            const meta = attrs.data;
            if (!meta || Object.keys(meta).length === 0) {
                return m('div.metadata-section', [
                    m('h1.section-title', 'Metadata'),
                    m('p.systeminfo-empty', 'No file metadata available.'),
                ]);
            }

            const psm = meta.per_source_metadata || {};
            const descriptions = meta.descriptions || {};
            const descEntries = Object.entries(descriptions)
                .filter(([k]) => !descFilter || k.toLowerCase().includes(descFilter.toLowerCase()))
                .sort(([a], [b]) => a.localeCompare(b));

            const serviceQueries = collectServiceQueries(meta);

            return m('div.metadata-section', [
                m('h1.section-title', 'Metadata'),

                m('div.sysinfo-group', [
                    m('h2.sysinfo-group-title', 'Recording Info'),
                    m('table.sysinfo-table', m('tbody', [
                        meta.source && m('tr', [
                            m('td.sysinfo-label', 'Source'),
                            m('td.sysinfo-value', Array.isArray(meta.source) ? meta.source.join(', ') : String(meta.source)),
                        ]),
                        meta.sampling_interval_ms && m('tr', [
                            m('td.sysinfo-label', 'Sampling Interval'),
                            m('td.sysinfo-value', `${meta.sampling_interval_ms} ms`),
                        ]),
                        meta.version && m('tr', [
                            m('td.sysinfo-label', 'Version'),
                            m('td.sysinfo-value', String(meta.version)),
                        ]),
                    ].filter(Boolean))),
                ]),

                // The recordings shown beside a comparison, each with its own
                // sections (`beside_recordings`, dashboard::with_beside_metadata).
                besideRows(meta).length > 0 && m('div.sysinfo-group', [
                    m('h2.sysinfo-group-title', 'Shown beside the comparison'),
                    m('table.sysinfo-table', m('tbody', besideRows(meta).map(([name, summary]) =>
                        m('tr', [
                            m('td.sysinfo-label', name),
                            m('td.sysinfo-value', summary),
                        ])))),
                ]),

                // Sources (from per_source_metadata — nested: source -> subkey -> entry)
                Object.keys(psm).length > 0 && (() => {
                    const rows = [];
                    for (const [source, group] of Object.entries(psm)) {
                        if (!group || typeof group !== 'object') continue;
                        for (const [subKey, val] of Object.entries(group)) {
                            rows.push({ source, subKey, val });
                        }
                    }
                    if (rows.length === 0) return null;
                    return m('div.sysinfo-group', [
                        m('h2.sysinfo-group-title', 'Sources'),
                        m('table.sysinfo-table', [
                            m('thead', m('tr', [
                                m('th', 'Source'),
                                m('th', 'ID'),
                                m('th', 'Role'),
                                m('th', 'Version'),
                                m('th', 'Node'),
                                m('th', 'Instance'),
                            ])),
                            m('tbody', rows.map(({ source, subKey, val }) =>
                                m('tr', [
                                    m('td', source),
                                    m('td', subKey),
                                    m('td', val.role || ''),
                                    m('td', val.version || ''),
                                    m('td', val.node || ''),
                                    m('td', val.instance || ''),
                                ])
                            )),
                        ]),
                    ]);
                })(),

                descEntries.length > 0 && m('div.sysinfo-group', [
                    m('h2.sysinfo-group-title', `Metric Descriptions (${descEntries.length})`),
                    m('input.metadata-search', {
                        placeholder: 'Filter metrics...',
                        value: descFilter,
                        oninput: (e) => { descFilter = e.target.value; },
                    }),
                    m('div.metadata-desc-list', [
                        m('table.sysinfo-table', m('tbody',
                            descEntries.slice(0, 200).map(([name, desc]) =>
                                m('tr', [
                                    m('td.sysinfo-label', name),
                                    m('td.sysinfo-value', String(desc)),
                                ])
                            )
                        )),
                        descEntries.length > 200 && m('p.fg-secondary',
                            `Showing 200 of ${descEntries.length}. Use filter to narrow.`
                        ),
                    ]),
                ]),

                serviceQueries.length > 0 && m('div.sysinfo-group', [
                    m('h2.sysinfo-group-title', 'Service Queries'),
                    ...serviceQueries.map(sq => [
                        m('h3', sq.source),
                        sq.queries.kpis && m('table.sysinfo-table', [
                            m('thead', m('tr', [m('th', 'Title'), m('th', 'Type'), m('th', 'Query')])),
                            m('tbody', sq.queries.kpis.map(kpi =>
                                m('tr', [
                                    m('td', kpi.title || ''),
                                    m('td', kpi.metric_type || kpi.type || ''),
                                    m('td', m('code', kpi.query || '')),
                                ])
                            )),
                        ]),
                    ]),
                ]),

                m('div.sysinfo-group', [
                    m('h2.sysinfo-group-title', {
                        onclick: () => { rawExpanded = !rawExpanded; },
                        style: { cursor: 'pointer' },
                    }, [rawExpanded ? '\u25BE' : '\u25B8', ' Raw Metadata']),
                    rawExpanded && m('pre.sysinfo-json', JSON.stringify(meta, null, 2)),
                ]),
            ]);
        },
    };
};

// How the cgroup selector discovers cgroups: a function resolving to the
// names. In a comparison it searches every capture (`captureQueries` over
// `scopedQuery`, the selected node applied to each query), so the selector
// lists a cgroup any capture recorded; otherwise it searches the baseline
// through `baselineQuery`.
const cgroupDiscover = ({ compare, baselineQuery, scopedQuery, withNode, captureQueries }) =>
    (compare
        ? async () => discoverEveryCapture(
            (await captureQueries(scopedQuery)).map((query) => (q) => query(withNode(q))))
        : () => discoverCgroups(baselineQuery));

const renderCgroupSection = ({
    attrs,
    titleText,
    interval,
    chartsState,
    Chart,
    CgroupSelector,
    executePromQLRangeQuery,
    discover = () => discoverCgroups(executePromQLRangeQuery),
    applyResultToPlot,
    queryMetadata = null,
    pinTimeRange = null,
    substituteCgroupPattern,
    setActiveCgroupPattern,
    globalColorMapper,
    compare = false,
    Group = null,
}) => {
    // `/cgroups`, or `/cgroups@<key>` for another recording of a combined
    // archive: the expand link and the selection name this section's route.
    const sectionRoute = attrs.section?.route || '/cgroups';
    const sectionName = 'Cgroups';

    const leftGroups = attrs.groups.filter((g) => g.metadata?.side === 'left');
    const rightGroups = attrs.groups.filter((g) => g.metadata?.side === 'right');

    const leftPlots = leftGroups.flatMap((g) => collectGroupPlots(g));
    const rightPlots = rightGroups.flatMap((g) => collectGroupPlots(g));
    const rightByTitle = new Map(rightPlots.map((p) => [p.opts?.title, p]));
    const paired = new Set();
    const pairs = [];
    for (const left of leftPlots) {
        const title = left.opts?.title;
        const right = rightByTitle.get(title);
        if (right) paired.add(title);
        pairs.push({ left, right: right || null });
    }
    for (const right of rightPlots) {
        if (!paired.has(right.opts?.title)) {
            pairs.push({ left: null, right });
        }
    }

    const renderCgroupChart = (spec, label, legend) => {
        if (!spec) return null;
        const prefixedSpec = { ...spec, opts: { ...spec.opts }, noCollapse: true, compactGrid: true };
        return m('div.cgroup-chart', [
            m('span.cgroup-chart-label', label),
            m('div.chart-wrapper', [
                m(Chart, { spec: prefixedSpec, chartsState, interval }),
                expandLink(spec, sectionRoute),
                selectButton(spec, sectionRoute, sectionName, null, null),
            ]),
            legend,
        ]);
    };

    return m('div#section-content.cgroups-section', [
        m('h1.section-title', titleText),
        m(CgroupSelector, {
            groups: attrs.groups,
            executeQuery: executePromQLRangeQuery,
            discover,
            applyResultToPlot: applyResultToPlot,
            queryMetadata,
            pinTimeRange,
            substitutePattern: substituteCgroupPattern,
            setActiveCgroupPattern: (p) => { setActiveCgroupPattern(p); },
            sectionRoute,
        }),
        // In compare mode each pair is a Group: its charts draw every
        // capture, and the individual chart one overlay per selected
        // cgroup or group.
        compare ? pairs.map((pair) => m(Group, {
            key: pair.left?.opts?.title || pair.right?.opts?.title || '',
            name: pair.left?.opts?.title || pair.right?.opts?.title || '',
            subgroups: [
                { name: 'Aggregate', plots: pair.left ? [pair.left] : [] },
                { name: 'Individual', plots: pair.right ? [pair.right] : [] },
            ],
            sectionRoute,
            sectionName,
            interval,
        })) : m('div.cgroup-pairs',
            pairs.map((pair) => {
                const title = pair.left?.opts?.title || pair.right?.opts?.title || '';
                const description = pair.left?.opts?.description || pair.right?.opts?.description;
                // Only show a legend when the right-side chart has actual series data;
                // otherwise stale series_names can linger as "ghost" entries.
                const rightData = pair.right?.data;
                const hasData = Array.isArray(rightData) && rightData.length > 1
                    && Array.isArray(rightData[0]) && rightData[0].length > 0;
                const seriesNames = hasData ? (pair.right?.series_names || []) : [];
                const legend = seriesNames.length > 0 && m('div.cgroup-pair-legend',
                    seriesNames.map((name) =>
                        m('span.cgroup-legend-item', [
                            m('span.cgroup-legend-swatch', {
                                style: { background: globalColorMapper.getColorByName(name) },
                            }),
                            name,
                        ]),
                    ),
                );
                return m('div.cgroup-pair', [
                    m('div.cgroup-pair-header', [
                        m('span.chart-title', title),
                        description && m('span.chart-subtitle', description),
                    ]),
                    m('div.cgroup-pair-charts', [
                        renderCgroupChart(pair.left, 'Aggregate'),
                        renderCgroupChart(pair.right, 'Individual', legend),
                    ]),
                ]);
            }),
        ),
    ]);
};

export { createSystemInfoView, createMetadataView, renderCgroupSection, cgroupDiscover, collectServiceQueries };
