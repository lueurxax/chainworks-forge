/* Start one observed program behind a sequence barrier.
 *
 * estrace numbers events before it has muted every unrelated process, so its
 * first milliseconds can skip sequence numbers that never belonged to this
 * tree. Exercise every process operation the observer must follow, publish one
 * barrier lookup, and only then create the observed process. The auditor
 * requires unbroken numbering from the barrier to the end of the stream.
 * The observed process leads its own group, and its identity is left in
 * SETTLE_DIRECTORY/p117-observed-pid, so a driver can stop or crash that exact
 * tree without also ending the observer.
 *
 * usage: p117_trace_launcher SETTLE_DIRECTORY COMMAND [ARGUMENT...]
 */
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <spawn.h>
#include <stdio.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

extern char **environ;
static volatile sig_atomic_t observed;

static void forward(int number) {
  if (observed > 0) kill((pid_t)observed, number);
}

static int settle(const char *directory) {
  char path[1024];
  struct stat info;
  int status;
  for (int turn = 0; turn < 20; turn++) {
    pid_t child = fork();
    if (child < 0) return -1;
    if (!child) {
      snprintf(path, sizeof path, "%s/p117-settle-%d", directory, turn);
      int file = open(path, O_CREAT | O_EXCL | O_WRONLY, 0600);
      _exit(file < 0 || write(file, "x", 1) != 1 || close(file) || unlink(path));
    }
    if (waitpid(child, &status, 0) != child || status) return -1;
    char *const nothing[] = {"/usr/bin/true", NULL};
    if (posix_spawn(&child, nothing[0], NULL, NULL, nothing, environ)) return -1;
    if (waitpid(child, &status, 0) != child || status) return -1;
    usleep(50000);
  }
  snprintf(path, sizeof path, "%s/p117-barrier", directory);
  return stat(path, &info) == -1 && errno == ENOENT ? 0 : -1;
}

static int publish(const char *directory, pid_t child) {
  char draft[1024], path[1024];
  snprintf(draft, sizeof draft, "%s/p117-observed-pid.partial", directory);
  snprintf(path, sizeof path, "%s/p117-observed-pid", directory);
  FILE *file = fopen(draft, "wx");
  if (!file) return -1;
  int failed = fprintf(file, "%d\n", child) < 0;
  return fclose(file) || failed || rename(draft, path) ? -1 : 0;
}

int main(int count, char **arguments) {
  int status;
  if (count < 3 || settle(arguments[1])) return 120;
  struct sigaction action = {.sa_handler = forward};
  sigaction(SIGTERM, &action, NULL);
  sigaction(SIGINT, &action, NULL);
  pid_t child = fork();
  if (child < 0) return 121;
  if (!child) {
    setpgid(0, 0);
    signal(SIGTERM, SIG_DFL);
    signal(SIGINT, SIG_DFL);
    execv(arguments[2], arguments + 2);
    _exit(122);
  }
  setpgid(child, child);
  observed = child;
  if (publish(arguments[1], child)) {
    kill(child, SIGKILL);
    return 124;
  }
  while (waitpid(child, &status, 0) != child)
    if (errno != EINTR) return 123;
  return WIFEXITED(status) ? WEXITSTATUS(status) : 128 + WTERMSIG(status);
}
