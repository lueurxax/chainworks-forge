/* Synthetic process-tree control only. No live daemon or user paths. */
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

static int join(pid_t child) {
    int status;
    return child < 0 || waitpid(child, &status, 0) != child ||
           !WIFEXITED(status) || WEXITSTATUS(status) != 0;
}

static int read_five(const char *path) {
    char value[6] = {0};
    int fd = open(path, O_RDONLY);
    return fd < 0 || read(fd, value, 5) != 5 || close(fd) || strcmp(value, "hello");
}

static int cycle(const char *dir) {
    if (chdir(dir)) return 3;
    struct stat value;
    if (stat("legacy/missing.md", &value) != -1 || errno != ENOENT) return 4;
    if (read_five("legacy/idea.md")) return 5;
    pid_t writer = fork();
    if (writer < 0) return 6;
    if (writer == 0) {
        if (stat("legacy/absent-child", &value) != -1 || errno != ENOENT) return 7;
        int fd = open("writer/payload.tmp", O_WRONLY | O_CREAT | O_EXCL, 0600);
        if (fd < 0 || write(fd, "hello", 5) != 5 || close(fd)) return 8;
        if (rename("writer/payload.tmp", "writer/renamed")) return 9;
        if (read_five("writer/renamed")) return 10;
        return 0;
    }
    if (join(writer)) return 11;
    if (read_five("writer/renamed") || unlink("writer/renamed")) return 12;
    if (printf("%s %d %d %d\n", dir, getppid(), getpid(), writer) < 0) return 13;
    return 0;
}

int main(int argc, char **argv) {
    if (argc == 2) return cycle(argv[1]);
    const char *phases[] = {"first", "restart"};
    for (int i = 0; i < 2; i++) {
        pid_t service = fork();
        if (service == 0) {
            execl("./control", "control", phases[i], (char *)NULL);
            _exit(14);
        }
        if (join(service)) return 15;
    }
    return 0;
}
