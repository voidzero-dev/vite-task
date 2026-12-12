// Runs under the test launcher's `--test-interceptor`, which makes `getegid`
// return SENTINEL and replays access checks. Checks that the SIGSYS runtime
// keeps working as the target uses signals, threads, and child processes,
// and prints "sigsys-ok" when every check passes.
#define _GNU_SOURCE
#include <errno.h>
#include <pthread.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

#ifndef SYS_clone3
#define SYS_clone3 435
#endif

#define SENTINEL 0x5eed

static void check(int ok, const char *what) {
  if (!ok) {
    fprintf(stderr, "check failed: %s (errno %d)\n", what, errno);
    exit(1);
  }
}

static long trapped(void) { return syscall(SYS_getegid); }

static volatile sig_atomic_t sigsys_handled;
static void on_sigsys(int signal) {
  (void)signal;
  sigsys_handled = 1;
}

static volatile sig_atomic_t trapped_in_handler;
static void on_usr1(int signal) {
  (void)signal;
  trapped_in_handler = trapped() == SENTINEL;
}

static void *trap_repeatedly(void *arg) {
  (void)arg;
  for (int i = 0; i < 1000; i++) {
    if (trapped() != SENTINEL) {
      return (void *)1;
    }
  }
  return NULL;
}

static int child_status(pid_t pid) {
  int status;
  check(waitpid(pid, &status, 0) == pid, "waitpid");
  return WIFEXITED(status) ? WEXITSTATUS(status) : 128 + WTERMSIG(status);
}

int main(void) {
  check(trapped() == SENTINEL, "the interceptor's result is returned");
  check(access("/", F_OK) == 0, "a replayed syscall succeeds");
  check(access("/nonexistent/fspy", F_OK) == -1 && errno == ENOENT,
        "a replayed syscall fails with its errno");

  char exe[4096];
  ssize_t len = readlink("/proc/self/exe", exe, sizeof exe - 1);
  check(len > 0, "readlink /proc/self/exe");
  exe[len] = 0;
  check(strcmp(exe, getenv("FIXTURE_IMAGE")) == 0,
        "/proc/self/exe names the target");

  struct sigaction action = {0}, old;
  action.sa_handler = on_sigsys;
  check(sigaction(SIGSYS, &action, NULL) == 0, "set the SIGSYS handler");
  check(sigaction(SIGSYS, NULL, &old) == 0 && old.sa_handler == on_sigsys,
        "the SIGSYS disposition reads back");
  check(trapped() == SENTINEL && !sigsys_handled,
        "traps still reach the interceptor");

  sigset_t all, current;
  sigfillset(&all);
  check(sigprocmask(SIG_BLOCK, &all, NULL) == 0, "block all signals");
  check(trapped() == SENTINEL, "traps work with all signals blocked");
  check(sigprocmask(SIG_SETMASK, NULL, &current) == 0 &&
            sigismember(&current, SIGUSR1),
        "other signals stay blocked");
  sigemptyset(&all);
  check(sigprocmask(SIG_SETMASK, &all, NULL) == 0, "unblock all signals");

  signal(SIGUSR1, on_usr1);
  raise(SIGUSR1);
  check(trapped_in_handler, "traps work in another signal's handler");

  struct sigaction blocking = {0};
  blocking.sa_handler = on_usr1;
  sigfillset(&blocking.sa_mask);
  check(sigaction(SIGUSR2, &blocking, NULL) == 0,
        "set a handler that blocks every signal");
  trapped_in_handler = 0;
  raise(SIGUSR2);
  check(trapped_in_handler, "traps work in a handler that blocks every signal");

  pthread_t threads[8];
  for (int i = 0; i < 8; i++) {
    check(pthread_create(&threads[i], NULL, trap_repeatedly, NULL) == 0,
          "pthread_create");
  }
  for (int i = 0; i < 8; i++) {
    void *result;
    check(pthread_join(threads[i], &result) == 0 && result == NULL,
          "traps work in concurrent threads");
  }

  check(syscall(SYS_clone3, NULL, 0) == -1 && errno == ENOSYS,
        "clone3 fails with ENOSYS");

  pid_t pid = fork();
  if (pid == 0) {
    _exit(trapped() == SENTINEL ? 0 : 1);
  }
  check(pid > 0 && child_status(pid) == 0, "traps work in a forked child");

  pid = vfork();
  if (pid == 0) {
    _exit(trapped() == SENTINEL ? 0 : 1);
  }
  check(pid > 0 && child_status(pid) == 0, "traps work in a vfork child");

  puts("sigsys-ok");
  return 0;
}
