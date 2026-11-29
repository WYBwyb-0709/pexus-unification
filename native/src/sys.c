#include "pexus_sys.h"

#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>
#include <sys/file.h>

const char *px_sys_version(void) {
    return "pexus-sys/0.1.0";
}

int px_append_line(const char *path, const char *line) {
    if (!path || !line) return -1;
    int fd = open(path, O_WRONLY | O_CREAT | O_APPEND, 0600);
    if (fd < 0) return -1;
    if (flock(fd, LOCK_EX) != 0) {
        close(fd);
        return -1;
    }
    size_t len = strlen(line);
    size_t written = 0;
    while (written < len) {
        ssize_t n = write(fd, line + written, len - written);
        if (n <= 0) {
            flock(fd, LOCK_UN);
            close(fd);
            return -1;
        }
        written += (size_t)n;
    }
    if (write(fd, "\n", 1) != 1) {
        flock(fd, LOCK_UN);
        close(fd);
        return -1;
    }
    if (fsync(fd) != 0) {
        flock(fd, LOCK_UN);
        close(fd);
        return -1;
    }
    flock(fd, LOCK_UN);
    close(fd);
    return 0;
}
