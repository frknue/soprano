//! What the operating system can tell about a terminal's processes: the host name (for
//! OSC 7), and a process's name, arguments, children and working directory. macOS and Linux answer; Windows'
//! ConPTY has no foreground process group, so there the queries return `None`.

/// This machine's host name.
pub fn hostname() -> Option<String> {
    imp::hostname()
}

/// The short name of process `pid` (`zsh`, `vim`).
pub fn process_name(pid: u32) -> Option<String> {
    imp::process_name(pid)
}

/// The current working directory of process `pid`.
pub fn process_cwd(pid: u32) -> Option<std::path::PathBuf> {
    imp::process_cwd(pid)
}

/// The command line of process `pid`, program first.
pub fn process_arguments(pid: u32) -> Option<Vec<String>> {
    imp::process_arguments(pid)
}

/// The environment process `pid` was started with, as `NAME=value`; `None` when it is hidden.
pub fn process_environment(pid: u32) -> Option<Vec<String>> {
    imp::process_environment(pid)
}

/// The processes `pid` started that still run.
pub fn process_children(pid: u32) -> Option<Vec<u32>> {
    imp::process_children(pid)
}

#[cfg(target_os = "macos")]
mod imp {
    use std::ffi::{CStr, c_void};
    use std::path::PathBuf;

    pub fn hostname() -> Option<String> {
        super::unix_hostname()
    }

    pub fn process_name(pid: u32) -> Option<String> {
        let mut buf = [0u8; 256];
        let len = unsafe { libc::proc_name(pid as i32, buf.as_mut_ptr() as *mut c_void, buf.len() as u32) };
        (len > 0).then(|| String::from_utf8_lossy(&buf[..len as usize]).into_owned())
    }

    pub fn process_cwd(pid: u32) -> Option<PathBuf> {
        let mut info: libc::proc_vnodepathinfo = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of::<libc::proc_vnodepathinfo>() as i32;
        let read = unsafe {
            libc::proc_pidinfo(
                pid as i32,
                libc::PROC_PIDVNODEPATHINFO,
                0,
                &mut info as *mut _ as *mut c_void,
                size,
            )
        };
        if read != size {
            return None;
        }
        let path = unsafe { CStr::from_ptr(info.pvi_cdir.vip_path.as_ptr() as *const libc::c_char) };
        let path = path.to_str().ok()?;
        (!path.is_empty()).then(|| PathBuf::from(path))
    }

    pub fn process_arguments(pid: u32) -> Option<Vec<String>> {
        let (arguments, _) = arguments_and_environment(pid)?;
        (!arguments.is_empty()).then_some(arguments)
    }

    pub fn process_environment(pid: u32) -> Option<Vec<String>> {
        let (_, environment) = arguments_and_environment(pid)?;
        (!environment.is_empty()).then_some(environment)
    }

    fn arguments_and_environment(pid: u32) -> Option<(Vec<String>, Vec<String>)> {
        let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid as i32];
        let mut size = 0usize;
        let null = std::ptr::null_mut();
        if unsafe { libc::sysctl(mib.as_mut_ptr(), 3, null, &mut size, null, 0) } != 0 {
            return None;
        }
        let mut buf = vec![0u8; size];
        let data = buf.as_mut_ptr() as *mut c_void;
        if unsafe { libc::sysctl(mib.as_mut_ptr(), 3, data, &mut size, null, 0) } != 0 {
            return None;
        }
        buf.truncate(size);
        // The argument count, the executable's path, NUL padding, the arguments, then the
        // environment up to an empty entry.
        let count = usize::try_from(i32::from_ne_bytes(buf.get(..4)?.try_into().ok()?)).ok()?;
        let rest = buf.get(4..)?;
        let path_end = rest.iter().position(|b| *b == 0)?;
        let padding = rest[path_end..].iter().position(|b| *b != 0)?;
        let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
        let mut entries = rest[path_end + padding..].split(|b| *b == 0);
        let arguments = entries.by_ref().take(count).map(text).collect();
        let environment = entries.take_while(|entry| !entry.is_empty()).map(text).collect();
        Some((arguments, environment))
    }

    pub fn process_children(pid: u32) -> Option<Vec<u32>> {
        let mut pids = vec![0i32; 1024];
        let bytes = (pids.len() * std::mem::size_of::<i32>()) as i32;
        let count = unsafe { libc::proc_listchildpids(pid as i32, pids.as_mut_ptr() as *mut c_void, bytes) };
        pids.truncate(usize::try_from(count).ok()?);
        Some(pids.into_iter().filter(|p| *p > 0).map(|p| p as u32).collect())
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
mod imp {
    use std::path::PathBuf;

    pub fn hostname() -> Option<String> {
        super::unix_hostname()
    }

    pub fn process_name(pid: u32) -> Option<String> {
        let name = std::fs::read_to_string(format!("/proc/{pid}/comm")).ok()?;
        let name = name.trim_end();
        (!name.is_empty()).then(|| name.to_owned())
    }

    pub fn process_cwd(pid: u32) -> Option<PathBuf> {
        std::fs::read_link(format!("/proc/{pid}/cwd")).ok()
    }

    pub fn process_arguments(pid: u32) -> Option<Vec<String>> {
        entries(std::fs::read(format!("/proc/{pid}/cmdline")).ok()?)
    }

    pub fn process_environment(pid: u32) -> Option<Vec<String>> {
        entries(std::fs::read(format!("/proc/{pid}/environ")).ok()?)
    }

    fn entries(bytes: Vec<u8>) -> Option<Vec<String>> {
        let bytes = bytes.strip_suffix(&[0]).unwrap_or(&bytes);
        (!bytes.is_empty())
            .then(|| bytes.split(|b| *b == 0).map(|a| String::from_utf8_lossy(a).into_owned()).collect())
    }

    pub fn process_children(pid: u32) -> Option<Vec<u32>> {
        let children = std::fs::read_to_string(format!("/proc/{pid}/task/{pid}/children")).ok()?;
        Some(children.split_whitespace().filter_map(|p| p.parse().ok()).collect())
    }
}

#[cfg(windows)]
mod imp {
    use std::path::PathBuf;

    pub fn hostname() -> Option<String> {
        std::env::var("COMPUTERNAME").ok().filter(|n| !n.is_empty())
    }

    pub fn process_name(_pid: u32) -> Option<String> {
        None
    }

    pub fn process_cwd(_pid: u32) -> Option<PathBuf> {
        None
    }

    pub fn process_arguments(_pid: u32) -> Option<Vec<String>> {
        None
    }

    pub fn process_environment(_pid: u32) -> Option<Vec<String>> {
        None
    }

    pub fn process_children(_pid: u32) -> Option<Vec<u32>> {
        None
    }
}

#[cfg(unix)]
fn unix_hostname() -> Option<String> {
    let mut buf = [0u8; 256];
    if unsafe { libc::gethostname(buf.as_mut_ptr() as *mut libc::c_char, buf.len()) } != 0 {
        return None;
    }
    let end = buf.iter().position(|b| *b == 0).unwrap_or(buf.len());
    let name = String::from_utf8_lossy(&buf[..end]).into_owned();
    (!name.is_empty()).then_some(name)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn this_process_has_a_name_and_a_working_directory() {
        let pid = std::process::id();
        assert!(process_name(pid).is_some_and(|n| !n.is_empty()));
        let cwd = process_cwd(pid).expect("cwd");
        assert_eq!(cwd.canonicalize().ok(), std::env::current_dir().ok().and_then(|d| d.canonicalize().ok()));
        assert!(hostname().is_some());
    }

    #[test]
    fn this_process_shows_the_environment_it_started_with() {
        let environment = process_environment(std::process::id()).expect("environment");
        assert!(environment.iter().any(|entry| entry.starts_with("PATH=")));
    }

    #[test]
    fn a_child_process_is_listed_with_its_arguments() {
        let mut child = std::process::Command::new("/bin/sleep").arg("30").spawn().expect("sleep");
        let arguments = process_arguments(child.id());
        let children = process_children(std::process::id());
        child.kill().expect("kill");
        child.wait().expect("wait");
        assert_eq!(arguments, Some(vec!["/bin/sleep".to_owned(), "30".to_owned()]));
        assert!(children.is_some_and(|children| children.contains(&child.id())));
    }
}
