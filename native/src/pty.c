#include "pexus_sys.h"

#include <errno.h>
#include <fcntl.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <termios.h>
#include <unistd.h>

/* POSIX PTY：posix_openpt → grantpt → unlockpt → ptsname → fork + execvp。
   不解析不可信输入；argv 由 Rust 控制面结构化构造。 */
int px_pty_open(const char *const argv[], int *pid) {
    if (!argv || !argv[0] || !pid) return -1;

    int master = posix_openpt(O_RDWR | O_NOCTTY | O_CLOEXEC);
    if (master < 0) return -1;
    if (grantpt(master) != 0 || unlockpt(master) != 0) {
        close(master);
        return -1;
    }
    const char *slave_name = ptsname(master);
    if (!slave_name) {
        close(master);
        return -1;
    }
    int slave = open(slave_name, O_RDWR | O_NOCTTY);
    if (slave < 0) {
        close(master);
        return -1;
    }

    pid_t child = fork();
    if (child < 0) {
        close(slave);
        close(master);
        return -1;
    }
    if (child == 0) {
        close(master);
        if (setsid() < 0) _exit(127);
        ioctl(slave, TIOCSCTTY, 0);
        dup2(slave, STDIN_FILENO);
        dup2(slave, STDOUT_FILENO);
        dup2(slave, STDERR_FILENO);
        if (slave > STDERR_FILENO) close(slave);
        execvp(argv[0], (char *const *)argv);
        _exit(127);
    }
    close(slave);
    *pid = (int)child;
    return master;
}

int px_pty_close(int fd) {
    if (fd < 0) return -1;
    return close(fd);
}
