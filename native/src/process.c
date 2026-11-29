#include "pexus_sys.h"

#include <errno.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

/* 结构化 exec：argv 由调用方构造，禁止 shell 解析。 */
int px_process_spawn(const char *const argv[], int *pid) {
    if (!argv || !argv[0] || !pid) return -1;
    pid_t child = fork();
    if (child < 0) return -1;
    if (child == 0) {
        execvp(argv[0], (char *const *)argv);
        _exit(127);
    }
    *pid = (int)child;
    return 0;
}

int px_process_wait(int pid, int *exit_code) {
    if (pid <= 0) return -1;
    int status = 0;
    pid_t r;
    do {
        r = waitpid((pid_t)pid, &status, 0);
    } while (r < 0 && errno == EINTR);
    if (r < 0) return -1;
    if (exit_code) {
        *exit_code = WIFEXITED(status) ? WEXITSTATUS(status) : 128 + WTERMSIG(status);
    }
    return 0;
}
