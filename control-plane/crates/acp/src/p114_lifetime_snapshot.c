#include <stdbool.h>
#include <stdint.h>
#include <stdlib.h>
#include <sys/proc.h>
#include <sys/sysctl.h>
#include <sys/user.h>
#include <unistd.h>

struct p114_process_snapshot {
    int32_t pid;
    int32_t reserved;
    uint64_t seconds;
    uint64_t micros;
};

// Use the SDK's kinfo_proc definition instead of depending on layout offsets
// or falling back to an identity-free PID list when libproc is restricted.
bool chainworks_p114_process_snapshot(
    uint32_t uid,
    struct p114_process_snapshot *out,
    size_t capacity,
    size_t *written
) {
    // A descendant can change its credentials without dropping its inherited
    // Seatbelt profile. Include every process identity in the race bracket.
    int query[] = {CTL_KERN, KERN_PROC, KERN_PROC_ALL};
    size_t bytes = 0;
    if (getuid() != uid || capacity <= 32 ||
        sysctl(query, 3, NULL, &bytes, NULL, 0) != 0 ||
        bytes == 0 || bytes > (capacity - 32) * sizeof(struct kinfo_proc)) {
        return false;
    }
    bytes += 32 * sizeof(struct kinfo_proc);
    struct kinfo_proc *entries = malloc(bytes);
    if (entries == NULL) {
        return false;
    }
    if (sysctl(query, 3, entries, &bytes, NULL, 0) != 0 ||
        bytes % sizeof(struct kinfo_proc) != 0) {
        free(entries);
        return false;
    }

    size_t live = 0;
    for (size_t i = 0; i < bytes / sizeof(struct kinfo_proc); ++i) {
        const struct extern_proc *process = &entries[i].kp_proc;
        if (process->p_pid == 0 || process->p_pid == 1 || process->p_stat == SZOMB) {
            continue;
        }
        if (live == capacity || process->p_pid <= 0 ||
            process->p_starttime.tv_sec <= 0 ||
            process->p_starttime.tv_usec < 0 ||
            process->p_starttime.tv_usec >= 1000000) {
            free(entries);
            return false;
        }
        out[live++] = (struct p114_process_snapshot) {
            .pid = process->p_pid,
            .seconds = process->p_starttime.tv_sec,
            .micros = process->p_starttime.tv_usec,
        };
    }
    free(entries);
    *written = live;
    return true;
}
