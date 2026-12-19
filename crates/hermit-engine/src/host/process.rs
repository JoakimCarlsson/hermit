//! Process-level plumbing of the browser process: stdio capture and signals.

use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, RawFd};
use std::sync::atomic::{AtomicI32, Ordering};
use std::thread;

use super::state;

/// Write end of the self-pipe the signal handler pokes, or -1.
static SIGNAL_PIPE: AtomicI32 = AtomicI32::new(-1);

/// The original stdin and stdout, moved away from fds 0 and 1.
#[derive(Debug)]
pub struct Stdio {
    /// The host's commands arrive here.
    pub input: File,
    /// The protocol output goes here.
    pub output: File,
}

/// Duplicates `fd` onto a close-on-exec descriptor.
fn duplicate_cloexec(fd: RawFd) -> io::Result<File> {
    let new = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 3) };
    if new < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { File::from_raw_fd(new) })
}

/// Points `fd` at `target`.
fn redirect(fd: RawFd, target: RawFd) -> io::Result<()> {
    if unsafe { libc::dup2(target, fd) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Takes over stdin and stdout for the protocol.
///
/// The original descriptors are duplicated close-on-exec, so no Chromium child
/// inherits them. Fd 1 then points at stderr, so stray prints cannot corrupt
/// the protocol, and fd 0 points at `/dev/null`.
///
/// # Errors
///
/// Returns the OS error when duplicating or redirecting fails.
pub fn take_stdio() -> io::Result<Stdio> {
    let input = duplicate_cloexec(0)?;
    let output = duplicate_cloexec(1)?;
    let null = File::open("/dev/null")?;
    redirect(0, null.as_raw_fd())?;
    redirect(1, 2)?;
    Ok(Stdio { input, output })
}

/// Signal handler: writes the signal number into the self-pipe.
extern "C" fn on_signal(signal: libc::c_int) {
    let fd = SIGNAL_PIPE.load(Ordering::SeqCst);
    if fd >= 0 {
        let byte = signal as u8;
        unsafe {
            libc::write(fd, (&raw const byte).cast(), 1);
        }
    }
}

/// Installs SIGINT, SIGTERM and SIGHUP handlers that start a graceful shutdown.
///
/// Call after CEF initialised, since CEF may install its own handlers.
///
/// # Errors
///
/// Returns the OS error when the pipe or a handler cannot be set up.
pub fn install_signal_shutdown() -> io::Result<()> {
    let mut fds = [0 as libc::c_int; 2];
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } < 0 {
        return Err(io::Error::last_os_error());
    }
    let reader = unsafe { File::from_raw_fd(fds[0]) };
    SIGNAL_PIPE.store(fds[1], Ordering::SeqCst);
    for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
        let handler: extern "C" fn(libc::c_int) = on_signal;
        if unsafe { libc::signal(signal, handler as libc::sighandler_t) } == libc::SIG_ERR {
            return Err(io::Error::last_os_error());
        }
    }
    thread::spawn(move || wait_for_signal(reader));
    Ok(())
}

/// Blocks until the signal handler wrote a byte, then requests shutdown.
fn wait_for_signal(mut pipe: File) {
    let mut byte = [0u8; 1];
    loop {
        match io::Read::read(&mut pipe, &mut byte) {
            Ok(1) => {
                state::request_shutdown("signal");
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            _ => return,
        }
    }
}
