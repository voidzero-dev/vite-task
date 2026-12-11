// Runs under the test launcher's `--test-interceptor`, which makes `getegid`
// return SENTINEL, makes `getgid` return the result of a `getppid` that the
// interceptor issues itself, makes `getuid` return the length of a path that
// it reads into PATH_BUFFER bytes, and replays access checks. Checks that the
// SIGSYS runtime keeps working as the target uses signals, threads, child
// processes, and a seccomp filter of its own, and prints "sigsys-ok" when
// every check passes.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <signal.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/prctl.h>
#include <sys/resource.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <ucontext.h>
#include <unistd.h>

#ifndef SYS_clone3
#define SYS_clone3 435
#endif

#define SENTINEL 0x5eed

// What the target's own SIGSYS handler makes a trapped syscall return.
#define OWN_RESULT 4242

// The size of the buffer that the interceptor's `getuid` reads a path into.
#define PATH_BUFFER 16

// Kernel seccomp and cBPF definitions, which musl systems may lack headers
// for.
#if defined(__x86_64__)
#define AUDIT_ARCH_NATIVE 0xc000003eu
#define SET_RESULT(context, value) ((context)->uc_mcontext.gregs[REG_RAX] = (value))
#elif defined(__aarch64__)
#define AUDIT_ARCH_NATIVE 0xc00000b7u
#define SET_RESULT(context, value) ((context)->uc_mcontext.regs[0] = (value))
#endif
#define SECCOMP_SET_MODE_FILTER 1
#define SECCOMP_RET_TRAP 0x00030000u
#define SECCOMP_RET_ERRNO 0x00050000u
#define SECCOMP_RET_ALLOW 0x7fff0000u
#define SYS_SECCOMP 1
struct sock_filter {
  uint16_t code;
  uint8_t jt, jf;
  uint32_t k;
};
struct sock_fprog {
  unsigned short len;
  struct sock_filter *filter;
};
#define LOAD(offset) {0x20, 0, 0, (offset)} // BPF_LD | BPF_W | BPF_ABS
#define JEQ(value, jt, jf) {0x15, (jt), (jf), (value)} // BPF_JMP | BPF_JEQ | BPF_K
#define RET(value) {0x06, 0, 0, (value)} // BPF_RET | BPF_K
#define SECCOMP_DATA_NR 0
#define SECCOMP_DATA_ARCH 4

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

static void install_filter(struct sock_filter *filter, unsigned short len) {
  struct sock_fprog program = {len, filter};
  check(prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) == 0 &&
            syscall(SYS_seccomp, SECCOMP_SET_MODE_FILTER, 0, &program) == 0,
        "install the target's own filter");
}

// The target's own filter, like a browser sandbox's: it traps `getppid`,
// which the launcher lets pass, and `getegid`, which the launcher traps too,
// and fails `faccessat`, which the launcher traps, with EROFS.
static void install_own_filter(void) {
  struct sock_filter filter[] = {
      LOAD(SECCOMP_DATA_ARCH),
      JEQ(AUDIT_ARCH_NATIVE, 1, 0),
      RET(SECCOMP_RET_ALLOW),
      LOAD(SECCOMP_DATA_NR),
      JEQ(SYS_getppid, 0, 1),
      RET(SECCOMP_RET_TRAP | 1),
      JEQ(SYS_getegid, 0, 1),
      RET(SECCOMP_RET_TRAP | 2),
      JEQ(SYS_faccessat, 0, 1),
      RET(SECCOMP_RET_ERRNO | EROFS),
      RET(SECCOMP_RET_ALLOW),
  };
  install_filter(filter, sizeof filter / sizeof filter[0]);
}

static long access_root(void) {
  return syscall(SYS_faccessat, AT_FDCWD, "/", F_OK);
}

static volatile sig_atomic_t kill_handled, mask_in_handler, trap_in_handler;
static void on_own_sigsys(int signal, siginfo_t *info, void *context) {
  (void)signal;
  if (info->si_code != SYS_SECCOMP) {
    kill_handled = 1;
    return;
  }
  int saved_errno = errno;
  sigset_t mask;
  sigprocmask(SIG_SETMASK, NULL, &mask);
  mask_in_handler = sigismember(&mask, SIGUSR1) && !sigismember(&mask, SIGSYS);
  trap_in_handler = access_root() == -1 && errno == EROFS;
  errno = saved_errno;
  SET_RESULT((ucontext_t *)context, OWN_RESULT);
}

static void set_own_handler(int flags) {
  struct sigaction action = {0};
  action.sa_sigaction = on_own_sigsys;
  action.sa_flags = SA_SIGINFO | flags;
  sigaddset(&action.sa_mask, SIGUSR1);
  check(sigaction(SIGSYS, &action, NULL) == 0, "set the target's SIGSYS handler");
}

static void *trap_own_in_thread(void *arg) {
  (void)arg;
  return (void *)(intptr_t)(syscall(SYS_getppid) == OWN_RESULT &&
                            syscall(SYS_getgid) == OWN_RESULT);
}

// Runs in a child, which keeps its filter to itself.
static int with_own_filter(void) {
  // The target's own alternate stack, like a crash reporter's.
  stack_t altstack = {.ss_sp = malloc(65536), .ss_size = 65536};
  check(sigaltstack(&altstack, NULL) == 0, "set the target's alternate stack");
  set_own_handler(SA_NODEFER | SA_ONSTACK);
  kill(getpid(), SIGSYS);
  check(kill_handled, "kill(SIGSYS) reaches the target's handler");

  install_own_filter();
  check(syscall(SYS_getppid) == OWN_RESULT,
        "the target's trap reaches its handler");
  check(mask_in_handler, "the target's handler runs with its mask");
  check(trap_in_handler, "traps work in the target's handler");
  check(trapped() == OWN_RESULT,
        "the target's handler wins a syscall that both filters trap");
  check(access_root() == -1 && errno == EROFS,
        "the target's filter fails a replayed syscall");
  check(syscall(SYS_getgid) == OWN_RESULT,
        "the target's trap of the interceptor's own syscall reaches its handler");
  pthread_t thread;
  void *result;
  check(pthread_create(&thread, NULL, trap_own_in_thread, NULL) == 0 &&
            pthread_join(thread, &result) == 0 && result,
        "the target's traps work in a thread without an alternate stack");
  return 0;
}

// What the target's handler reports for the `getcwd` and `readlinkat` it
// emulates, as a sandbox's broker does, without writing a path.
static volatile long emulated_length;
static void on_emulating_sigsys(int signal, siginfo_t *info, void *context) {
  (void)signal;
  (void)info;
  SET_RESULT((ucontext_t *)context, emulated_length);
}

static long read_path(int cwd) {
  long length = syscall(SYS_getuid, cwd);
  return length == -1 ? -errno : length;
}

// Runs in a child. The interceptor's own `getcwd` and `readlinkat` reach the
// target's handler, which reports lengths the kernel never would.
static int with_emulating_filter(void) {
  struct sigaction action = {0};
  action.sa_sigaction = on_emulating_sigsys;
  action.sa_flags = SA_SIGINFO;
  check(sigaction(SIGSYS, &action, NULL) == 0, "set the target's SIGSYS handler");
  struct sock_filter filter[] = {
      LOAD(SECCOMP_DATA_ARCH),
      JEQ(AUDIT_ARCH_NATIVE, 1, 0),
      RET(SECCOMP_RET_ALLOW),
      LOAD(SECCOMP_DATA_NR),
      JEQ(SYS_getcwd, 1, 0),
      JEQ(SYS_readlinkat, 0, 1),
      RET(SECCOMP_RET_TRAP),
      RET(SECCOMP_RET_ALLOW),
  };
  install_filter(filter, sizeof filter / sizeof filter[0]);
  emulated_length = PATH_BUFFER + 1;
  check(read_path(0) == -ERANGE, "readlinkat rejects a length past its buffer");
  check(read_path(1) == -ERANGE, "getcwd rejects a length past its buffer");
  emulated_length = PATH_BUFFER;
  check(read_path(1) == -EINVAL, "getcwd rejects a path without a NUL");
  return 0;
}

// Runs `body` in a child, without a core dump if it dies, and returns
// its exit code, or 128 plus the signal that killed it.
static int in_child(int (*body)(void)) {
  pid_t pid = fork();
  if (pid == 0) {
    struct rlimit no_core = {0, 0};
    setrlimit(RLIMIT_CORE, &no_core);
    _exit(body());
  }
  check(pid > 0, "fork");
  return child_status(pid);
}

static int trap_unhandled(void) {
  signal(SIGSYS, SIG_DFL);
  install_own_filter();
  syscall(SYS_getppid);
  return 0;
}

static int kill_unhandled(void) {
  signal(SIGSYS, SIG_DFL);
  kill(getpid(), SIGSYS);
  return 0;
}

static int trap_ignored(void) {
  signal(SIGSYS, SIG_IGN);
  kill(getpid(), SIGSYS);
  install_own_filter();
  syscall(SYS_getppid);
  return 0;
}

static int trap_twice_with_resethand(void) {
  set_own_handler(SA_RESETHAND);
  install_own_filter();
  check(syscall(SYS_getppid) == OWN_RESULT, "the first trap reaches the handler");
  syscall(SYS_getppid);
  return 0;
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

  check(in_child(with_own_filter) == 0, "the target's own filter works");
  check(in_child(with_emulating_filter) == 0,
        "emulated paths that don't fit are rejected");
  check(in_child(kill_unhandled) == 128 + SIGSYS,
        "an unhandled kill(SIGSYS) kills the target");
  check(in_child(trap_unhandled) == 128 + SIGSYS,
        "the target's unhandled trap kills it with SIGSYS");
  check(in_child(trap_ignored) == 128 + SIGSYS,
        "an ignored kill(SIGSYS) is dropped and an ignored trap kills");
  check(in_child(trap_twice_with_resethand) == 128 + SIGSYS,
        "SA_RESETHAND resets the target's handler");

  puts("sigsys-ok");
  return 0;
}
