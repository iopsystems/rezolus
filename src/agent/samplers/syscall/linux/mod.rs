mod syscall;

pub const MAX_SYSCALL_ID: usize = 1024;

/// The syscall lookup table for the architecture rezolus was built for: the
/// group (counter index) of each syscall id, 0 for `other`.
pub fn syscall_lut() -> Vec<u64> {
    lut_from(syscall_numbers::native::sys_call_name)
}

/// The lookup table for the architecture whose id-to-name function is `name`.
fn lut_from(name: fn(i64) -> Option<&'static str>) -> Vec<u64> {
    (0..MAX_SYSCALL_ID)
        .map(|id| name(id as i64).map_or(0, syscall_group))
        .collect()
}

/// The group of a syscall, by name. The numbers are the BPF program's counter
/// indices and must match the `op` each index is published under in
/// `syscall/stats.rs` and `syscall/mod.rs`.
fn syscall_group(syscall_name: &str) -> u64 {
    match syscall_name {
        // 1: Read related
        "pread64" | "preadv" | "preadv2" | "read" | "readv" | "recvfrom" | "recvmmsg"
        | "recvmsg" => 1,

        // 2: Write related
        "pwrite64" | "pwritev" | "pwritev2" | "sendmmsg" | "sendmsg" | "sendto" | "write"
        | "writev" => 2,

        // 3: Poll/select/epoll
        "epoll_create" | "epoll_create1" | "epoll_ctl" | "epoll_ctl_old" | "epoll_pwait"
        | "epoll_pwait2" | "epoll_wait" | "epoll_wait_old" | "poll" | "ppoll" | "ppoll_time64"
        | "pselect6" | "pselect6_time64" | "select" => 3,

        // 4: Locking
        "futex" => 4,

        // 5: Time
        "adjtimex" | "clock_adjtime" | "clock_getres" | "clock_gettime" | "clock_settime"
        | "gettimeofday" | "settimeofday" | "time" => 5,

        // 6: Sleep
        "clock_nanosleep" | "nanosleep" => 6,

        // 7: Socket
        "accept" | "accept4" | "bind" | "connect" | "getpeername" | "getsockname"
        | "getsockopt" | "listen" | "setsockopt" | "shutdown" | "socket" | "socketpair" => 7,

        // 8: Yield
        "sched_yield" => 8,

        // 9: Filesystem lookup: calls that open, close, look up or read a
        // path, a descriptor's position or an inode's attributes, without
        // changing a directory or an inode. Calls that do change one are
        // class 20; durability calls are class 16. aarch64 has only the
        // `*at` forms of the path calls (`openat`, `newfstatat`,
        // `readlinkat`, `faccessat`).
        "open" | "openat" | "openat2" | "close" | "creat" | "lseek" | "readlink"
        | "readlinkat" | "stat" | "fstat" | "lstat" | "newfstatat" | "statx" | "access"
        | "faccessat" | "faccessat2" | "chdir" | "fchdir" | "getcwd" | "getdents"
        | "getdents64" | "readdir" | "getxattr" | "lgetxattr" | "fgetxattr" | "getxattrat"
        | "listxattr" | "llistxattr" | "flistxattr" | "listxattrat" | "file_getattr" => 9,

        // 10: Memory management
        "mmap" | "munmap" | "mprotect" | "mremap" | "madvise" | "mincore" | "mlock" | "munlock"
        | "mlockall" | "munlockall" | "brk" | "sbrk" => 10,

        // 11: Process control (exec is class 18, task creation class 19)
        "exit" | "exit_group" | "wait4" | "waitid" | "waitpid" | "kill" | "tkill" | "tgkill"
        | "ptrace" | "prctl" | "setpgid" | "getpgid" | "setpriority" | "getpriority"
        | "sched_setaffinity" | "sched_getaffinity" | "sched_setscheduler"
        | "sched_getscheduler" | "sched_setparam" | "sched_getparam" => 11,

        // 12: Resource query
        "getrusage" | "getrlimit" | "setrlimit" | "prlimit64" | "times" | "getpid" | "getppid"
        | "getuid" | "geteuid" | "getgid" | "getegid" | "gettid" | "uname" | "sysinfo"
        | "getcpu" => 12,

        // 13: IPC (Inter-Process Communication)
        "pipe" | "pipe2" | "msgget" | "msgsnd" | "msgrcv" | "msgctl" | "semget" | "semop"
        | "semctl" | "shmget" | "shmat" | "shmdt" | "shmctl" | "mq_open" | "mq_close"
        | "mq_unlink" | "mq_send" | "mq_receive" | "mq_getsetattr" | "mq_notify"
        | "mq_timedreceive" | "mq_timedsend" => 13,

        // 14: Timers and alarms
        "alarm" | "getitimer" | "setitimer" | "timer_create" | "timer_delete"
        | "timer_getoverrun" | "timer_gettime" | "timer_settime" | "timerfd_create"
        | "timerfd_gettime" | "timerfd_settime" => 14,

        // 15: Event notification
        "eventfd" | "eventfd2" | "signalfd" | "signalfd4" | "inotify_init" | "inotify_init1"
        | "inotify_add_watch" | "inotify_rm_watch" | "fanotify_init" | "fanotify_mark"
        | "io_setup" | "io_destroy" | "io_submit" | "io_cancel" | "io_getevents"
        | "io_uring_setup" | "io_uring_enter" | "io_uring_register" => 15,

        // 16: Durability: calls that block until data reaches the
        // device. Split from filesystem (9) and memory (10) so their
        // latency, which is a device round trip, is not diluted by
        // metadata calls that complete from cache.
        "fsync" | "fdatasync" | "sync" | "syncfs" | "msync" => 16,

        // 17: Transfer: calls that move or duplicate data without a read
        // into a user buffer and a write out of it. sendfile copies
        // between two descriptors inside the kernel; copy_file_range does
        // the same between two files, and the filesystem may share extents
        // or copy on the server instead; splice moves data between a pipe
        // and another descriptor; tee duplicates a pipe's contents into a
        // second pipe without consuming them; vmsplice maps user memory
        // into a pipe, or fills user memory from one. `sendfile64` is a
        // 32-bit ABI call, in neither the x86_64 nor the aarch64 table.
        "sendfile" | "sendfile64" | "splice" | "vmsplice" | "tee" | "copy_file_range" => 17,

        // 18: Exec: replace the calling process's program. Split from
        // process control (11) so that a rate of exec attempts can be read.
        "execve" | "execveat" => 18,

        // 19: Task creation: every call that creates a process or a thread.
        // Split from process control (11) for the same reason. aarch64 has
        // only `clone` and `clone3`; its C library makes `fork` and `vfork`
        // from them.
        "clone" | "clone3" | "fork" | "vfork" => 19,

        // 20: Metadata: calls that change a directory or an inode, which
        // take the directory's or the inode's lock and, on a journaling
        // filesystem, a transaction. Split from filesystem (9) so that a
        // move in their latency is not hidden among, or mistaken for, path
        // lookups that complete from the dentry cache. aarch64 has only the
        // `*at` forms of the path calls (`unlinkat`, `mkdirat`, `linkat`,
        // `symlinkat`, `mknodat`, `renameat`, `renameat2`, `fchmodat`,
        // `fchownat`, `utimensat`).
        "unlink" | "unlinkat" | "rename" | "renameat" | "renameat2" | "link" | "linkat"
        | "symlink" | "symlinkat" | "mkdir" | "mkdirat" | "rmdir" | "mknod" | "mknodat"
        | "truncate" | "ftruncate" | "chmod" | "fchmod" | "fchmodat" | "fchmodat2" | "chown"
        | "fchown" | "lchown" | "fchownat" | "utime" | "utimes" | "utimensat" | "futimesat"
        | "setxattr" | "lsetxattr" | "fsetxattr" | "setxattrat" | "removexattr"
        | "lremovexattr" | "fremovexattr" | "removexattrat" | "file_setattr" => 20,

        // no group defined for these syscalls
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TRANSFER: &[&str] = &[
        "sendfile",
        "sendfile64",
        "splice",
        "vmsplice",
        "tee",
        "copy_file_range",
    ];

    const EXEC: &[&str] = &["execve", "execveat"];

    const CLONE: &[&str] = &["clone", "clone3", "fork", "vfork"];

    /// Class 11, process control: what stays after exec and task creation
    /// moved to classes of their own. `waitpid` is in neither the x86_64 nor
    /// the aarch64 table.
    const PROCESS: &[&str] = &[
        "exit",
        "exit_group",
        "wait4",
        "waitid",
        "waitpid",
        "kill",
        "tkill",
        "tgkill",
        "ptrace",
        "prctl",
        "setpgid",
        "getpgid",
        "setpriority",
        "getpriority",
        "sched_setaffinity",
        "sched_getaffinity",
        "sched_setscheduler",
        "sched_getscheduler",
        "sched_setparam",
        "sched_getparam",
    ];

    /// Class 9, filesystem lookup. `readdir` is in neither the x86_64 nor
    /// the aarch64 table.
    const FILESYSTEM: &[&str] = &[
        "open",
        "openat",
        "openat2",
        "close",
        "creat",
        "lseek",
        "readlink",
        "readlinkat",
        "stat",
        "fstat",
        "lstat",
        "newfstatat",
        "statx",
        "access",
        "faccessat",
        "faccessat2",
        "chdir",
        "fchdir",
        "getcwd",
        "getdents",
        "getdents64",
        "readdir",
        "getxattr",
        "lgetxattr",
        "fgetxattr",
        "getxattrat",
        "listxattr",
        "llistxattr",
        "flistxattr",
        "listxattrat",
        "file_getattr",
    ];

    /// The filesystem calls that aarch64 lacks: it has only the `*at` forms
    /// of the path calls, and no `getdents`.
    const FILESYSTEM_NOT_AARCH64: &[&str] = &[
        "open", "creat", "readlink", "stat", "lstat", "access", "getdents",
    ];

    /// Class 20, metadata: the calls that change a directory or an inode.
    const METADATA: &[&str] = &[
        "unlink",
        "unlinkat",
        "rename",
        "renameat",
        "renameat2",
        "link",
        "linkat",
        "symlink",
        "symlinkat",
        "mkdir",
        "mkdirat",
        "rmdir",
        "mknod",
        "mknodat",
        "truncate",
        "ftruncate",
        "chmod",
        "fchmod",
        "fchmodat",
        "fchmodat2",
        "chown",
        "fchown",
        "lchown",
        "fchownat",
        "utime",
        "utimes",
        "utimensat",
        "futimesat",
        "setxattr",
        "lsetxattr",
        "fsetxattr",
        "setxattrat",
        "removexattr",
        "lremovexattr",
        "fremovexattr",
        "removexattrat",
        "file_setattr",
    ];

    /// The metadata calls that aarch64 lacks: it has only the `*at` forms of
    /// the path calls.
    const METADATA_NOT_AARCH64: &[&str] = &[
        "unlink",
        "rename",
        "link",
        "symlink",
        "mkdir",
        "rmdir",
        "mknod",
        "chmod",
        "chown",
        "lchown",
        "utime",
        "utimes",
        "futimesat",
    ];

    fn without<'a>(class: &[&'a str], drop: &[&str]) -> Vec<&'a str> {
        class
            .iter()
            .copied()
            .filter(|n| !drop.contains(n))
            .collect()
    }

    /// Every syscall of `class` that an architecture has maps to `group`, and
    /// nothing else does; the ones found are `expect`.
    fn check_class(
        arch: &str,
        name: fn(i64) -> Option<&'static str>,
        class: &[&str],
        group: u64,
        expect: &[&str],
    ) {
        let lut = lut_from(name);
        let mut found: Vec<&str> = Vec::new();
        for (id, g) in lut.iter().enumerate() {
            let Some(n) = name(id as i64) else { continue };
            if class.contains(&n) {
                assert_eq!(*g, group, "{arch}: {n} (id {id}) is not in group {group}");
                found.push(n);
            } else {
                assert_ne!(*g, group, "{arch}: {n} (id {id}) is in group {group}");
            }
        }
        found.sort_unstable();
        let mut expect = expect.to_vec();
        expect.sort_unstable();
        assert_eq!(found, expect, "{arch}: group {group} syscalls in the table");
    }

    /// Every syscall of `class` that the native table has maps to `group`.
    fn check_native(class: &[&str], group: u64) {
        let lut = syscall_lut();
        for n in class {
            for (id, g) in lut.iter().enumerate() {
                if syscall_numbers::native::sys_call_name(id as i64) == Some(n) {
                    assert_eq!(*g, group, "{n} (id {id}) is not in group {group}");
                }
            }
        }
    }

    #[test]
    fn transfer_group_x86_64() {
        check_class(
            "x86_64",
            syscall_numbers::x86_64::sys_call_name,
            TRANSFER,
            17,
            &["sendfile", "splice", "vmsplice", "tee", "copy_file_range"],
        );
    }

    #[test]
    fn transfer_group_aarch64() {
        check_class(
            "aarch64",
            syscall_numbers::aarch64::sys_call_name,
            TRANSFER,
            17,
            &["sendfile", "splice", "vmsplice", "tee", "copy_file_range"],
        );
    }

    #[test]
    fn exec_group_x86_64() {
        check_class(
            "x86_64",
            syscall_numbers::x86_64::sys_call_name,
            EXEC,
            18,
            EXEC,
        );
    }

    #[test]
    fn exec_group_aarch64() {
        check_class(
            "aarch64",
            syscall_numbers::aarch64::sys_call_name,
            EXEC,
            18,
            EXEC,
        );
    }

    #[test]
    fn clone_group_x86_64() {
        check_class(
            "x86_64",
            syscall_numbers::x86_64::sys_call_name,
            CLONE,
            19,
            CLONE,
        );
    }

    /// aarch64 has no `fork` or `vfork` syscall.
    #[test]
    fn clone_group_aarch64() {
        check_class(
            "aarch64",
            syscall_numbers::aarch64::sys_call_name,
            CLONE,
            19,
            &["clone", "clone3"],
        );
    }

    /// The process-control calls that did not move are all of class 11 on
    /// both architectures, and nothing else is.
    #[test]
    fn process_group_keeps_the_rest() {
        let expect: Vec<&str> = PROCESS
            .iter()
            .copied()
            .filter(|n| *n != "waitpid")
            .collect();
        check_class(
            "x86_64",
            syscall_numbers::x86_64::sys_call_name,
            PROCESS,
            11,
            &expect,
        );
        check_class(
            "aarch64",
            syscall_numbers::aarch64::sys_call_name,
            PROCESS,
            11,
            &expect,
        );
    }

    #[test]
    fn filesystem_group_x86_64() {
        check_class(
            "x86_64",
            syscall_numbers::x86_64::sys_call_name,
            FILESYSTEM,
            9,
            &without(FILESYSTEM, &["readdir"]),
        );
    }

    #[test]
    fn filesystem_group_aarch64() {
        let mut drop = FILESYSTEM_NOT_AARCH64.to_vec();
        drop.push("readdir");
        check_class(
            "aarch64",
            syscall_numbers::aarch64::sys_call_name,
            FILESYSTEM,
            9,
            &without(FILESYSTEM, &drop),
        );
    }

    #[test]
    fn metadata_group_x86_64() {
        check_class(
            "x86_64",
            syscall_numbers::x86_64::sys_call_name,
            METADATA,
            20,
            METADATA,
        );
    }

    /// aarch64 has 24 of the 37 metadata calls, so `op="metadata"` is not
    /// left nearly empty there by counting only the calls x86_64 names
    /// without `at`.
    #[test]
    fn metadata_group_aarch64() {
        let expect = without(METADATA, METADATA_NOT_AARCH64);
        assert_eq!(expect.len(), 24);
        check_class(
            "aarch64",
            syscall_numbers::aarch64::sys_call_name,
            METADATA,
            20,
            &expect,
        );
    }

    #[test]
    fn groups_native() {
        check_native(TRANSFER, 17);
        check_native(EXEC, 18);
        check_native(CLONE, 19);
        check_native(PROCESS, 11);
        check_native(FILESYSTEM, 9);
        check_native(METADATA, 20);
    }

    /// Every group the table names fits in the BPF program's bank of
    /// `COUNTER_GROUP_WIDTH` (24) counters.
    #[test]
    fn groups_fit_the_counter_bank() {
        let lut = syscall_lut();
        assert!(lut.iter().all(|g| *g < 24));
        assert_eq!(lut.iter().max(), Some(&20));
    }
}
