#ifndef PEXUS_SYS_H
#define PEXUS_SYS_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/* 版本字符串（静态，调用方不得释放）。 */
const char *px_sys_version(void);

/* PTY：返回主 fd，pid 通过参数回传；失败返回 -1。 */
int px_pty_open(const char *const argv[], int *pid);
int px_pty_close(int fd);

/* 进程：结构化 exec（无 shell 解析、无别名、无 hooks）。 */
int px_process_spawn(const char *const argv[], int *pid);
int px_process_wait(int pid, int *exit_code);

/* 文件监控：inotify 封装。 */
int px_file_watch_start(const char *path);
int px_file_watch_poll(int wd, char *out, size_t out_len);
int px_file_watch_stop(int wd);

/* 账本行追加（带文件锁与 fsync）；生产可替换为 SQLite。 */
int px_append_line(const char *path, const char *line);

#ifdef __cplusplus
}
#endif

#endif /* PEXUS_SYS_H */
