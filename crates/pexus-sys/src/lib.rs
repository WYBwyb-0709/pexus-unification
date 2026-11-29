//! # pexus-sys
//!
//! C/C++ 系统层 FFI 封装（§1.3.1 / §9.6）。只承载系统能力，不承载业务逻辑；
//! 不直接解析不可信输入；C++ 异常不得跨越 FFI 边界（本层仅 C ABI）。

use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_int};
use std::path::Path;

use pexus_types::{PexusError, Result};

unsafe extern "C" {
    fn px_sys_version() -> *const c_char;
    fn px_pty_open(argv: *const *const c_char, pid: *mut c_int) -> c_int;
    fn px_pty_close(fd: c_int) -> c_int;
    fn px_process_spawn(argv: *const *const c_char, pid: *mut c_int) -> c_int;
    fn px_process_wait(pid: c_int, exit_code: *mut c_int) -> c_int;
    fn px_file_watch_start(path: *const c_char) -> c_int;
    fn px_file_watch_poll(fd: c_int, out: *mut c_char, out_len: usize) -> c_int;
    fn px_file_watch_stop(fd: c_int) -> c_int;
    fn px_append_line(path: *const c_char, line: *const c_char) -> c_int;
}

pub fn version() -> String {
    unsafe {
        let ptr = px_sys_version();
        if ptr.is_null() {
            return "unknown".into();
        }
        CStr::from_ptr(ptr).to_string_lossy().to_string()
    }
}

fn c_args(args: &[String]) -> Result<Vec<CString>> {
    args.iter()
        .map(|a| CString::new(a.as_str()).map_err(|_| PexusError::Config("参数含 NUL 字节".into())))
        .collect()
}

/// 结构化进程执行：argv 由 Rust 构造，不经过 shell。
pub fn spawn(argv: &[String]) -> Result<i32> {
    if argv.is_empty() {
        return Err(PexusError::Config("argv 不能为空".into()));
    }
    let args = c_args(argv)?;
    let mut ptrs: Vec<*const c_char> = args.iter().map(|s| s.as_ptr()).collect();
    ptrs.push(std::ptr::null()); // execvp 需要 NULL 哨兵
    let mut pid = 0i32;
    let rc = unsafe { px_process_spawn(ptrs.as_ptr(), &mut pid) };
    if rc != 0 {
        return Err(PexusError::Io("进程创建失败".into()));
    }
    Ok(pid)
}

pub fn wait(pid: i32) -> Result<i32> {
    let mut code = 0i32;
    let rc = unsafe { px_process_wait(pid, &mut code) };
    if rc != 0 {
        return Err(PexusError::Io("进程等待失败".into()));
    }
    Ok(code)
}

/// PTY：返回 (master_fd, pid)。
pub fn pty_open(argv: &[String]) -> Result<(i32, i32)> {
    let args = c_args(argv)?;
    let mut ptrs: Vec<*const c_char> = args.iter().map(|s| s.as_ptr()).collect();
    ptrs.push(std::ptr::null()); // execvp 需要 NULL 哨兵
    let mut pid = 0i32;
    let fd = unsafe { px_pty_open(ptrs.as_ptr(), &mut pid) };
    if fd < 0 {
        return Err(PexusError::Io("PTY 创建失败".into()));
    }
    Ok((fd, pid))
}

pub fn pty_close(fd: i32) {
    unsafe {
        px_pty_close(fd);
    }
}

/// 文件监控句柄。
pub struct FileWatch {
    fd: i32,
}

impl FileWatch {
    pub fn start(path: &Path) -> Result<Self> {
        let c = CString::new(path.to_string_lossy().as_bytes())
            .map_err(|_| PexusError::Config("路径含 NUL 字节".into()))?;
        let fd = unsafe { px_file_watch_start(c.as_ptr()) };
        if fd < 0 {
            return Err(PexusError::Io(format!("监控失败: {}", path.display())));
        }
        Ok(Self { fd })
    }

    pub fn poll(&self) -> Result<String> {
        let mut buf = [0i8; 4096];
        let n = unsafe { px_file_watch_poll(self.fd, buf.as_mut_ptr(), buf.len()) };
        if n < 0 {
            return Err(PexusError::Io("监控轮询失败".into()));
        }
        if n == 0 {
            return Ok(String::new());
        }
        let bytes: Vec<u8> = buf[..n as usize].iter().map(|b| *b as u8).collect();
        Ok(String::from_utf8_lossy(&bytes).to_string())
    }
}

impl Drop for FileWatch {
    fn drop(&mut self) {
        unsafe {
            px_file_watch_stop(self.fd);
        }
    }
}

/// 带文件锁与 fsync 的行追加（可由 SQLite 实现替换）。
pub fn append_line(path: &Path, line: &str) -> Result<()> {
    let p = CString::new(path.to_string_lossy().as_bytes())
        .map_err(|_| PexusError::Config("路径含 NUL 字节".into()))?;
    let l = CString::new(line).map_err(|_| PexusError::Config("行含 NUL 字节".into()))?;
    let rc = unsafe { px_append_line(p.as_ptr(), l.as_ptr()) };
    if rc != 0 {
        return Err(PexusError::Io("行追加失败".into()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_is_available() {
        assert!(version().starts_with("pexus-sys"));
    }

    #[test]
    fn structured_process_exec() {
        let pid = spawn(&["/bin/sh".into(), "-c".into(), "exit 7".into()]).unwrap();
        assert_eq!(wait(pid).unwrap(), 7);
    }

    #[test]
    fn append_line_with_fsync() {
        let path = std::env::temp_dir().join(format!("px-sys-{}", pexus_types::new_id()));
        append_line(&path, "hello").unwrap();
        append_line(&path, "world").unwrap();
        let content = std::fs::read_to_string(&path).unwrap();
        assert_eq!(content, "hello\nworld\n");
        let _ = std::fs::remove_file(path);
    }
}
