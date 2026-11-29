#include "pexus_sys.h"

#include <errno.h>
#include <stdio.h>
#include <string.h>
#include <sys/inotify.h>
#include <unistd.h>

int px_file_watch_start(const char *path) {
    if (!path) return -1;
    int fd = inotify_init1(IN_NONBLOCK | IN_CLOEXEC);
    if (fd < 0) return -1;
    int wd = inotify_add_watch(fd, path,
        IN_MODIFY | IN_CREATE | IN_DELETE | IN_MOVED_FROM | IN_MOVED_TO | IN_CLOSE_WRITE);
    if (wd < 0) {
        close(fd);
        return -1;
    }
    return fd;
}

/* 返回写入 out 的字节数；0 表示无事件；-1 表示错误。 */
int px_file_watch_poll(int fd, char *out, size_t out_len) {
    if (fd < 0 || !out || out_len == 0) return -1;
    char buf[4096] __attribute__((aligned(8)));
    ssize_t n = read(fd, buf, sizeof(buf));
    if (n <= 0) return n < 0 && errno != EAGAIN ? -1 : 0;
    size_t used = 0;
    size_t off = 0;
    while (off + sizeof(struct inotify_event) <= (size_t)n) {
        struct inotify_event *ev = (struct inotify_event *)(buf + off);
        size_t total = sizeof(struct inotify_event) + ev->len;
        if (off + total > (size_t)n) break;
        int written = snprintf(out + used, out_len - used, "%u:%s;", ev->mask,
                               ev->len ? ev->name : "");
        if (written < 0 || (size_t)written >= out_len - used) break;
        used += (size_t)written;
        off += total;
    }
    return (int)used;
}

int px_file_watch_stop(int fd) {
    return fd < 0 ? -1 : close(fd);
}
