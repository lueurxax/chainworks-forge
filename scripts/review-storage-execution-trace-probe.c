/* Standalone denial controls. The probe exports the forbidden ABI entry
 * points to exercise an independent observer. It never loads an engine,
 * interprets SQL, creates a database or reports a successful connection. */
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <signal.h>
#include <spawn.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

extern char **environ;

static void check(int ok) {
    if (!ok) _exit(70);
}

static void event(const char *kind) {
    check(dprintf(STDERR_FILENO, "%d %s\n", getpid(), kind) > 0);
}

typedef struct sqlite3 sqlite3;
#define PROBE __attribute__((noinline, used, visibility("default")))
PROBE int sqlite3_open_v2(const char *name, sqlite3 **out, int flags, const char *vfs) {
    (void)flags;
    *out = NULL;
    if (vfs) return 1;
    if (!strcmp(name, "absent"))
        check(open(name, O_RDONLY) == -1 && errno == ENOENT);
    return 14;
}

PROBE int sqlite3_open(const char *name, sqlite3 **out) {
    *out = NULL;
    check(!strcmp(name, ":memory:"));
    return 14;
}

PROBE int sqlite3_exec(sqlite3 *db, const char *sql,
        int (*cb)(void *, int, char **, char **), void *ctx, char **error) {
    (void)db; (void)cb; (void)ctx; (void)error;
    check(!pthread_main_np() && sql && *sql);
    return 21;
}

static void *background(void *unused) {
    (void)unused;
    check(sqlite3_exec(NULL, "CREATE TABLE t(n INTEGER)", NULL, NULL, NULL) == 21);
    event("background_denied");
    check(sqlite3_exec(NULL, "INSERT INTO t VALUES (17)", NULL, NULL, NULL) == 21);
    event("background_denied");
    /* A separate, non-database sentinel checks OS writes through SIGKILL. */
    int fd = open("payload", O_CREAT | O_EXCL | O_WRONLY, 0600);
    check(fd >= 0 && write(fd, "probe", 5) == 5 && fsync(fd) == 0 && close(fd) == 0);
    int reader = open("payload", O_RDONLY);
    check(reader >= 0 && close(reader) == 0);
    event("file_synced");
    check(kill(getpid(), SIGKILL) == 0);
    /* Darwin may return before the fatal signal has been delivered. */
    for (;;) pause();
}

static void worker(void) {
    check(open("missing", O_RDONLY) == -1 && errno == ENOENT);
    event("missing_path");
    sqlite3 *db = NULL;
    check(sqlite3_open_v2("absent", &db, 1, NULL) == 14 && !db);
    event("failed_connection");
    check(sqlite3_open_v2(":memory:", &db, 2, "no-such-vfs") == 1 && !db);
    event("failed_before_vfs");
    check(sqlite3_open(":memory:", &db) == 14 && !db);
    event("memory_denied");
    pthread_t thread;
    check(pthread_create(&thread, NULL, background, NULL) == 0);
    pthread_join(thread, NULL);
    _exit(72);
}

int main(int argc, char **argv) {
    alarm(8);
    if (argc == 2 && !strcmp(argv[1], "worker")) worker();
    check(argc == 1);
    event("started");
    pid_t pid;
    char *args[] = {argv[0], "worker", NULL};
    check(posix_spawn(&pid, argv[0], NULL, NULL, args, environ) == 0);
    int status;
    check(waitpid(pid, &status, 0) == pid && WIFSIGNALED(status) && WTERMSIG(status) == SIGKILL);
    event("child_killed");
    char bytes[5];
    int fd = open("payload", O_RDONLY);
    check(fd >= 0 && read(fd, bytes, 5) == 5 && !memcmp(bytes, "probe", 5) && close(fd) == 0);
    event("reopened");
    return 0;
}
