// The System Info page's Storage table, rendered from `systeminfo.storage`
// (the agent's sysfs block device inventory). Both viewers serve the
// recorded systeminfo JSON unchanged and render it with this one view, so
// this covers the page in each.
import assert from 'node:assert/strict';
import test from 'node:test';

// section_views.js imports chart_controls.js, which reads CSS custom
// properties at module load; stub the browser globals first.
globalThis.getComputedStyle = () => ({ getPropertyValue: () => '' });
if (typeof globalThis.document === 'undefined') {
    globalThis.document = { documentElement: {}, body: {} };
}
// A vnode-returning `m` is enough to render the view in node.
const isVnode = (x) => x != null && typeof x === 'object' && 'tag' in x;
globalThis.m = (tag, ...rest) => {
    const attrs = rest.length && rest[0] != null && typeof rest[0] === 'object'
        && !Array.isArray(rest[0]) && !isVnode(rest[0]) ? rest.shift() : {};
    return { tag, attrs, children: rest.length === 1 ? rest[0] : rest };
};

const { createSystemInfoView, renderStorage } =
    await import('../src/viewer/assets/lib/sections/section_views.js');

// Every vnode in a tree, depth first.
const walk = function* (node) {
    if (node == null || node === false) return;
    if (Array.isArray(node)) {
        for (const n of node) yield* walk(n);
        return;
    }
    if (!isVnode(node)) return;
    yield node;
    yield* walk(node.children);
};
const text = (node) => {
    if (node == null || node === false) return '';
    if (typeof node === 'string' || typeof node === 'number') return String(node);
    if (Array.isArray(node)) return node.map(text).join('');
    return isVnode(node) ? text(node.children) : '';
};
const byTag = (tree, tag) => [...walk(tree)].filter((n) => n.tag === tag);
const cells = (row) => (Array.isArray(row.children) ? row.children : [row.children]).map(text);

const view = createSystemInfoView({
    CpuTopology: 'CpuTopology',
    formatBytes: (b) => (b == null ? null : `${b} bytes`),
});
const render = (data) => view.view({ attrs: { data } });

const STORAGE = [
    {
        name: 'nvme0n1', controller: 'nvme0', transport: 'pcie', generic: 'ng0n1',
        model: 'Example NVMe SSD', serial: 'EXAMPLE0001', firmware: '1.0.0', nsid: 1,
        size_bytes: 4000787030016, logical_block_size: 4096, physical_block_size: 4096,
        rotational: false, scheduler: 'none', nr_requests: 1023, max_sectors_kb: 128,
        partitions: [
            { name: 'nvme0n1p1', number: 1, size_bytes: 536870912,
                mounts: [{ mountpoint: '/boot/efi', fstype: 'vfat' }] },
        ],
    },
    { name: 'sda', vendor: 'ATA', model: 'Example HDD', logical_block_size: 512,
        physical_block_size: 4096, rotational: true },
    { name: 'dm-0', dm_name: 'vg0-data', slaves: ['nvme0n1p2', 'nvme1n1p2'],
        mounts: [{ mountpoint: '/', fstype: 'xfs' }], mounts_omitted: 40 },
    // A device the agent could read almost nothing from.
    { name: 'vdb' },
];

test('each device is a row with what nvme list shows, each partition beneath it', () => {
    const tree = render({ hostname: 'h', os: 'linux', cpus: 4, storage: STORAGE });
    const group = byTag(tree, 'div.sysinfo-group.sysinfo-storage');
    assert.equal(group.length, 1, 'one Storage group on the page');
    assert.equal(text(byTag(group, 'h2.sysinfo-group-title')), 'Storage');

    const header = byTag(group, 'th.sysinfo-label').map(text);
    assert.deepEqual(header.slice(0, 7), ['Device', 'Model', 'Serial', 'Firmware', 'NSID', 'Size', 'LBA']);

    const devices = byTag(group, 'tr.sysinfo-storage-device').map(cells);
    assert.deepEqual(devices.map((r) => r[0]), ['nvme0n1', 'sda', 'dm-0', 'vdb']);
    const [nvme, sda, dm, vdb] = devices;
    assert.equal(dm[10], 'dm vg0-data, on nvme0n1p2 nvme1n1p2', 'a dm device names what it is built on');
    assert.equal(dm.at(-1), '/ (xfs), and 40 more not recorded', 'mounts past the cap are counted');
    assert.deepEqual(nvme.slice(0, 8), [
        'nvme0n1', 'Example NVMe SSD', 'EXAMPLE0001', '1.0.0', '1', '4.00 TB', '4096 B', 'solid state',
    ]);
    assert.equal(nvme[8], 'none');
    assert.equal(nvme[9], '1023 req, max 128 KB');
    assert.equal(nvme[10], 'nvme0, pcie, ng0n1');
    assert.equal(sda[1], 'ATA Example HDD');
    assert.equal(sda[6], '512 / 4096 B', 'logical / physical when they differ');
    assert.equal(sda[7], 'rotational');
    assert.ok(vdb.slice(1).every((c) => c === ''), `absent fields are empty cells: ${vdb}`);
    assert.ok(!vdb.includes('undefined') && !vdb.includes('null'));

    const parts = byTag(group, 'tr.sysinfo-storage-partition').map(cells);
    assert.equal(parts.length, 1);
    assert.equal(parts[0][0], '\u2514 nvme0n1p1');
    assert.equal(parts[0][5], '536.87 MB');
    assert.equal(parts[0].at(-1), '/boot/efi (vfat)');
    assert.equal(parts[0].length, header.length, 'a partition row fills every column');
    assert.equal(nvme.length, header.length);
});

test('a recording with no storage field still renders, without a Storage group', () => {
    const tree = render({ hostname: 'h', os: 'linux', kernel: '6.8.0', cpus: 4 });
    assert.equal(byTag(tree, 'div.sysinfo-group.sysinfo-storage').length, 0);
    const titles = byTag(tree, 'h2.sysinfo-group-title').map(text);
    assert.ok(titles.includes('System'), `the rest of the page renders: ${titles}`);
    assert.equal(renderStorage(undefined), null);
    assert.equal(renderStorage([]), null);
});

test('a combined archive shows each host\'s storage under its name', () => {
    const tree = render({
        h1: { hostname: 'h1', cpus: 4, storage: [{ name: 'nvme0n1' }] },
        h2: { hostname: 'h2', cpus: 4 },
    });
    const groups = byTag(tree, 'div.systeminfo-node');
    assert.equal(groups.length, 2);
    assert.equal(byTag(groups[0], 'div.sysinfo-group.sysinfo-storage').length, 1);
    assert.equal(byTag(groups[1], 'div.sysinfo-group.sysinfo-storage').length, 0);
});
