#[cfg(target_os = "macos")]
#[allow(unsafe_code, reason = "macOS process FFI is required for process metadata")]
mod imp {
    /// Read `child_pid`'s working directory from the kernel.
    ///
    /// The kernel fills the buffer only when it is at least as large as its
    /// own `proc_vnodepathinfo`, and answers an error otherwise. The size and
    /// the path's place in the struct therefore come from libc's definition
    /// and not from numbers worked out by hand: an earlier version assumed
    /// 2304 bytes with the path at byte 128, where the struct is 2352 bytes
    /// with the path at 152, so every call failed.
    pub fn macos_proc_cwd(child_pid: u32) -> Option<std::path::PathBuf> {
        use std::mem::MaybeUninit;
        use std::os::raw::c_void;
        use std::os::unix::ffi::OsStringExt as _;

        let size = i32::try_from(std::mem::size_of::<libc::proc_vnodepathinfo>()).ok()?;
        let mut info = MaybeUninit::<libc::proc_vnodepathinfo>::zeroed();

        let ret = unsafe {
            libc::proc_pidinfo(
                i32::try_from(child_pid).ok()?,
                libc::PROC_PIDVNODEPATHINFO,
                0,
                info.as_mut_ptr().cast::<c_void>(),
                size,
            )
        };

        // `proc_pidinfo` returns the number of bytes written; a short write
        // means the struct was not fully populated.
        if ret != size {
            return None;
        }

        let info = unsafe { info.assume_init() };
        // libc spells the kernel's `[c_char; MAXPATHLEN]` as 32 rows of 32.
        let path: Vec<u8> = info
            .pvi_cdir
            .vip_path
            .as_flattened()
            .iter()
            .map(|unit| u8::from_ne_bytes(unit.to_ne_bytes()))
            .take_while(|byte| *byte != 0)
            .collect();
        if path.is_empty() {
            return None;
        }

        Some(std::path::PathBuf::from(std::ffi::OsString::from_vec(path)))
    }

    /// Read `pid`'s process start time as `(seconds, microseconds)`.
    ///
    /// Backs the cross-platform child-identity token in scribe-server's
    /// `child_identity` module: the kernel never rewrites a live process's
    /// start time, so the pair (PID, start time) survives PID reuse.
    pub fn macos_proc_start_time(pid: i32) -> Option<(u64, u64)> {
        let info = bsd_info(pid)?;
        Some((info.pbi_start_tvsec, info.pbi_start_tvusec))
    }

    /// Read the pid of `pid`'s parent process.
    pub fn macos_proc_parent(pid: i32) -> Option<u32> {
        Some(bsd_info(pid)?.pbi_ppid)
    }

    fn bsd_info(pid: i32) -> Option<libc::proc_bsdinfo> {
        use std::mem::MaybeUninit;
        use std::os::raw::c_void;

        let size = i32::try_from(std::mem::size_of::<libc::proc_bsdinfo>()).ok()?;
        let mut info = MaybeUninit::<libc::proc_bsdinfo>::zeroed();

        let ret = unsafe {
            libc::proc_pidinfo(
                pid,
                libc::PROC_PIDTBSDINFO,
                0,
                info.as_mut_ptr().cast::<c_void>(),
                size,
            )
        };

        // `proc_pidinfo` returns the number of bytes written; a short write
        // means the struct was not fully populated.
        if ret != size {
            return None;
        }

        Some(unsafe { info.assume_init() })
    }

    pub fn macos_proc_exe_path(pid: i32) -> Option<std::path::PathBuf> {
        use std::ffi::CStr;

        let mut buf = vec![0u8; usize::try_from(libc::PROC_PIDPATHINFO_MAXSIZE).ok()?];

        let ret = unsafe {
            libc::proc_pidpath(
                pid,
                buf.as_mut_ptr().cast::<libc::c_void>(),
                u32::try_from(buf.len()).ok()?,
            )
        };
        if ret <= 0 {
            return None;
        }

        let path = CStr::from_bytes_until_nul(&buf).ok()?.to_str().ok()?;
        if path.is_empty() {
            return None;
        }
        Some(std::path::PathBuf::from(path))
    }

    pub fn macos_proc_args(pid: i32) -> Option<Vec<Vec<u8>>> {
        const MAX_PROCARGS2_BYTES: usize = 1024 * 1024;

        let mut mib: [libc::c_int; 3] = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
        let mib_len = libc::c_uint::try_from(mib.len()).ok()?;
        let mut len: libc::size_t = 0;

        let size_result = unsafe {
            libc::sysctl(
                mib.as_mut_ptr(),
                mib_len,
                std::ptr::null_mut(),
                std::ptr::from_mut(&mut len),
                std::ptr::null_mut(),
                0,
            )
        };
        if size_result == -1 || len == 0 || len > MAX_PROCARGS2_BYTES {
            return None;
        }

        let mut buf = vec![0u8; len];
        let mut actual_len = len;
        let args_result = unsafe {
            libc::sysctl(
                mib.as_mut_ptr(),
                mib_len,
                buf.as_mut_ptr().cast::<libc::c_void>(),
                std::ptr::from_mut(&mut actual_len),
                std::ptr::null_mut(),
                0,
            )
        };
        if args_result == -1 {
            return None;
        }

        let actual_len = actual_len.min(buf.len());
        buf.truncate(actual_len);
        parse_procargs2_argv(&buf)
    }

    fn parse_procargs2_argv(buf: &[u8]) -> Option<Vec<Vec<u8>>> {
        let argc_size = std::mem::size_of::<libc::c_int>();
        if argc_size != 4 {
            return None;
        }

        // `get` rather than an index: a short buffer is a "cannot parse"
        // answer, not a panic, and it subsumes the old length check.
        let argc = i32::from_ne_bytes(buf.get(..argc_size)?.try_into().ok()?);
        if argc < 0 {
            return None;
        }

        // Skip the executable path and the NUL padding that follows it.
        let mut data = buf.get(argc_size..)?;
        let exe_end = data.iter().position(|byte| *byte == 0)?;
        data = skip_leading_nuls(data.get(exe_end + 1..)?);

        let mut parsed = Vec::new();
        for _ in 0..argc {
            if data.is_empty() {
                break;
            }
            let arg_end = data.iter().position(|byte| *byte == 0).unwrap_or(data.len());
            let arg = data.get(..arg_end)?;
            if !arg.is_empty() {
                parsed.push(arg.to_vec());
            }
            // Past the final argument there is no separator to step over, so an
            // out-of-range tail is the empty slice rather than a failure.
            data = skip_leading_nuls(data.get(arg_end + 1..).unwrap_or(&[]));
        }

        Some(parsed)
    }

    /// Advances past the NUL padding `KERN_PROCARGS2` writes between entries.
    fn skip_leading_nuls(mut data: &[u8]) -> &[u8] {
        while data.first() == Some(&0) {
            data = data.get(1..).unwrap_or(&[]);
        }
        data
    }
}

#[cfg(target_os = "macos")]
pub use imp::{
    macos_proc_args, macos_proc_cwd, macos_proc_exe_path, macos_proc_parent, macos_proc_start_time,
};

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::macos_proc_cwd;

    /// The probe must answer for a live process. Asked about this one, it
    /// names the directory the test runs in.
    #[test]
    fn the_working_directory_of_a_live_process_is_read() {
        let expected = std::env::current_dir().unwrap().canonicalize().unwrap();
        let probed = macos_proc_cwd(std::process::id()).expect("the kernel answered");
        assert_eq!(probed.canonicalize().unwrap(), expected);
    }

    #[test]
    fn a_process_that_does_not_exist_has_no_working_directory() {
        assert_eq!(macos_proc_cwd(u32::try_from(i32::MAX).unwrap()), None);
    }
}
