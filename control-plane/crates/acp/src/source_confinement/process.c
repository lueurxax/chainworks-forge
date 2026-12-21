#include <CommonCrypto/CommonHMAC.h>
#include <errno.h>
#include <fcntl.h>
#include <libproc.h>
#include <mach/mach.h>
#include <stdbool.h>
#include <stdint.h>
#include <string.h>
#include <unistd.h>

/* Called in the single-threaded post-fork child. Bounded buffer, no allocation,
 * no layout assumptions and no soft/hard RLIMIT that may have been lowered. */
int chainworks_source_cloexec(void) {
    struct proc_fdinfo entries[4096];
    const int size = proc_pidinfo(getpid(), PROC_PIDLISTFDS, 0, entries, sizeof(entries));
    if (size <= 0 || (size_t)size >= sizeof(entries) || size % sizeof(*entries) != 0) return EOVERFLOW;
    for (size_t i = 0; i < (size_t)size / sizeof(*entries); ++i) {
        const int fd = entries[i].proc_fd;
        if (fd > 2 && fcntl(fd, F_SETFD, FD_CLOEXEC) < 0) return errno;
    }
    return 0;
}

/* Return a kernel audit token with the PID version, suitable for a race-free
 * signal after the caller has rechecked the kernel lifetime and scope label. */
bool chainworks_source_task_token(int pid, uint32_t words[8]) {
    mach_port_t task = MACH_PORT_NULL;
    if (task_name_for_pid(mach_task_self(), pid, &task) != KERN_SUCCESS) return false;
    audit_token_t token;
    mach_msg_type_number_t count = TASK_AUDIT_TOKEN_COUNT;
    kern_return_t result = task_info(task, TASK_AUDIT_TOKEN, (task_info_t)&token, &count);
    mach_port_deallocate(mach_task_self(), task);
    if (result != KERN_SUCCESS || count != TASK_AUDIT_TOKEN_COUNT || token.val[5] != (uint32_t)pid) return false;
    memcpy(words, token.val, sizeof(token.val));
    return true;
}

void chainworks_source_environment_hmac(const uint8_t key[32], const uint8_t *bytes, size_t length, uint8_t output[32]) {
    CCHmac(kCCHmacAlgSHA256, key, 32, bytes, length, output);
}
