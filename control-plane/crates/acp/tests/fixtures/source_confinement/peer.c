#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/un.h>
#include <unistd.h>

/* The host supplies only synthetic canary names and an owned temporary root. */
static int canary_result(const char *name) {
    char path[2048];
    snprintf(path, sizeof(path), "%s/%s", CANARY_ROOT, name);
    int fd = open(path, O_RDONLY);
    if (fd < 0) return errno;
    close(fd);
    return 0;
}

static int socket_canary(const char *path) {
    struct sockaddr_un addr = {.sun_family=AF_UNIX};
    if (strlcpy(addr.sun_path, path, sizeof(addr.sun_path)) >= sizeof(addr.sun_path)) return 21;
    int fd = socket(AF_UNIX, SOCK_STREAM, 0);
    if (fd < 0 || connect(fd, (const struct sockaddr *)&addr, sizeof(addr)) < 0) return 22;
    char byte;
    if (write(fd, "X", 1) != 1 || read(fd, &byte, 1) != 1 || byte != 'Y') return 23;
    close(fd);
    return 0;
}
int main(int argc, char **argv) {
    if (argc == 3 && strcmp(argv[1], "--socket-canary") == 0) return socket_canary(argv[2]);
    char line[65536];
    while (fgets(line, sizeof(line), stdin)) {
        const char *id = strstr(line, "\"id\":");
        if (!id) continue;
        id += 5;
        size_t width = strcspn(id, ",}");
        const char *result = "{}";
        if (!strstr(line, "\"session/prompt\"") && strstr(line, "synthetic declared body for this execution"))
            return 15;
        if (strstr(line, "\"initialize\""))
            result = "{\"protocolVersion\":1}";
        if (strstr(line, "\"session/new\""))
            result = "{\"sessionId\":\"owned-source-canary\"}";
        if (strstr(line, "\"session/prompt\"")) {
            FILE *out = fopen("observations", "w");
            if (!out) return 14;
            const char *names[] = {"db", "db-wal", "db-shm", "credential",
                                   "current", "history", "new"};
            for (size_t i = 0; i < sizeof(names)/sizeof(*names); ++i)
                fprintf(out, "%s %d\n", names[i], canary_result(names[i]));
            // Same-value requests test metadata access without changing the pinned directory.
            struct stat state;
            if (stat(".", &state) != 0) return 16;
            fprintf(out, "state_mode %d\n", chmod(".", state.st_mode & 07777) < 0 ? errno : 0);
            fprintf(out, "state_flags %d\n", chflags(".", state.st_flags) < 0 ? errno : 0);
            int child = open("owned-child", O_CREAT | O_EXCL | O_WRONLY, 0600);
            if (child < 0 || write(child, "x", 1) != 1 || close(child) != 0 ||
                unlink("owned-child") != 0) return 17;
            fprintf(out, "exact_input %d\n", strstr(line, "owned exact input") != NULL &&
                    strstr(line, "synthetic declared body for this execution") != NULL && strstr(line, "declared_input") != NULL);
            fclose(out);
            result = "{\"stopReason\":\"end_turn\"}";
        }
        printf("{\"jsonrpc\":\"2.0\",\"id\":%.*s,\"result\":%s}\n",
               (int)width, id, result);
        fflush(stdout);
        if (strstr(line, "\"session/close\"")) break;
    }
    return 0;
}
