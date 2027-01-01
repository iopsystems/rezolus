// SPDX-License-Identifier: GPL-2.0
// Copyright (c) 2026 The Rezolus Authors

// The error class of a syscall's return value, for the `syscall` sampler's
// `errors` part. Plain C over `long` and `int` with no kernel headers, so the
// unit tests compile this file for the host and check every class and its
// boundaries (`errors_tests` in stats.rs). The caller defines
// `__always_inline`.
//
// The numbers are the generic errno values (include/uapi/asm-generic/errno-base.h
// and errno.h), which x86_64 and arm64 both use, and the kernel-internal
// restart codes (include/linux/errno.h). A BPF program has no errno.h, so
// they are written out here.

#ifndef SYSCALL_ERRORS_H
#define SYSCALL_ERRORS_H

// A syscall failed when it returned -MAX_ERRNO to -1 (IS_ERR_VALUE in
// include/linux/err.h). A larger negative value is a result. A few calls
// return a value in that range on success. `fcntl(F_GETOWN)`, for example,
// returns minus the process group when the owner is a group, so a group id up
// to 4095 is counted as a failure (glibc's `fcntl()` uses F_GETOWN_EX
// instead); an `lseek` on /proc/<pid>/mem to an offset near the top of the
// address space is another.
#define SYSCALL_MAX_ERRNO 4095

// The classes, in the order of the `error` label values in stats.rs
// (`ERROR_CLASSES`) and of the counters in each op's run of a bank of the
// `errors` map.
#define SYSCALL_ERROR_OTHER 0
#define SYSCALL_ERROR_WOULD_BLOCK 1
#define SYSCALL_ERROR_INTERRUPTED 2
#define SYSCALL_ERROR_RESOURCE 3
#define SYSCALL_ERROR_PERMISSION 4
#define SYSCALL_ERROR_NOT_FOUND 5
#define SYSCALL_ERROR_CONNECTION 6
#define SYSCALL_ERROR_CLASSES 7

// Returned for a value that is not a failure.
#define SYSCALL_NOT_AN_ERROR -1

// The class of `ret`, or SYSCALL_NOT_AN_ERROR.
//
// sys_exit fires before the return to user space handles a pending signal:
// in the generic entry code, syscall_exit_work() runs ahead of
// exit_to_user_mode_loop(), which calls arch_do_signal_or_restart(). So
// sys_exit sees the restart codes (512-514, 516) that the signal code then
// turns into EINTR or a restart of the call; include/linux/errno.h notes that
// tracing at syscall exit observes them. They are counted as interrupted. A
// call that is restarted enters again, with a sys_enter and sys_exit of its
// own. ENOIOCTLCMD (515) is not a restart code and is counted as other.
static __always_inline int syscall_error_class(long ret) {
    if (ret >= 0 || ret < -SYSCALL_MAX_ERRNO) {
        return SYSCALL_NOT_AN_ERROR;
    }

    switch (-ret) {
    case 11: // EAGAIN, and EWOULDBLOCK, which is the same number
        return SYSCALL_ERROR_WOULD_BLOCK;
    case 4:   // EINTR
    case 512: // ERESTARTSYS
    case 513: // ERESTARTNOINTR
    case 514: // ERESTARTNOHAND
    case 516: // ERESTART_RESTARTBLOCK
        return SYSCALL_ERROR_INTERRUPTED;
    case 12:  // ENOMEM
    case 23:  // ENFILE
    case 24:  // EMFILE
    case 28:  // ENOSPC
    case 122: // EDQUOT
        return SYSCALL_ERROR_RESOURCE;
    case 1:  // EPERM
    case 13: // EACCES
        return SYSCALL_ERROR_PERMISSION;
    case 2: // ENOENT
        return SYSCALL_ERROR_NOT_FOUND;
    case 104: // ECONNRESET
    case 110: // ETIMEDOUT
    case 111: // ECONNREFUSED
        return SYSCALL_ERROR_CONNECTION;
    default:
        return SYSCALL_ERROR_OTHER;
    }
}

#endif
