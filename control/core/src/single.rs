//! One panel per login. The panel starts at login and stays in the tray, so opening it from the
//! menu must show the window of the one that runs instead of starting another icon, another
//! status poll and another copy of every notification (MIO-121).

/// Claims the panel for this login. `show` runs on its own thread each time a later start asks for
/// the window. `false` when a panel already runs; it has then been asked to show its window.
///
/// Anything that keeps the claim from working counts as being first: a second icon is better than
/// a panel that does not start.
pub fn claim(show: impl Fn() + Send + 'static) -> bool {
    platform::claim("mio-control", show)
}

#[cfg(windows)]
mod platform {
    use windows_sys::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, WAIT_OBJECT_0};
    use windows_sys::Win32::System::Threading::{CreateEventW, INFINITE, SetEvent, WaitForSingleObject};
    use windows_sys::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow};

    /// A named event in this login's own namespace: whoever creates it is first, and a later start
    /// signals it. Windows removes it with the last process that holds it, so a crash leaves nothing.
    pub fn claim(name: &str, show: impl Fn() + Send + 'static) -> bool {
        let name: Vec<u16> = format!("Local\\{name}").encode_utf16().chain([0]).collect();
        // SAFETY: the name is null-terminated and outlives the call; the handle is closed below or
        // kept for as long as the process runs.
        let (event, exists) = unsafe {
            let event = CreateEventW(std::ptr::null(), 0, 0, name.as_ptr());
            (event, GetLastError() == ERROR_ALREADY_EXISTS)
        };
        if event.is_null() {
            return true;
        }
        if exists {
            // SAFETY: a valid handle, closed once. The user started this process, so it may hand
            // the right to come to the front to the panel that has the window.
            unsafe {
                AllowSetForegroundWindow(ASFW_ANY);
                SetEvent(event);
                CloseHandle(event);
            }
            return false;
        }
        let event = event as usize;
        // SAFETY: the handle stays open until the process ends.
        let wait = move || while unsafe { WaitForSingleObject(event as HANDLE, INFINITE) } == WAIT_OBJECT_0 { show() };
        // Without the thread the panel still runs; it only cannot be asked for its window.
        let _ = std::thread::Builder::new().name("mio-single".into()).spawn(wait);
        true
    }
}

#[cfg(unix)]
mod platform {
    use std::fs::{File, TryLockError};
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::PathBuf;
    use std::time::Duration;

    /// A locked file in the login's own runtime directory says who is first, also when two starts
    /// come at once, and the system releases it with the process. A socket beside it takes the
    /// requests: a connection asks for the window.
    pub fn claim(name: &str, show: impl Fn() + Send + 'static) -> bool {
        let Some(directory) = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).filter(|path| path.is_absolute()) else {
            return true;
        };
        let path = directory.join(format!("{name}.sock"));
        let Ok(lock) = File::create(directory.join(format!("{name}.lock"))) else { return true };
        match lock.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                // The first can have the lock and not yet its socket.
                for _ in 0..20 {
                    if UnixStream::connect(&path).is_ok() {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
                return false;
            }
            Err(TryLockError::Error(_)) => return true,
        }
        // With the lock held, a socket that is still there was left by a panel that has ended.
        let _ = std::fs::remove_file(&path);
        let Ok(listener) = UnixListener::bind(&path) else { return true };
        // Held until the process ends.
        std::mem::forget(lock);
        let wait = move || {
            for request in listener.incoming() {
                if request.is_ok() {
                    show();
                }
            }
        };
        let _ = std::thread::Builder::new().name("mio-single".into()).spawn(wait);
        true
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::time::Duration;

    #[test]
    fn a_second_start_asks_the_first_for_its_window() {
        #[cfg(unix)]
        if std::env::var_os("XDG_RUNTIME_DIR").is_none() {
            return;
        }
        let name = format!("mio-control-test-{}", std::process::id());
        let (sender, asked) = mpsc::channel();
        assert!(super::platform::claim(&name, move || sender.send(()).unwrap()));
        assert!(asked.try_recv().is_err(), "nobody asked yet");
        for _ in 0..2 {
            assert!(!super::platform::claim(&name, || panic!("the second is never asked")));
            asked.recv_timeout(Duration::from_secs(5)).expect("the first shows its window every time");
        }
        #[cfg(unix)]
        for kind in ["sock", "lock"] {
            let directory = std::env::var_os("XDG_RUNTIME_DIR").unwrap();
            let _ = std::fs::remove_file(std::path::Path::new(&directory).join(format!("{name}.{kind}")));
        }
    }
}
