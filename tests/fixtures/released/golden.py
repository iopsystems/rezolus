#!/usr/bin/env python3
"""Write a golden file: what a released rezolus answers on the archives here.

Usage: golden.py REZOLUS_BINARY [SET]

SET is a key of SETS (default "v5.29.2"). Runs REZOLUS_BINARY's `mcp` server
over stdio and asks its `query` tool each of the set's queries on a copy of
each of its archives (reading a `.dendro` can leave SQLite's `-shm` and
`-wal` files beside it), and writes the set's output file. Each result is
kept as its series' labels and their (timestamp, value) points. The binary
must be the release that wrote the set's archives (see README.md).
"""

import json
import pathlib
import shutil
import subprocess
import sys
import tempfile

HERE = pathlib.Path(__file__).resolve().parent

SETS = {
    "v5.29.2": {
        "output": "golden.json",
        "archives": ["v5.29.2.rez", "v5.29.2.dendro"],
        "queries": [
            "cpu_cores",
            "rezolus_memory_usage_resident_set_size",
            "rate(cpu_usage[1s])",
            "sum by (state) (irate(cpu_usage[5s]))",
            "irate(blockio_operations[5s])",
            "irate(blockio_bytes[5s])",
            "irate(blockio_driver_errors[5s])",
            "irate(rezolus_context_switch[5s])",
            "irate(blockio_service_time[5s])",
            "irate(rezolus_memory_page_faults[5s])",
            "rate(rezolus_cpu_usage[1s])",
        ],
    },
    "v5.33.2-linux": {
        "output": "golden-v5.33.2-linux.json",
        "archives": ["v5.33.2-linux.rez", "v5.33.2-linux.dendro"],
        "queries": [
            "histogram_quantile(0.5, scheduler_runqueue_latency)",
            "histogram_quantile(0.99, scheduler_runqueue_latency)",
            "histogram_quantiles([0.5, 0.9, 0.99, 0.999], scheduler_runqueue_latency)",
            "histogram_percentiles([0.5, 0.99], scheduler_runqueue_latency)",
            "histogram_quantile(0.99, syscall_latency)",
            'histogram_quantile(0.99, syscall_latency{op="read"})',
            'histogram_quantiles([0.5, 0.99], syscall_latency{op="read"})',
            "histogram_percentiles([0.5, 0.9, 0.99], syscall_latency)",
            "histogram_quantile(0.99, blockio_device_latency)",
            'histogram_quantiles([0.5, 0.99], blockio_device_latency{op="write"})',
            "histogram_quantile(0.99, tcp_packet_latency)",
            "histogram_quantiles([0.5, 0.99], tcp_packet_latency)",
        ],
    },
}


def ask(binary, archive, queries):
    with tempfile.TemporaryDirectory() as scratch:
        copy = pathlib.Path(scratch) / archive
        shutil.copyfile(HERE / archive, copy)
        requests = [
            {"jsonrpc": "2.0", "id": 0, "method": "initialize", "params": {}},
            {"jsonrpc": "2.0", "method": "notifications/initialized"},
        ]
        for i, q in enumerate(queries, 1):
            requests.append({
                "jsonrpc": "2.0", "id": i, "method": "tools/call",
                "params": {"name": "query",
                           "arguments": {"parquet_file": str(copy), "query": q}},
            })
        out = subprocess.run(
            [binary, "mcp"], input="".join(json.dumps(r) + "\n" for r in requests),
            capture_output=True, text=True, check=True,
        ).stdout
    responses = {}
    for line in out.splitlines():
        r = json.loads(line)
        responses[r.get("id")] = r
    results = {}
    for i, q in enumerate(queries, 1):
        text = responses[i]["result"]["content"][0]["text"]
        matrix = json.loads(text)
        results[q] = sorted(
            ({"labels": s["metric"], "points": [[float(t), float(v)] for t, v in s["values"]]}
             for s in matrix["result"]),
            key=lambda s: sorted(s["labels"].items()),
        )
    return results


def main():
    binary = sys.argv[1]
    spec = SETS[sys.argv[2] if len(sys.argv) > 2 else "v5.29.2"]
    version = subprocess.run([binary, "--version"], capture_output=True, text=True,
                             check=True).stdout.strip()
    golden = {"written_by": version,
              "archives": {a: ask(binary, a, spec["queries"]) for a in spec["archives"]}}
    (HERE / spec["output"]).write_text(json.dumps(golden, indent=1, sort_keys=True) + "\n")


if __name__ == "__main__":
    main()
