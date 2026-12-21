//! Process-level plumbing of the browser process: stdio capture and signals.

use std::fs::File;
use std::io;

use super::state;

/// The original stdin and stdout, moved away from the standard handles.
#[derive(Debug)]
pub struct Stdio {
    /// The host's commands arrive here.
    pub input: File,
    /// The protocol output goes here.
    pub output: File,
}

/// Takes over stdin and stdout for the protocol.
///
/// The original stdin and stdout are duplicated without inheritance
/// (close-on-exec on Unix, non-inheritable handles on Windows), so no Chromium
/// child inherits them. Standard output then points at stderr, so stray prints
/// cannot corrupt the protocol, and standard input points at the null device.
///
/// # Errors
///
/// Returns the OS error when duplicating or redirecting fails.
pub fn take_stdio() -> io::Result<Stdio> {
    let input = File::from(platform::duplicate_stdin()?);
    let output = File::from(platform::duplicate_stdout()?);
    platform::redirect_standard_handles()?;
    Ok(Stdio { input, output })
}

/// Installs handlers for the termination signals that start a graceful
/// shutdown: SIGINT, SIGTERM and SIGHUP on Unix; Ctrl-C, Ctrl-Break, console
/// close, log-off and shutdown events on Windows.
///
/// Call after CEF initialised, since CEF may install its own handlers.
///
/// # Errors
///
/// Returns the OS error when a handler cannot be set up.
pub fn install_signal_shutdown() -> io::Result<()> {
    platform::install_signal_shutdown()
}

/// Requests a graceful shutdown because the process was asked to terminate.
fn on_termination() {
    state::request_shutdown("signal");
}

/// Unix implementation: `dup2` redirection and a self-pipe signal handler.
#[cfg(unix)]
mod platform {
    use std::fs::File;
    use std::io::{self, PipeReader, Read};
    use std::os::fd::{AsFd, AsRawFd, IntoRawFd, OwnedFd, RawFd};
    use std::sync::atomic::{AtomicI32, Ordering};
    use std::thread;

    /// Write end of the self-pipe the signal handler pokes, or -1.
    static SIGNAL_PIPE: AtomicI32 = AtomicI32::new(-1);

    /// Duplicates stdin onto a close-on-exec descriptor.
    ///
    /// # Errors
    ///
    /// Returns the OS error when the descriptor cannot be duplicated.
    pub fn duplicate_stdin() -> io::Result<OwnedFd> {
        io::stdin().as_fd().try_clone_to_owned()
    }

    /// Duplicates stdout onto a close-on-exec descriptor.
    ///
    /// # Errors
    ///
    /// Returns the OS error when the descriptor cannot be duplicated.
    pub fn duplicate_stdout() -> io::Result<OwnedFd> {
        io::stdout().as_fd().try_clone_to_owned()
    }

    /// Points fd 0 at `/dev/null` and fd 1 at stderr.
    ///
    /// # Errors
    ///
    /// Returns the OS error when `/dev/null` cannot be opened or `dup2` fails.
    pub fn redirect_standard_handles() -> io::Result<()> {
        let null = File::open("/dev/null")?;
        redirect(0, null.as_raw_fd())?;
        redirect(1, 2)
    }

    /// Points `fd` at `target`.
    ///
    /// # Errors
    ///
    /// Returns the OS error when `dup2` fails.
    fn redirect(fd: RawFd, target: RawFd) -> io::Result<()> {
        if unsafe { libc::dup2(target, fd) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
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

    /// Installs SIGINT, SIGTERM and SIGHUP handlers feeding a self-pipe.
    ///
    /// # Errors
    ///
    /// Returns the OS error when the pipe or a handler cannot be set up.
    pub fn install_signal_shutdown() -> io::Result<()> {
        let (reader, writer) = io::pipe()?;
        SIGNAL_PIPE.store(writer.into_raw_fd(), Ordering::SeqCst);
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
    fn wait_for_signal(mut pipe: PipeReader) {
        let mut byte = [0u8; 1];
        loop {
            match pipe.read(&mut byte) {
                Ok(1) => super::on_termination(),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                _ => return,
            }
        }
    }
}

/// Windows implementation: `SetStdHandle` redirection and a console control
/// handler.
#[cfg(windows)]
mod platform {
    use std::fs::File;
    use std::io;
    use std::os::windows::io::{AsHandle, IntoRawHandle, OwnedHandle};

    use windows_sys::Win32::Foundation::{HANDLE, TRUE};
    use windows_sys::Win32::System::Console::{
        GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, SetConsoleCtrlHandler,
        SetStdHandle,
    };

    /// Duplicates the stdin handle onto a non-inheritable handle.
    ///
    /// # Errors
    ///
    /// Returns the OS error when the handle cannot be duplicated.
    pub fn duplicate_stdin() -> io::Result<OwnedHandle> {
        io::stdin().as_handle().try_clone_to_owned()
    }

    /// Duplicates the stdout handle onto a non-inheritable handle.
    ///
    /// # Errors
    ///
    /// Returns the OS error when the handle cannot be duplicated.
    pub fn duplicate_stdout() -> io::Result<OwnedHandle> {
        io::stdout().as_handle().try_clone_to_owned()
    }

    /// Points the standard input handle at `NUL` and the standard output handle
    /// at stderr.
    ///
    /// The `NUL` handle is leaked on purpose: it stays the standard input for
    /// the life of the process.
    ///
    /// # Errors
    ///
    /// Returns the OS error when `NUL` cannot be opened or a handle cannot be
    /// set.
    pub fn redirect_standard_handles() -> io::Result<()> {
        let null = File::open("NUL")?;
        set_std_handle(STD_INPUT_HANDLE, null.into_raw_handle())?;
        let stderr = unsafe { GetStdHandle(STD_ERROR_HANDLE) };
        set_std_handle(STD_OUTPUT_HANDLE, stderr)
    }

    /// Sets the standard handle `which` to `handle`.
    ///
    /// # Errors
    ///
    /// Returns the OS error when `SetStdHandle` fails.
    fn set_std_handle(which: u32, handle: HANDLE) -> io::Result<()> {
        if unsafe { SetStdHandle(which, handle) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// Console control handler; Windows calls it on a thread of its own.
    unsafe extern "system" fn on_control(_event: u32) -> i32 {
        super::on_termination();
        TRUE
    }

    /// Installs the console control handler.
    ///
    /// # Errors
    ///
    /// Returns the OS error when `SetConsoleCtrlHandler` fails.
    pub fn install_signal_shutdown() -> io::Result<()> {
        if unsafe { SetConsoleCtrlHandler(Some(on_control), TRUE) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}
