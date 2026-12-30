//! The System Info page's data in both viewers: the recorded `systeminfo`,
//! with its `storage` inventory when the agent recorded one, and without it
//! for a recording made before storage was.

use std::path::Path;

use rez::fixtures::{one_run, Recording};

use super::combined_test::view;

const WITH_STORAGE: &str = r#"{"hostname":"h1","os":"linux","cpus":4,"storage":[{"name":"nvme0n1","model":"Example NVMe SSD","serial":"EXAMPLE0001","firmware":"1.0.0","nsid":1,"size_bytes":4000787030016,"logical_block_size":4096,"physical_block_size":4096,"partitions":[{"name":"nvme0n1p1","number":1,"size_bytes":536870912,"mounts":[{"mountpoint":"/","fstype":"ext4"}]}]}]}"#;
const WITHOUT_STORAGE: &str = r#"{"hostname":"h1","os":"linux","cpus":4}"#;

fn recording(dir: &Path, systeminfo: &str) -> std::path::PathBuf {
    let path = dir.join("run.dendro");
    one_run(
        &path,
        &[Recording {
            labels: &[("source", "rezolus"), ("host", "h1")],
            metadata: &[("source", "rezolus"), ("systeminfo", systeminfo)],
            cpus: 1,
            busy_ns: 1,
            counter: None,
        }],
    );
    path
}

/// `/api/v1/systeminfo` as each backend answers it, parsed.
fn both(path: &Path) -> (serde_json::Value, serde_json::Value) {
    let state = view(path, &[]);
    let server: serde_json::Value =
        serde_json::from_str(&state.captures.systeminfo_by_id("baseline").unwrap()).unwrap();

    let mut reg = viewer::WasmCaptureRegistry::new();
    reg.attach("baseline", std::fs::read(path).unwrap(), "run.dendro")
        .unwrap();
    let wasm: serde_json::Value =
        serde_json::from_str(&reg.systeminfo("baseline").unwrap()).unwrap();
    (server, wasm)
}

#[test]
fn both_viewers_serve_the_storage_inventory() {
    let dir = tempfile::tempdir().unwrap();
    let (server, wasm) = both(&recording(dir.path(), WITH_STORAGE));
    assert_eq!(server, wasm);
    let expected: serde_json::Value = serde_json::from_str(WITH_STORAGE).unwrap();
    assert_eq!(server["storage"], expected["storage"]);
    assert_eq!(
        server["storage"][0]["partitions"][0]["mounts"][0]["mountpoint"],
        "/"
    );
}

#[test]
fn both_viewers_open_a_recording_without_storage() {
    let dir = tempfile::tempdir().unwrap();
    let (server, wasm) = both(&recording(dir.path(), WITHOUT_STORAGE));
    assert_eq!(server, wasm);
    assert_eq!(server["hostname"], "h1");
    assert!(server.get("storage").is_none());
}
