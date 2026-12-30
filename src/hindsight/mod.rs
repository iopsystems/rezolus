use super::*;

use std::fs::OpenOptions;
use std::path::Path;

pub(crate) mod buffer;
mod config;
mod http;
pub(crate) mod state;

pub use config::Config;
use metriken_recorder as mr;
use state::{DumpToFileRequest, DumpToFileResponse, SharedState, TimeRange};

pub fn command() -> Command {
    Command::new("hindsight")
        .about("Continuously record to a rolling on-disk buffer for after-the-fact snapshots")
        .long_about(
            "Long-running daemon that subscribes to a Rezolus agent's replication stream\n\
             (/metrics/stream, served by agents from 5.21.0) and keeps a rolling,\n\
             high-resolution buffer on disk. When an incident happens you snapshot the\n\
             buffer to a `.dendro` file — effectively recording the minutes *before* the trigger,\n\
             at a resolution finer than your normal observability stack keeps.\n\n\
             The buffer is an ordinary `.dendro` recording with retention: everything older than\n\
             the lookback is evicted each time the lookback's start has moved a sixtieth of the\n\
             lookback (every 15 s for 15m), so the file stays bounded. It is readable\n\
             while it is being written — `rezolus view`, the MCP tools and\n\
             `rezolus recording metadata` all open it live — and a snapshot is a consistent\n\
             point-in-time copy taken without pausing the recording.\n\n\
             Configuration is a TOML file (the only argument). It sets the sampling interval\n\
             ([general] interval, e.g. 1s), how far back the buffer reaches ([general] duration,\n\
             e.g. 15m), the agent to read from ([general] source), and the snapshot output path\n\
             ([general] output). The buffer and its snapshots are .dendro archives; an output\n\
             not ending in .dendro is refused at startup; a rezolus 5.x hindsight (5.27.0 or\n\
             later) wrote such a path as .rez. See config/hindsight.toml for a documented\n\
             starting point.\n\n\
             TRIGGERING A SNAPSHOT: send SIGHUP to write the buffer to a timestamped file beside\n\
             the output path (rezolus-20260915T204500Z.dendro for output rezolus.dendro) without\n\
             stopping the daemon. A SIGHUP during a capture is ignored. Optionally set\n\
             [general] listen to enable an HTTP endpoint for remote status/dump requests;\n\
             POST /dump/file writes the output path itself. Either way the recording keeps\n\
             running for the whole of the snapshot — a capture costs no samples, including\n\
             the samples taken while it is being written.\n\n\
             STOPPING: SIGTERM or SIGINT (what systemctl stop and ctrl-c send) captures the\n\
             buffer the same way, then exits with status 0, or 1 if that capture failed. A\n\
             stop during a SIGHUP capture exits when that capture completes. A second stop\n\
             exits at once with status 2, removing the buffer directory and abandoning the\n\
             capture in progress.\n\n\
             EXAMPLE:\n    \
             # Run the rolling-buffer daemon using the example config\n    \
             rezolus hindsight config/hindsight.toml",
        )
        .arg(
            clap::Arg::new("CONFIG")
                .help("Path to the hindsight TOML config (e.g. config/hindsight.toml); see that file for interval/duration/source/output; then every *.toml in <dir>/<stem>.d/ (e.g. /etc/rezolus/hindsight.d/) is merged over it, in file-name order")
                .value_parser(value_parser!(PathBuf))
                .action(clap::ArgAction::Set)
                .required(true)
                .index(1),
        )
}

/// The log drain, held here so [`exit`] can flush it from anywhere in the
/// daemon: the log is written by a background thread, and
/// `std::process::exit` runs no destructors, so a line logged just before it
/// could otherwise be lost.
static LOG_DRAIN: std::sync::Mutex<Option<crate::common::LogDrain>> = std::sync::Mutex::new(None);

/// Flush the log, then exit with `code`.
fn exit(code: i32) -> ! {
    drop(LOG_DRAIN.lock().unwrap_or_else(|e| e.into_inner()).take());
    std::process::exit(code)
}

/// Runs the Rezolus `flight-recorder`: a Rezolus client that subscribes to the
/// agent's replication stream and keeps a rolling archive buffer covering the
/// configured lookback. On SIGHUP it writes the buffer to a timestamped file
/// beside the output path; on SIGTERM or SIGINT it does the same and exits.
///
/// This is intended to be run as a daemon that allows retroactive collection of
/// high-resolution metrics in the event of an anomaly. To be effective the
/// collection `interval` should be more frequent than your observability stack
/// allows for, for example per-second collection in an environment with only
/// minutely metrics. Additionally the `duration` should allow adequate time to
/// not only cover the duration of an anomalous event but give time for an
/// engineer or automated process to respond and trigger a snapshot.
///
/// The buffer is the same archive writer the recorder uses (metriken-storage's
/// `ArchiveWriter`), with retention configured — see [`buffer`]. That is what replaced the fixed-size
/// ring of 4 KB slots: a ring nothing but hindsight could read, whose dump
/// copied a buffer that was being overwritten in place and could therefore
/// tear.
///
/// Optionally, an HTTP endpoint can be enabled to allow remote triggering of
/// snapshots without terminating the service.
pub fn run(config: Config) {
    let config: Arc<Config> = config.into();

    *LOG_DRAIN.lock().unwrap_or_else(|e| e.into_inner()) =
        Some(configure_logging(config.log().level().to_tracing_level()));
    info!(
        "config files read, in order: {}",
        crate::common::config_files::describe(config.files())
    );

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .worker_threads(1)
        .thread_name("rezolus")
        .build()
        .expect("failed to launch async runtime");

    // Wakes the recording loop after a signal changes `signals::STATE`, so a
    // capture starts without waiting for a tick. The loop reads the state
    // itself; a full channel already holds a wake, so dropping another loses
    // nothing.
    let (signal_tx, mut signal_rx) = tokio::sync::mpsc::channel::<()>(1);
    listen_for_signals(&rt, signal_tx);

    let url = config.general().url();

    let async_client = match reqwest::Client::builder().http1_only().build() {
        Ok(c) => c,
        Err(e) => {
            error!("error connecting to Rezolus: {e}");
            exit(1);
        }
    };

    let interval_dur: Duration = config.general().interval().into();
    let lookback: Duration = config.general().duration().into();
    let timeout = crate::recorder::tick_timeout(interval_dur);

    // Detect the agent before the output file and the buffer exist: its
    // stream, or a refusal naming its version. An agent that cannot stream,
    // or is not there, ends the run before anything is created.
    let probe: Arc<dyn mr::Probe> = Arc::new(crate::recorder::agent_probe::RezolusProbe::new(
        async_client.clone(),
    ));
    let spec = mr::EndpointSpec::new(url.clone()).with_transport(mr::Transport::Stream);
    let mut detect_cfg = mr::DetectConfig::new(interval_dur, timeout);
    detect_cfg.wire_names = crate::recorder::stream::ACCEPTED_WIRE_NAMES.to_vec();
    let detected = rt.block_on(mr::detect(
        &async_client,
        &detect_cfg,
        vec![spec],
        probe.as_ref(),
    ));
    match &detected[0] {
        mr::Detected::Streamed { .. } => {}
        mr::Detected::Refused { reason, .. } => {
            error!("the agent at {url} cannot serve its replication stream: {reason}");
            error!(
                "hindsight records an agent over /metrics/stream, which agents from 5.21.0 \
                 serve; check that the path is reachable if a proxy sits in between, or \
                 run a rezolus 5.x hindsight ({} or later) for an older agent",
                crate::recorder::RELEASE_5X
            );
            exit(1);
        }
        mr::Detected::Pending { reason, .. } => {
            error!("could not subscribe to the agent at {url}: {reason}");
            exit(1);
        }
        mr::Detected::Scraped { .. } => unreachable!("a declared stream is never scraped"),
    }

    let output = config.general().output();

    // Fail fast rather than after fifteen minutes of buffering: if the output
    // cannot be written there is no point recording anything to dump into it.
    if let Err(e) = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&output)
    {
        error!("failed to open destination file: {e}");
        exit(1);
    }

    let buffer_dir = config.general().buffer_dir();

    // Created if absent, so a hand-run daemon works without the operator
    // preparing anything. Under systemd `StateDirectory=rezolus` has already
    // made it, with the right ownership for `User=rezolus` — which is the case
    // that would otherwise fail, since a non-root service cannot create a
    // directory under `/var/lib` itself.
    if let Err(e) = std::fs::create_dir_all(&buffer_dir) {
        eprintln!(
            "could not create the buffer directory {}: {e}\n\
             Set `buffer_dir` in the config, or run under a unit with \
             `StateDirectory=rezolus`.",
            buffer_dir.display()
        );
        exit(1);
    }

    // The buffer lives in a private directory inside it, so its `-wal`/`-shm`
    // sidecars cannot collide with anything and the whole lot is removed
    // together when the daemon exits cleanly.
    let staging = match tempfile::TempDir::new_in(&buffer_dir) {
        Ok(t) => t,
        Err(error) => {
            eprintln!("could not open a buffer directory in: {buffer_dir:?}\n{error}");
            exit(1);
        }
    };
    signals::set_buffer_dir(staging.path());
    let buffer_path = staging.path().join("hindsight.dendro");

    // Segment size tracks the interval rather than being fixed: the
    // writer's 900 rows is a segment per ~15 minutes at the default 1 s
    // interval, which a faster buffer wants smaller. Everything else about the
    // seal policy — the byte cap and the age cap — stays the writer's.
    let mut policy = dendro::seal::SealPolicy::default();
    if let Some(rows) = config.general().segment_rows() {
        // `max(1)`: a zero row target would seal a one-row segment every tick
        // forever rather than doing anything useful with the 0.
        policy.max_rows = rows.max(1);
    }
    let mut recorder_cfg = mr::RecorderConfig::new(buffer_path.clone(), interval_dur);
    recorder_cfg.writer = mr::WriterConfig {
        seal: policy,
        ..mr::WriterConfig::default()
    };
    recorder_cfg.timeout = timeout;
    recorder_cfg.wire_names = crate::recorder::stream::ACCEPTED_WIRE_NAMES.to_vec();
    // The buffer is a recording with retention: everything older than the
    // lookback, measured back from the newest row, is evicted. The recorder
    // runs a retention pass once the cutoff has moved a sixtieth of the
    // lookback; a pass costs the writer about the same whether or not it
    // drops anything.
    recorder_cfg.retain = Some(lookback);
    // A dump copies the buffer while it records. The agent's frame for an
    // interval arrives just after the recorder's aligned tick, so committed
    // on the tick it waits for the next one and a dump is one interval
    // behind. At 1 s, dumps taken at random points ended 1.0 s earlier
    // committing on the tick than on arrival, which matches what hindsight
    // did before it recorded through metriken-recorder.
    recorder_cfg.commit_streams_on_arrival = true;
    let (recorder, _ids, mut events) = match rt.block_on(mr::Recorder::start(
        recorder_cfg,
        async_client.clone(),
        probe,
        detected,
        Vec::new(),
    )) {
        Ok(started) => started,
        Err(e) => {
            error!("failed to create the hindsight buffer: {e}");
            signals::remove_buffer_dir();
            exit(1);
        }
    };
    info!(
        "buffering {} of metrics at {} in {}",
        humantime::format_duration(lookback),
        humantime::format_duration(interval_dur),
        buffer_path.display()
    );

    let shared_state = Arc::new(SharedState::new(
        buffer_path.clone(),
        output.clone(),
        interval_dur,
        lookback,
    ));

    let (dump_tx, mut dump_rx) = tokio::sync::mpsc::channel::<DumpToFileRequest>(8);

    if let Some(listen_addr) = config.general().listen() {
        let shared = shared_state.clone();
        rt.spawn(async move {
            http::serve(listen_addr, shared, dump_tx).await;
        });
    }

    let (agent_lost, capture_failed) = rt.block_on(async move {
        // The stop's capture failed: exit 1 rather than 0, so a supervisor
        // can tell the buffer was not saved.
        let mut capture_failed = false;
        // The agent stopped recording (refused on a reconnect, or its rows could
        // not be recorded): capture the buffer, then exit.
        let mut agent_lost = false;
        // Whether the capture that ends the run has started. A capture
        // already in flight when the refusal arrives was snapshotted before
        // it, so the refusal starts one of its own after that.
        let mut refusal_capture_started = false;

        // Dumps run OFF this loop — that is the whole shape of what follows.
        // Every dump is spawned and its result comes back asynchronously,
        // because a `select!` does not poll its other branches while a handler
        // body is awaiting, and `MissedTickBehavior::Skip` DISCARDS the ticks
        // that go by in the meantime rather than deferring them. A dump taken
        // inline therefore does not delay samples, it deletes them — worst on
        // the large buffers an incident is captured from, and precisely over
        // the minutes after the trigger when the incident is still unfolding.
        let mut dumps = tokio::task::JoinSet::new();
        // One dump at a time, whatever triggered it: they all write the same
        // output path, and serializing keeps the guarantee the in-loop version
        // gave for free — a caller is told about a file holding its own copy,
        // not one another dump renamed into place a moment later. Waiting for
        // the gate happens on the spawned task, so the loop keeps ticking.
        let dump_gate = Arc::new(tokio::sync::Mutex::new(()));
        // The signal-triggered capture, which has no caller to reply to: it
        // reports back here so its completion is logged from the loop and the
        // state machine advances in one place.
        let (capture_tx, mut capture_rx) = tokio::sync::mpsc::channel::<DumpToFileResponse>(1);
        let mut capturing = false;

        loop {
            tokio::select! {
                biased;

                Some(request) = dump_rx.recv() => {
                    debug!("received dump-to-file request via HTTP");
                    let (buffer_path, output, range) =
                        (buffer_path.clone(), output.clone(), request.time_range);
                    let gate = dump_gate.clone();
                    dumps.spawn(async move {
                        let _serialized = gate.lock().await;
                        // On a blocking thread: a large copy must not
                        // park the HTTP server along with the tick.
                        let response = tokio::task::spawn_blocking(move || {
                            dump_to_file(&buffer_path, &output, &range)
                        })
                        .await
                        .unwrap_or_else(|e| {
                            DumpToFileResponse::error(format!("the dump task failed: {e}"))
                        });
                        // The reply moved off the loop with the work; a failure
                        // is still a reply, and still reaches the caller.
                        let _ = request.response_tx.send(response);
                    });
                }

                // Reap finished HTTP dumps so the set cannot grow unbounded.
                // They have already answered their own callers.
                Some(_) = dumps.join_next(), if !dumps.is_empty() => {}

                Some(response) = capture_rx.recv() => {
                    capturing = false;
                    // The run ends after this capture if a stop was asked for,
                    // or if it is the capture a refusal started.
                    let stop = signals::STATE.load(Ordering::SeqCst) == signals::TERMINATING
                        || (agent_lost && refusal_capture_started);
                    // Otherwise back to RUNNING BEFORE the log line, so a
                    // signal sent on seeing that line is acted on as a new
                    // request rather than as one made during the capture.
                    // After a refusal, CAPTURING instead: the check below
                    // starts the capture that ends the run. A compare-and-swap:
                    // the signal task runs on another thread, and a stop it
                    // stored since must not be overwritten.
                    let terminating = stop || {
                        let next = if agent_lost { signals::CAPTURING } else { signals::RUNNING };
                        signals::STATE
                            .compare_exchange(
                                signals::CAPTURING,
                                next,
                                Ordering::SeqCst,
                                Ordering::SeqCst,
                            )
                            .is_err()
                    };
                    if terminating && response.error.is_some() {
                        capture_failed = true;
                    }
                    log_capture(&response);
                    if terminating {
                        break;
                    }
                }

                // A signal changed the signal state; the check below acts on
                // it.
                Some(_) = signal_rx.recv() => {}

                event = events.recv() => match event {
                    // Cumulative, so a dropped one loses nothing.
                    Some(mr::Event::Committed { passes_total, first_ts, ts, .. }) => {
                        shared_state.set_ticks(passes_total);
                        shared_state.set_at_retention_bound(
                            Duration::from_nanos(ts.saturating_sub(first_ts)) >= lookback,
                        );
                    }
                    Some(mr::Event::Dropped { reason, .. }) => {
                        warn!("the agent's stream ended ({reason}); reconnecting");
                    }
                    Some(mr::Event::Reconnected { .. }) => {
                        info!("the agent's stream reconnected");
                    }
                    Some(mr::Event::Restarted { version, .. }) => info!(
                        "the buffer's metadata now records the agent restart (an epoch entry \
                         in its recorder layer; version {})",
                        version.as_deref().unwrap_or("not reported")
                    ),
                    // Hindsight records one agent, so when it stops
                    // recording (refused on a reconnect, or its rows cannot
                    // be recorded) hindsight captures the buffer and exits.
                    Some(
                        event @ (mr::Event::Refused { .. } | mr::Event::SourceFailed { .. }),
                    ) if !agent_lost => {
                        match event {
                            mr::Event::Refused { reason, .. } => error!(
                                "the agent at {url} can no longer serve /metrics/stream \
                                 ({reason}); capturing the buffer and exiting"
                            ),
                            mr::Event::SourceFailed { reason, .. } => error!(
                                "the agent at {url}'s rows could not be recorded ({reason}); \
                                 capturing the buffer and exiting"
                            ),
                            _ => {}
                        }
                        agent_lost = true;
                        // A capture already asked for (or a stop's) serves;
                        // otherwise ask for one. A compare-and-swap, as the
                        // signal task may change the state meanwhile.
                        let _ = signals::STATE.compare_exchange(
                            signals::RUNNING,
                            signals::CAPTURING,
                            Ordering::SeqCst,
                            Ordering::SeqCst,
                        );
                    }
                    Some(mr::Event::LabelsNotApplied { labels, .. }) => warn!(
                        "{url}: its {} label(s) arrived late and are not on the buffer's \
                         recording, so a dump does not carry them; hindsight takes no labels \
                         of its own",
                        labels
                            .iter()
                            .map(|(k, v)| format!("{k}={v}"))
                            .collect::<Vec<_>>()
                            .join(", ")
                    ),
                    Some(mr::Event::Failed { error }) => fatal(&error, &buffer_path),
                    Some(_) => {}
                    // The recorder stopped without saying why; what it wrote
                    // is in the buffer.
                    None => fatal("the recorder stopped", &buffer_path),
                },
            }

            // A signal-triggered capture (SIGHUP, or the capture a stop
            // takes), started here and finished on the `capture_rx` arm above.
            // The recording goes on running underneath it, and the loop is
            // free the whole time. A SIGHUP during it is ignored; a stop
            // during it exits when it completes.
            if !capturing {
                let state = signals::STATE.load(Ordering::SeqCst);
                if state != signals::RUNNING {
                    // A capture was asked for and has not started. If a stop
                    // was asked for too (STOPPING, or TERMINATING when it came
                    // after a SIGHUP), this capture is the last: the loop exits
                    // when it completes.
                    if state == signals::STOPPING {
                        let _ = signals::STATE.compare_exchange(
                            signals::STOPPING,
                            signals::TERMINATING,
                            Ordering::SeqCst,
                            Ordering::SeqCst,
                        );
                    }
                    capturing = true;
                    if agent_lost {
                        refusal_capture_started = true;
                    }
                    info!("capture in progress; the recording continues");
                    // NOT `output`. An HTTP dump writes there because its
                    // caller asked for exactly that path; a signal-triggered
                    // capture has no caller and no such instruction, and
                    // `output` is where an operator's deliberate captures
                    // live. Writing there on every stop would mean restarting
                    // the service overwrites the incident somebody saved —
                    // destroying data they chose to keep, which is worse than
                    // the window this capture exists to preserve.
                    let output = shutdown_capture_path(&output, wall_ns());
                    let buffer_path = buffer_path.clone();
                    let (gate, done) = (dump_gate.clone(), capture_tx.clone());
                    tokio::spawn(async move {
                        let _serialized = gate.lock().await;
                        let response = tokio::task::spawn_blocking(move || {
                            dump_to_file(&buffer_path, &output, &TimeRange::default())
                        })
                        .await
                        .unwrap_or_else(|e| {
                            DumpToFileResponse::error(format!("the capture task failed: {e}"))
                        });
                        let _ = done.send(response).await;
                    });
                }
            }
        }

        // A dump in flight at shutdown is finished, not abandoned: its caller
        // is still waiting on a reply, and the buffer it is reading lives in a
        // staging directory this function removes on the way out.
        if !dumps.is_empty() {
            info!("waiting for {} dump(s) in flight", dumps.len());
            while dumps.join_next().await.is_some() {}
        }
        // The buffer is temporary: stop recording and remove it.
        recorder.discard().await;
        (agent_lost, capture_failed)
    });

    // Reached once the loop has stopped: remove the buffer directory, saying
    // where it is if that fails. It has to happen here because
    // `std::process::exit`, which `exit` calls, runs no destructors; `exit`
    // drops the log drain first. Until here, `staging` removes it on an unwind.
    let _ = staging.keep();
    signals::remove_buffer_dir();
    if agent_lost || capture_failed {
        exit(1);
    }
    // The runtime first, so a line logged while it shuts down still reaches
    // the drain.
    drop(rt);
    drop(LOG_DRAIN.lock().unwrap_or_else(|e| e.into_inner()).take());
}

/// Hindsight's signal state. Separate from `crate::STATE`, which the recorder
/// uses.
mod signals {
    use std::ffi::OsString;
    use std::io::ErrorKind;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::AtomicUsize;
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    /// The buffer directory, for a forced exit to remove.
    static BUFFER_DIR: Mutex<Option<PathBuf>> = Mutex::new(None);

    pub fn set_buffer_dir(dir: &Path) {
        *BUFFER_DIR.lock().unwrap_or_else(|e| e.into_inner()) = Some(dir.to_path_buf());
    }

    /// Remove the buffer directory, saying on stderr where it is if that
    /// fails. Called on a clean exit and on a forced one, which skips
    /// destructors.
    pub fn remove_buffer_dir() {
        if let Some(dir) = BUFFER_DIR.lock().unwrap_or_else(|e| e.into_inner()).take() {
            if let Err((left, error)) = remove_dir(&dir) {
                eprintln!(
                    "could not remove the buffer directory {}: {error}",
                    left.display()
                );
            }
        }
    }

    /// How long [`remove_dir`] retries a removal that fails.
    const REMOVE_FOR: Duration = Duration::from_millis(500);

    /// Remove `dir` and everything in it while other threads of this process
    /// may still be creating files in it: on a forced exit the recording loop
    /// and a capture are still running, and SQLite opens its `-wal`, `-shm`
    /// and journal files by path. A file created after `remove_dir_all` has
    /// listed the directory makes its final `rmdir` fail with "directory not
    /// empty".
    ///
    /// So the directory is first renamed to a sibling name: a file opened by
    /// path in `dir` after that fails with "not found" rather than landing in
    /// the directory being removed, or anywhere else. Files already open stay
    /// writable until closed, on Linux and macOS alike, and their names are
    /// removed regardless. A path resolved just before the rename can still
    /// put one file in the renamed directory, so the removal is retried, for
    /// at most [`REMOVE_FOR`]. If the rename fails, the directory is removed
    /// in place, retried likewise.
    ///
    /// On failure, returns the path that is left behind with the error.
    pub fn remove_dir(dir: &Path) -> Result<(), (PathBuf, std::io::Error)> {
        let doomed = match (dir.parent(), dir.file_name()) {
            (Some(parent), Some(name)) => {
                let mut renamed = OsString::from(".");
                renamed.push(name);
                renamed.push(format!(".removing-{}", std::process::id()));
                parent.join(renamed)
            }
            _ => dir.to_path_buf(),
        };
        let target = match std::fs::rename(dir, &doomed) {
            Ok(()) => doomed,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
            Err(_) => dir.to_path_buf(),
        };
        let deadline = Instant::now() + REMOVE_FOR;
        loop {
            match std::fs::remove_dir_all(&target) {
                Ok(()) => return Ok(()),
                Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
                Err(e) if Instant::now() >= deadline => return Err((target, e)),
                Err(_) => std::thread::sleep(Duration::from_millis(1)),
            }
        }
    }

    /// What signals have asked of the daemon. Read and written by the signal
    /// task and the recording loop.
    pub static STATE: AtomicUsize = AtomicUsize::new(RUNNING);

    /// Recording, with no capture asked for.
    pub const RUNNING: usize = 0;
    /// A capture was asked for (SIGHUP) or is in flight; recording continues
    /// after it.
    pub const CAPTURING: usize = 1;
    /// A stop was asked for while a capture was asked for or in flight: exit
    /// once that capture completes.
    pub const TERMINATING: usize = 2;
    /// A stop was asked for with no capture in flight: capture, then exit.
    pub const STOPPING: usize = 3;
}

/// What a signal asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Request {
    /// SIGHUP: capture the buffer and keep recording.
    Capture,
    /// SIGTERM or SIGINT: capture the buffer, then exit.
    Stop,
}

/// Apply a signal to [`signals::STATE`]. A SIGHUP while a capture is pending
/// or in progress is ignored. A stop while a capture is pending or in progress
/// exits once that capture completes, and a second stop exits at once with
/// status 2. The state changes by compare-and-swap, because the recording loop
/// changes it from another thread.
fn on_signal(request: Request) {
    let mut from = signals::STATE.load(Ordering::SeqCst);
    let applied = loop {
        let to = match (request, from) {
            (Request::Capture, signals::RUNNING) => signals::CAPTURING,
            (Request::Stop, signals::RUNNING) => signals::STOPPING,
            (Request::Stop, signals::CAPTURING) => signals::TERMINATING,
            _ => break false,
        };
        match signals::STATE.compare_exchange(from, to, Ordering::SeqCst, Ordering::SeqCst) {
            Ok(_) => break true,
            Err(now) => from = now,
        }
    };
    match (request, applied, from) {
        (Request::Capture, true, _) => {
            info!("SIGHUP: capturing the buffer; the recording continues")
        }
        (Request::Capture, false, _) => {
            info!("SIGHUP ignored: a capture is pending or in progress")
        }
        (Request::Stop, true, signals::RUNNING) => {
            info!("stop requested: capturing the buffer, then exiting")
        }
        (Request::Stop, true, _) => {
            info!("stop requested: exiting once the capture in progress completes")
        }
        (Request::Stop, false, _) => {
            // A second stop exits at once: `std::process::exit` runs no
            // destructors, so the buffer directory is removed here, and the
            // line goes straight to stderr rather than through the log, whose
            // flush in [`exit`] can wait up to about a second.
            eprintln!("second stop requested: exiting now");
            signals::remove_buffer_dir();
            std::process::exit(2);
        }
    }
}

/// Route SIGHUP to a capture and SIGTERM and SIGINT to a stop, waking the
/// recording loop through `wake` after each.
fn listen_for_signals(rt: &tokio::runtime::Runtime, wake: tokio::sync::mpsc::Sender<()>) {
    use tokio::signal::unix::{signal, SignalKind};
    let _guard = rt.enter();
    let listen = |kind: SignalKind| {
        signal(kind).unwrap_or_else(|e| {
            error!("could not listen for signals: {e}");
            exit(1);
        })
    };
    let (mut hup, mut term, mut int) = (
        listen(SignalKind::hangup()),
        listen(SignalKind::terminate()),
        listen(SignalKind::interrupt()),
    );
    rt.spawn(async move {
        loop {
            let request = tokio::select! {
                _ = hup.recv() => Request::Capture,
                _ = term.recv() => Request::Stop,
                _ = int.recv() => Request::Stop,
            };
            on_signal(request);
            let _ = wake.try_send(());
        }
    });
}

/// Write the buffer out to the configured output path.
///
/// This is the whole of what the ring's `perform_dump_to_file` did by walking
/// slots and running a msgpack→parquet conversion over them. It touches
/// neither the buffer nor the writer: the copy reads a point-in-time snapshot
/// from its own connection while the recording continues.
fn dump_to_file(buffer_path: &Path, output: &Path, range: &TimeRange) -> DumpToFileResponse {
    match buffer::dump(buffer_path, output, range) {
        Ok(summary) => DumpToFileResponse::success(output.to_path_buf(), summary),
        Err(e) => DumpToFileResponse::error(e),
    }
}

/// Where a signal-triggered capture goes: `output`'s directory and stem, a
/// UTC timestamp, and `output`'s extension.
///
/// `/var/lib/rezolus/rezolus.dendro` becomes
/// `/var/lib/rezolus/rezolus-20260915T204500Z.dendro`.
///
/// Timestamped rather than a fixed second name so that successive restarts do
/// not overwrite each other either — two stops a minute apart are two
/// different windows, and the second is not more interesting than the first.
/// It does mean these accumulate; retention for them is deliberately not
/// handled here, because a file an operator may be about to read is not
/// something a daemon should delete on its own schedule.
fn shutdown_capture_path(output: &Path, now_ns: u64) -> PathBuf {
    let stamp = chrono::DateTime::from_timestamp_nanos(now_ns as i64)
        .format("%Y%m%dT%H%M%SZ")
        .to_string();
    let stem = output
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "rezolus".to_string());
    let name = match output.extension() {
        Some(ext) => format!("{stem}-{stamp}.{}", ext.to_string_lossy()),
        None => format!("{stem}-{stamp}"),
    };
    output.with_file_name(name)
}

/// Report a signal-triggered capture. It is the only trace such a capture
/// leaves: there is no caller to answer, so a failure that is not logged here
/// is a failure nobody ever hears about.
fn log_capture(response: &DumpToFileResponse) {
    if let Some(error) = &response.error {
        error!("dump failed: {}", error);
    } else if let Some(summary) = &response.summary {
        // The span is what an operator actually wants to read back ("did I
        // catch the incident?"), so it leads; whole seconds because nanosecond
        // precision here is noise.
        let span = summary.retained().unwrap_or_default();
        info!(
            "capture complete: {} of metrics, {} rows across {} tables \
             ({} bytes) written to {}",
            humantime::format_duration(Duration::from_secs(span.as_secs())),
            summary.rows,
            summary.tables.len(),
            summary.bytes,
            response.path.display()
        );
    }
}

/// A buffer write that failed is not recoverable in place — but everything
/// committed before it is, and unlike the ring it is in a file anything can
/// open. Say where before exiting.
fn fatal(error: &str, buffer_path: &Path) -> ! {
    error!("the hindsight buffer failed: {error}");
    error!(
        "note: everything recorded so far is readable at {}",
        buffer_path.display()
    );
    exit(1);
}

fn wall_ns() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos() as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One removal of a directory while another thread keeps creating files
    /// in it by path, as the recording loop and a capture do when a second
    /// stop exits. Returns whether the directory is gone, the removal's
    /// result, and what is left in the parent.
    fn remove_while_writing(
        files: usize,
    ) -> (
        bool,
        Result<(), (std::path::PathBuf, std::io::Error)>,
        Vec<String>,
    ) {
        use std::sync::atomic::{AtomicBool, AtomicUsize};
        use std::sync::Arc;
        let parent = tempfile::tempdir().expect("a parent directory");
        let dir = parent.path().join("buffer");
        std::fs::create_dir(&dir).expect("the buffer directory");
        for i in 0..files {
            std::fs::File::create(dir.join(format!("segment-{i}"))).expect("a file");
        }
        let stop = Arc::new(AtomicBool::new(false));
        let created = Arc::new(AtomicUsize::new(0));
        let writer = {
            let (dir, stop, created) = (dir.clone(), stop.clone(), created.clone());
            std::thread::spawn(move || {
                let mut n = 0;
                while !stop.load(Ordering::SeqCst) {
                    if std::fs::File::create(dir.join(format!("new-{n}"))).is_ok() {
                        created.fetch_add(1, Ordering::SeqCst);
                    }
                    n += 1;
                }
            })
        };
        while created.load(Ordering::SeqCst) == 0 {
            std::thread::yield_now();
        }
        let result = signals::remove_dir(&dir);
        stop.store(true, Ordering::SeqCst);
        writer.join().expect("the writer thread");
        let left = std::fs::read_dir(parent.path())
            .expect("the parent directory")
            .map(|e| {
                e.expect("an entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        (!dir.exists(), result, left)
    }

    /// The buffer directory is gone after a removal while another thread
    /// keeps creating files in it, as on a second stop, and nothing is left
    /// in its parent: no renamed copy, and no file that was created after the
    /// rename. A single `remove_dir_all` failed every attempt with "directory
    /// not empty". Repeated, because the race is between two threads.
    #[test]
    fn the_buffer_dir_is_removed_while_files_are_created_in_it() {
        for attempt in 0..20 {
            let (gone, result, left) = remove_while_writing(200);
            assert!(
                gone && result.is_ok() && left.is_empty(),
                "attempt {attempt}: gone {gone}, {result:?}, left in the parent {left:?}"
            );
        }
    }

    /// A signal-triggered capture must never land on `output`: that is where
    /// an operator's deliberate `POST /dump/file` captures go, and a service
    /// restart would otherwise overwrite an incident somebody saved.
    #[test]
    fn a_shutdown_capture_does_not_land_on_the_output_path() {
        let out = Path::new("/var/lib/rezolus/rezolus.dendro");
        let got = shutdown_capture_path(out, 1_789_425_944_000_000_000);
        assert_ne!(got, out.to_path_buf(), "must not clobber the output path");
        assert_eq!(
            got,
            Path::new("/var/lib/rezolus/rezolus-20260914T224544Z.dendro"),
            "same directory and extension, stem stamped with the capture time"
        );
    }

    /// Two stops close together are two different windows; neither is more
    /// interesting than the other, so neither may overwrite the other.
    #[test]
    fn two_shutdown_captures_do_not_collide() {
        let out = Path::new("/var/lib/rezolus/rezolus.dendro");
        let a = shutdown_capture_path(out, 1_789_425_944_000_000_000);
        let b = shutdown_capture_path(out, 1_789_425_999_000_000_000);
        assert_ne!(a, b);
    }

    /// An output path with no extension still produces a distinct name rather
    /// than panicking or returning the input.
    #[test]
    fn a_shutdown_capture_handles_an_extensionless_output() {
        let out = Path::new("/var/lib/rezolus/buffer");
        let got = shutdown_capture_path(out, 1_789_425_944_000_000_000);
        assert_ne!(got, out.to_path_buf());
        assert_eq!(got, Path::new("/var/lib/rezolus/buffer-20260914T224544Z"));
    }
}
