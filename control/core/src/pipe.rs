//! `\\.\pipe\mio-control`: how the panel asks the Windows service to do something it cannot do
//! itself, and how that service answers. Both ends are here, so neither has to guess.
//!
//! The service runs as SYSTEM and creates the pipe with an access list that names SYSTEM and the
//! user from its `--anvandare <SID>` argument, which `control/install.ps1 -Tjanst` writes onto the
//! service's command line: nobody else can open it, and an argument that is not a SID makes the
//! service refuse to start instead of falling back to a looser list. The argument is turned into a
//! SID by Windows itself and the access list is built from that SID's own text, so no part of the
//! argument can add an entry of its own.
//!
//! The list also carries a mandatory label of Medium, which keeps a process at Low integrity — a
//! sandboxed app, say — from writing to the pipe even when it holds the user's token. A client must
//! also run in an interactive session: Session 0 belongs to services and scheduled tasks, and the
//! panel never runs there, so a client that reports Session 0 is refused even with the user's own
//! token.
//!
//! # Framing
//!
//! One connection carries one command, and the service closes the pipe after the answer, so a
//! caller reads a whole answer and a failed call cannot be half-read from a previous one.
//!
//! ```text
//! request   <payload length>\t<word>[\t<word>…]\n<payload>
//! answer    <length>\tok\n<body>      the command succeeded; body is what the Linux helper prints
//!           <length>\tfel\n<message>   it did not; message is the Swedish explanation it would print
//! ```
//!
//! The words are the same arguments [`Command::parse`] takes (no path, no shell line), separated by
//! tabs, which no word can contain: they are `Command::to_args`' own words. The payload is the
//! command's stdin, `payload length` bytes, at most [`MAX_INPUT`] and only for the commands that
//! [`Command::takes_stdin`] names. The header is at most [`MAX_ARGUMENTS`] bytes. Anything else is
//! refused without running anything.

use std::io::{Read, Write};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_FILE_NOT_FOUND, ERROR_IO_PENDING, ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, GENERIC_READ, GENERIC_WRITE, GetLastError,
    HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::Security::Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1};
use windows_sys::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, FlushFileBuffers, OPEN_EXISTING, PIPE_ACCESS_DUPLEX,
};
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, GetNamedPipeClientProcessId, GetNamedPipeClientSessionId,
    GetNamedPipeServerProcessId, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT,
};
use windows_sys::Win32::System::Threading::{CreateEventW, INFINITE, SetEvent, WaitForMultipleObjects, WaitForSingleObject};

use crate::command::Command;
use crate::helper_client::HelperError;
use crate::privileged::MAX_INPUT;

/// The pipe both ends use. There is one, so the panel has nothing to discover.
pub const PIPE_NAME: &str = r"\\.\pipe\mio-control";

/// The account the service runs as, and the only one whose answers the panel accepts.
const LOCAL_SYSTEM: &str = "S-1-5-18";

/// Largest header: `Command::to_args`' words, a length and the tabs between them.
const MAX_ARGUMENTS: usize = 512;

/// How long a call waits for the service to be free. A gateway trial holds the pipe while it talks
/// to the provider, so the wait is generous; every other command answers at once.
const CLIENT_WAIT: Duration = Duration::from_secs(180);

/// How long the service waits for a client that has connected to send its command, and for that
/// client to take the answer. A client that says nothing is dropped, because one connection holds
/// the only instance.
const SERVICE_WAIT: Duration = Duration::from_secs(30);

/// How long "there is no pipe of that name" is read as "the service is between commands or starting
/// up" rather than "the service is not installed".
const MISSING_GRACE: Duration = Duration::from_secs(2);

/// Largest answer: the vocabulary, a settings file or the pairing payload.
const MAX_ANSWER: usize = 1024 * 1024;

/// Runs one command and answers with what the Linux helper would print, or the Swedish reason it
/// would not. The service passes [`crate::privileged::execute`]; a test passes its own.
pub type Handler<'a> = &'a dyn Fn(&Command, &[u8]) -> Result<Vec<u8>, String>;

// ---------------------------------------------------------------- the framing, without a pipe

/// One command as the request line and payload a client writes.
pub fn encode_request(command: &Command, stdin: Option<&[u8]>) -> Vec<u8> {
    let payload = stdin.unwrap_or_default();
    let words = command.to_args();
    let mut request = format!("{}", payload.len()).into_bytes();
    for word in &words {
        request.push(b'\t');
        request.extend_from_slice(word.as_bytes());
    }
    request.push(b'\n');
    request.extend_from_slice(payload);
    request
}

/// The command in a request's header, with the payload length it announced. `Err` holds the
/// refusal a client reads back.
pub fn parse_header(header: &[u8]) -> Result<(usize, Command), String> {
    if header.len() > MAX_ARGUMENTS {
        return Err("För långt kommando.".to_owned());
    }
    let text = std::str::from_utf8(header).map_err(|_| "Ogiltigt kommando.".to_owned())?;
    let mut fields = text.split('\t');
    let length: usize = fields.next().unwrap_or_default().parse().map_err(|_| "Ogiltigt kommando.".to_owned())?;
    if length > MAX_INPUT {
        return Err("För mycket indata.".to_owned());
    }
    let words: Vec<String> = fields.map(str::to_owned).collect();
    let command = Command::parse(&words).map_err(str::to_owned)?;
    // A payload for a command that takes none is refused rather than read and dropped: the panel
    // never sends one, so it is either a bug or something trying the protocol on.
    if length > 0 && !command.takes_stdin() {
        return Err("Kommandot tar ingen indata.".to_owned());
    }
    Ok((length, command))
}

/// The answer a service writes: how many bytes follow, whether the command worked, then the bytes
/// themselves. The length is what makes a truncated answer visible instead of silent.
pub fn encode_answer(result: Result<Vec<u8>, String>) -> Vec<u8> {
    let (status, body) = match result {
        Ok(bytes) => ("ok", bytes),
        Err(message) => ("fel", message.into_bytes()),
    };
    let mut answer = format!("{}\t{status}\n", body.len()).into_bytes();
    answer.extend_from_slice(&body);
    answer
}

/// An answer's first line: how many bytes of body follow, and whether the command worked.
pub fn parse_answer_header(header: &[u8]) -> Result<(usize, bool), String> {
    let invalid = || "Tjänsten svarade något som panelen inte förstår.".to_owned();
    let text = std::str::from_utf8(header).map_err(|_| invalid())?;
    let (length, status) = text.split_once('\t').ok_or_else(invalid)?;
    let length: usize = length.parse().map_err(|_| invalid())?;
    match status {
        "ok" if length <= MAX_ANSWER => Ok((length, true)),
        "fel" if length <= MAX_ANSWER => Ok((length, false)),
        _ => Err(invalid()),
    }
}

// ---------------------------------------------------------------- the client

/// Runs `command` through the service. `Err` is what the panel shows, in Swedish.
pub fn call(command: &Command, stdin: Option<&[u8]>) -> Result<Vec<u8>, HelperError> {
    call_at(PIPE_NAME, LOCAL_SYSTEM, command, stdin)
}

/// [`call`] against another pipe name and another SID the server must run as, which is how a test
/// talks to a pipe and a process of its own instead of the installed service.
pub fn call_at(name: &str, server_as: &str, command: &Command, stdin: Option<&[u8]>) -> Result<Vec<u8>, HelperError> {
    let mut connection = connect(name, CLIENT_WAIT).map_err(|error| match error.kind() {
        std::io::ErrorKind::NotFound => HelperError::Missing,
        // The pipe's access list names the user `install.ps1 -Tjanst` was run as, so this is a stale
        // registration rather than a password: there is no password on this side of the panel.
        std::io::ErrorKind::PermissionDenied => {
            HelperError::Failed("Tjänsten släppte inte in panelen. Kör control/install.ps1 -Tjanst igen, som samma användare.".to_owned())
        }
        _ => HelperError::Failed("Tjänsten svarar inte. Starta om den: sc.exe start mio-control-service.".to_owned()),
    })?;
    // Before anything is sent: a pipe name can be taken by any process of the user, so a key or a
    // pairing payload only goes to the service that runs as SYSTEM.
    connection.verify_server(server_as).map_err(HelperError::Failed)?;
    connection
        .write_all(&encode_request(command, stdin))
        .and_then(|()| connection.flush())
        .map_err(|_| HelperError::Failed("Kunde inte skicka kommandot till tjänsten.".to_owned()))?;
    connection.read_answer().map_err(HelperError::Failed)?.map_err(HelperError::Failed)
}

/// Opens the pipe, waiting while the service is busy with another command. `wait` bounds how long
/// one call may be held up, which is longer for the answer than for the request.
fn connect(name: &str, wait: Duration) -> std::io::Result<Connection> {
    let name = wide(name);
    let (opened, deadline) = (Instant::now(), Instant::now() + wait);
    loop {
        // SAFETY: the name outlives the call, and the handle is either taken by `Connection` or
        // closed by the loop below.
        let handle = unsafe {
            CreateFileW(
                name.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                0,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED,
                std::ptr::null_mut(),
            )
        };
        if handle != INVALID_HANDLE_VALUE && !handle.is_null() {
            return Ok(Connection { handle, read_wait: wait });
        }
        // SAFETY: reads the error of the call above, on this thread.
        let error = unsafe { GetLastError() };
        match error {
            // Every instance is serving a command; the service makes a new one when it is free.
            ERROR_PIPE_BUSY if Instant::now() < deadline => {
                // SAFETY: the name outlives the call; the timeout only decides how long it waits.
                unsafe {
                    windows_sys::Win32::System::Pipes::WaitNamedPipeW(name.as_ptr(), 5_000);
                }
            }
            // No pipe of that name at all. Between two commands the service is briefly without an
            // instance, so this is only "not installed" once the grace period has passed: within
            // it, the service is either making the next instance or starting.
            ERROR_FILE_NOT_FOUND if opened.elapsed() < MISSING_GRACE => std::thread::sleep(Duration::from_millis(50)),
            _ => return Err(std::io::Error::from_raw_os_error(error as i32)),
        }
    }
}

// ---------------------------------------------------------------- the server

/// The pipe the service listens on: one instance at a time, with the access list the installer's
/// SID argument names.
pub struct Server {
    /// The pipe's own name, so a test can listen on one of its own.
    name: String,
    attributes: SECURITY_ATTRIBUTES,
    descriptor: PSECURITY_DESCRIPTOR,
    /// The SID text from `--anvandare`, compared with each client's own token.
    user: String,
    /// Set by the service's stop handler; a pending connect gives up when it is.
    stop: HANDLE,
}

impl Server {
    /// [`Server::at`] on the one pipe name the panel knows.
    pub fn new(user: &str, stop: HANDLE) -> Result<Self, String> {
        Self::at(PIPE_NAME, user, stop)
    }

    /// `user` is the SID the installer put on the service's command line. Anything Windows does not
    /// read back as a SID makes this fail, so the service refuses to start rather than listen for
    /// everyone: the access list is built from the SID's own text, never from the argument.
    pub fn at(name: &str, user: &str, stop: HANDLE) -> Result<Self, String> {
        let unreadable = || format!("Kunde inte läsa användarens SID ({user}). Kör control/install.ps1 -Tjanst igen.");
        let sid = crate::platform::windows::canonical_sid(user).ok_or_else(unreadable)?;
        // `D:P` removes inheritance from %ProgramData%, so only two entries are left: SYSTEM, which
        // runs the service, and the user, which runs the panel. The mandatory label keeps a process
        // below Medium integrity from writing to the pipe even with the user's own token.
        let sddl = wide(&format!("D:P(A;;FA;;;SY)(A;;FA;;;{sid})S:(ML;;NW;;;ME)"));
        let mut descriptor: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        // SAFETY: both strings outlive the call, and the descriptor is freed on drop.
        let converted =
            unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl.as_ptr(), SDDL_REVISION_1, &mut descriptor, std::ptr::null_mut()) };
        if converted == 0 || descriptor.is_null() {
            return Err(unreadable());
        }
        let attributes = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor,
            bInheritHandle: 0,
        };
        Ok(Self { name: name.to_owned(), attributes, descriptor, user: sid, stop })
    }

    /// Waits for a client. `None` means the service is stopping and the loop should end.
    pub fn accept(&self) -> std::io::Result<Option<Connection>> {
        let name = wide(&self.name);
        // One instance at a time: every command is short except a gateway trial, and the panel sends
        // one at a time per action.
        // `FILE_FLAG_FIRST_PIPE_INSTANCE` fails instead of sharing the name with a process that
        // made an instance first, so a squatter cannot sit in front of the service and take what the
        // panel sends.
        let handle = unsafe {
            CreateNamedPipeW(
                name.as_ptr(),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                64 * 1024,
                64 * 1024,
                0,
                &self.attributes,
            )
        };
        if handle == INVALID_HANDLE_VALUE || handle.is_null() {
            // SAFETY: reads the error of the call above.
            return Err(unsafe { std::io::Error::from_raw_os_error(GetLastError() as i32) });
        }
        match connect_client(handle, self.stop) {
            Ok(true) => Ok(Some(Connection { handle, read_wait: SERVICE_WAIT })),
            Ok(false) => {
                // SAFETY: the handle came from CreateNamedPipeW and is closed once.
                unsafe {
                    CloseHandle(handle);
                }
                Ok(None)
            }
            Err(error) => {
                unsafe {
                    CloseHandle(handle);
                }
                Err(error)
            }
        }
    }

    /// The SID text the installer asked for, for the log line that says what the service listens for.
    pub fn user(&self) -> &str {
        &self.user
    }
}

// A pipe handle belongs to the process, not to a thread, and this value is its only owner: the
// service moves one to the thread that serves it, and no other thread touches it afterwards.
unsafe impl Send for Server {}

impl Drop for Server {
    fn drop(&mut self) {
        if !self.descriptor.is_null() {
            // SAFETY: the descriptor came from ConvertStringSecurityDescriptorToSecurityDescriptorW
            // and is freed once.
            unsafe {
                windows_sys::Win32::Foundation::LocalFree(self.descriptor);
            }
        }
    }
}

/// Waits for a client to connect. `Ok(false)` is the stop event.
fn connect_client(handle: HANDLE, stop: HANDLE) -> std::io::Result<bool> {
    // SAFETY: the event and the OVERLAPPED live until the wait below has returned, which is what
    // makes the pending operation safe to look at.
    unsafe {
        let connected = CreateEventW(std::ptr::null(), 1, 0, std::ptr::null());
        if connected.is_null() {
            return Err(std::io::Error::last_os_error());
        }
        let mut overlapped: OVERLAPPED = std::mem::zeroed();
        overlapped.hEvent = connected;
        let started = ConnectNamedPipe(handle, &mut overlapped);
        let mut pending = started == 0;
        if pending {
            let error = GetLastError();
            // A client that connected between the two calls needs no wait.
            pending = error == ERROR_IO_PENDING;
            if error == ERROR_PIPE_CONNECTED {
                CloseHandle(connected);
                return Ok(true);
            }
            if !pending {
                CloseHandle(connected);
                return Err(std::io::Error::from_raw_os_error(error as i32));
            }
        }
        let events = [stop, connected];
        let signalled = WaitForMultipleObjects(2, events.as_ptr(), 0, INFINITE);
        if signalled == WAIT_OBJECT_0 {
            // The service is stopping: take the pending connect back before the handle goes.
            CancelIoEx(handle, &overlapped);
            CloseHandle(connected);
            return Ok(false);
        }
        if signalled != WAIT_OBJECT_0 + 1 {
            CloseHandle(connected);
            return Err(std::io::Error::last_os_error());
        }
        let mut unused = 0u32;
        let finished = GetOverlappedResult(handle, &overlapped, &mut unused, 0);
        CloseHandle(connected);
        if finished == 0 {
            // A client that connected and left again is not a failure of the server.
            let error = GetLastError();
            return if error == ERROR_PIPE_CONNECTED {
                Ok(true)
            } else {
                Err(std::io::Error::from_raw_os_error(error as i32))
            };
        }
        Ok(true)
    }
}

/// One connection: the command in it, and the answer written back. Closed when the value is
/// dropped, which is also what tells the client the answer is complete.
pub struct Connection {
    handle: HANDLE,
    /// How long one read or write may wait, so a client that connects and then says nothing cannot
    /// hold the service for ever.
    read_wait: Duration,
}

impl Connection {
    /// Reads one request and writes its answer. `handler` runs the command; the service passes
    /// [`crate::privileged::execute`], a test passes its own.
    pub fn serve(&mut self, user: &str, handler: Handler) -> std::io::Result<()> {
        if !self.allowed_for(user) {
            // Nothing is read from a client that is not the one the access list names: the command
            // is refused, and the panel says the service would not talk to it.
            let _ = self.answer(Err("Tjänsten tog inte emot anropet.".to_owned()));
            return Ok(());
        }
        let header = match self.read_line() {
            Ok(header) => header,
            Err(_) => {
                let _ = self.answer(Err("Kunde inte läsa kommandot.".to_owned()));
                return Ok(());
            }
        };
        let answer = match parse_header(&header) {
            Ok((length, command)) => {
                let mut payload = vec![0u8; length];
                match self.read_exact_bytes(&mut payload) {
                    Ok(()) => handler(&command, &payload),
                    Err(_) => Err("Kunde inte läsa kommandot.".to_owned()),
                }
            }
            Err(message) => Err(message),
        };
        self.answer(answer)
    }

    /// Writes the answer and waits until the client has taken it. `DisconnectNamedPipe` throws away
    /// whatever has not been read, so every path that answers goes through here.
    fn answer(&mut self, result: Result<Vec<u8>, String>) -> std::io::Result<()> {
        std::io::Write::write_all(self, &encode_answer(result))?;
        // SAFETY: the handle is this connection's own and is open until it is dropped.
        if unsafe { FlushFileBuffers(self.handle) } == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }

    /// Whether the process on the other end is the service. A pipe name can be taken by any process
    /// of the user, so the answer is only worth as much as who sent it: SYSTEM, and nothing else.
    fn verify_server(&self, expected: &str) -> Result<(), String> {
        // SAFETY: reads the peer's process id from a connected pipe handle.
        unsafe {
            let mut pid = 0u32;
            if GetNamedPipeServerProcessId(self.handle, &mut pid) == 0 {
                return Err("Kunde inte läsa vilken process som svarade på röret.".to_owned());
            }
            match crate::platform::windows::process_sid_text(pid) {
                Some(sid) if sid.eq_ignore_ascii_case(expected) => Ok(()),
                _ => Err(format!(
                    "Något annat än tjänsten svarade på {PIPE_NAME}, så inget skickades. Stoppa det som lyssnar där."
                )),
            }
        }
    }

    /// Whether this client may be served: its own token must be the user the installer named, and
    /// it must not be a Session 0 process.
    fn allowed_for(&self, user: &str) -> bool {
        // SAFETY: both calls only read, and write into locals that outlive them.
        unsafe {
            let (mut session, mut pid) = (0u32, 0u32);
            if GetNamedPipeClientSessionId(self.handle, &mut session) == 0 || GetNamedPipeClientProcessId(self.handle, &mut pid) == 0 {
                return false;
            }
            if session == 0 {
                return false;
            }
            crate::platform::windows::process_sid_text(pid).is_some_and(|sid| sid.eq_ignore_ascii_case(user))
        }
    }

    /// A line without its `\n`, at most [`MAX_ARGUMENTS`] bytes.
    fn read_line(&mut self) -> std::io::Result<Vec<u8>> {
        let mut line = Vec::new();
        let mut byte = [0u8; 1];
        loop {
            self.read_exact_bytes(&mut byte)?;
            if byte[0] == b'\n' {
                return Ok(line);
            }
            line.push(byte[0]);
            if line.len() > MAX_ARGUMENTS {
                return Err(std::io::Error::from(std::io::ErrorKind::InvalidData));
            }
        }
    }

    /// Reads the answer a service wrote: its length, its status, then exactly that many bytes.
    fn read_answer(&mut self) -> Result<Result<Vec<u8>, String>, String> {
        let header = self.read_line().map_err(|_| "Tjänsten gav inget svar.".to_owned())?;
        let (length, ok) = parse_answer_header(&header)?;
        let mut body = vec![0u8; length];
        self.read_exact_bytes(&mut body).map_err(|_| "Svaret från tjänsten bröts.".to_owned())?;
        Ok(match ok {
            true => Ok(body),
            false => Err(String::from_utf8_lossy(&body).trim_end_matches(['\r', '\n']).to_owned()),
        })
    }

    fn read_exact_bytes(&mut self, buffer: &mut [u8]) -> std::io::Result<()> {
        let mut filled = 0;
        while filled < buffer.len() {
            match self.read(&mut buffer[filled..])? {
                0 => return Err(std::io::Error::from(std::io::ErrorKind::UnexpectedEof)),
                read => filled += read,
            }
        }
        Ok(())
    }
}

impl Read for Connection {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        // SAFETY: the buffer is valid for `buffer.len()` bytes for the whole call.
        unsafe {
            overlapped(self.handle, self.read_wait, |overlapped| {
                windows_sys::Win32::Storage::FileSystem::ReadFile(self.handle, buffer.as_mut_ptr(), buffer.len() as u32, std::ptr::null_mut(), overlapped)
            })
        }
    }
}

impl Write for Connection {
    fn write(&mut self, buffer: &[u8]) -> std::io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        // SAFETY: the buffer is valid for `buffer.len()` bytes for the whole call.
        unsafe {
            overlapped(self.handle, self.read_wait, |overlapped| {
                windows_sys::Win32::Storage::FileSystem::WriteFile(self.handle, buffer.as_ptr(), buffer.len() as u32, std::ptr::null_mut(), overlapped)
            })
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

// As above: a connected pipe handle has no thread affinity, and one command is served on one
// thread from start to finish.
unsafe impl Send for Connection {}

impl Drop for Connection {
    fn drop(&mut self) {
        // SAFETY: the handle came from CreateNamedPipeW or CreateFileW and is closed once. The
        // disconnect lets a client that is still reading see the end of the answer.
        unsafe {
            DisconnectNamedPipe(self.handle);
            CloseHandle(self.handle);
        }
    }
}

/// One overlapped `ReadFile` or `WriteFile`, which is what a handle opened for overlapped I/O needs:
/// the operation always reports its own byte count, and never a stale one from before it started.
///
/// # Safety
///
/// `start` must issue one I/O call on the same handle with the buffer it was given.
unsafe fn overlapped(handle: HANDLE, wait: Duration, start: impl FnOnce(*mut OVERLAPPED) -> i32) -> std::io::Result<usize> {
    // SAFETY: the caller guarantees the buffer outlives the operation, and the event is closed on
    // every path below.
    unsafe {
        let event = CreateEventW(std::ptr::null(), 1, 0, std::ptr::null());
        if event.is_null() {
            return Err(std::io::Error::last_os_error());
        }
        let mut overlapped: OVERLAPPED = std::mem::zeroed();
        overlapped.hEvent = event;
        let started = start(&mut overlapped);
        if started == 0 {
            let error = GetLastError();
            if error != ERROR_IO_PENDING {
                CloseHandle(event);
                return Err(std::io::Error::from_raw_os_error(error as i32));
            }
            let waited = WaitForSingleObject(event, wait.as_millis().min(u128::from(u32::MAX)) as u32);
            // A peer that says nothing is given up on rather than waited for: one connection per
            // instance, so a silent client would otherwise hold the service.
            if waited == WAIT_TIMEOUT {
                CancelIoEx(handle, &overlapped);
            } else if waited != WAIT_OBJECT_0 {
                CloseHandle(event);
                return Err(std::io::Error::last_os_error());
            }
        }
        let mut done = 0u32;
        let finished = GetOverlappedResult(handle, &overlapped, &mut done, 0);
        CloseHandle(event);
        if finished == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(done as usize)
    }
}

/// A manual-reset event the stop handler sets, which wakes [`Server::accept`] and every wait behind
/// it.
pub fn stop_event() -> HANDLE {
    // SAFETY: takes no pointer that must outlive the call.
    unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) }
}

/// Sets the event a pending accept waits on, so it gives up instead of holding the service open.
///
/// # Safety
///
/// `stop` must be a handle from [`stop_event`] that is still open: a closed handle number could
/// belong to something else by now.
pub unsafe fn request_stop(stop: HANDLE) -> bool {
    // SAFETY: the caller guarantees the handle is the one `stop_event` made.
    unsafe { SetEvent(stop) != 0 }
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

// ---------------------------------------------------------------- the test of both ends

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command::{Command, Unit, UnitAction};

    #[test]
    fn a_request_round_trips_through_its_framing() {
        let command = Command::TrialModel { provider: "mistral", model: "mistral-small-2603".to_owned() };
        let request = encode_request(&command, None);
        let (header, payload) = request.split_at(request.iter().position(|byte| *byte == b'\n').unwrap());
        let (length, parsed) = parse_header(header).unwrap();
        assert_eq!(parsed, command);
        assert_eq!((length, payload), (0, &b"\n"[..]), "the newline and no payload");
        let with_stdin = encode_request(&Command::WriteVocabulary, Some(b"Ett ord\n"));
        let end = with_stdin.iter().position(|byte| *byte == b'\n').unwrap();
        let (length, parsed) = parse_header(&with_stdin[..end]).unwrap();
        assert_eq!((parsed, length, &with_stdin[end + 1..]), (Command::WriteVocabulary, 8, &b"Ett ord\n"[..]));
    }

    #[test]
    fn anything_that_is_not_a_command_is_refused() {
        assert!(parse_header(b"0").is_err(), "no words at all");
        assert!(parse_header(b"0\troot\tsh\t-c\tid").is_err());
        assert!(parse_header(b"x\tread\tordlista").is_err());
        assert!(parse_header(b"999999999\tread\tordlista").is_err());
        assert_eq!(parse_header(b"0\tread\tordlista").map(|(_, command)| command), Ok(Command::ReadVocabulary));
        assert_eq!(parse_header(b"0\tservice\trestart\tmio-gateway.service").map(|(_, command)| command), Ok(Command::Unit(UnitAction::Restart, Unit::Gateway)));
        // A header longer than the limit never reaches the parser, and one that is not text is not
        // a command either.
        assert!(parse_header(&vec![b'0'; MAX_ARGUMENTS + 1]).is_err());
        assert!(parse_header(b"0\tread\t\xff").is_err());
        // A payload for a command that has no stdin is refused, not read and dropped: the panel
        // never sends one, so it is a bug or something trying the protocol on.
        assert!(parse_header(b"3\tread\tordlista").is_err());
        assert!(parse_header(b"0\tread\tordlista").is_ok());
    }

    #[test]
    fn an_answer_says_whether_it_worked() {
        let ok = encode_answer(Ok(b"{\"ok\":1}\n".to_vec()));
        let (header, body) = ok.split_at(ok.iter().position(|byte| *byte == b'\n').unwrap());
        assert_eq!(parse_answer_header(header), Ok((9, true)));
        assert_eq!(&body[1..], b"{\"ok\":1}\n");
        let refused = encode_answer(Err("Fel.".to_owned()));
        let (header, body) = refused.split_at(refused.iter().position(|byte| *byte == b'\n').unwrap());
        assert_eq!(parse_answer_header(header), Ok((4, false)));
        assert_eq!(&body[1..], b"Fel.");
        // A length that is not a number, a status nobody uses and a header that is not text are
        // all answers the panel refuses to guess at.
        for header in [&b"vet inte"[..], b"4\tokx", b"4", b"999999999\tok"] {
            assert!(parse_answer_header(header).is_err(), "{header:?}");
        }
    }

    /// A pipe name of this process's own. On a computer where `control/install.ps1 -Tjanst` has
    /// run, the real service owns `\.\pipe\mio-control`, and no test may send it a command.
    fn test_pipe() -> String {
        format!(r"\\.\pipe\mio-control-test-{}", std::process::id())
    }

    /// Both ends over a real pipe, with the access list and the session check `control/install.ps1`
    /// would set up, and with the stop event. One test, because a pipe serves one client at a time:
    /// two of them would answer each other's connections.
    ///
    /// A runner works in session 0, where nobody is signed in and the guard refuses every client by
    /// design. There the test proves that refusal instead, and the round trip runs on a PC, in a
    /// signed-in session.
    #[test]
    fn the_pipe_carries_a_command_and_says_no_to_the_wrong_caller() {
        let user = crate::platform::windows::current_user_sid().expect("the current user's SID");
        let pipe = test_pipe();
        let handler = |command: &Command, stdin: &[u8]| -> Result<Vec<u8>, String> {
            match command {
                // The one kind of command that carries a payload.
                Command::WriteVocabulary => Ok(format!("ord {} {}", stdin.len(), command.group()).into_bytes()),
                _ => Err("Nej.".to_owned()),
            }
        };

        // Session 0: the guard's refusal is the answer, and it is the same guard the round trip
        // below would otherwise prove only by letting the client through.
        if crate::platform::windows::current_session() == Some(0) {
            let server = Server::at(&pipe, &user, stop_event()).expect("the access list");
            let served = user.clone();
            let service = std::thread::spawn(move || {
                let mut connection = server.accept().expect("a client").expect("not stopping");
                connection.serve(&served, &handler).expect("served");
            });
            let refused = call_at(&pipe, &user, &Command::ReadVocabulary, None).expect_err("refused");
            assert!(refused.to_string().contains("tog inte emot anropet"), "{refused}");
            service.join().expect("the service thread");
            return;
        }

        // A command with a payload, answered by the handler.
        let server = Server::at(&pipe, &user, stop_event()).expect("the access list");
        let served = user.clone();
        let service = std::thread::spawn(move || {
            let mut connection = server.accept().expect("a client").expect("not stopping");
            connection.serve(&served, &handler).expect("served");
        });
        // The service thread makes the instance, so the client may be early.
        assert_eq!(call_at(&pipe, &user, &Command::WriteVocabulary, Some(b"abc")).expect("an answer"), b"ord 3 write");
        service.join().expect("the service thread");

        // A command the handler refuses is an answer with the Swedish message in it, not a broken
        // pipe: that is what the panel shows when the gateway, say, says no.
        let server = Server::at(&pipe, &user, stop_event()).expect("the access list");
        let served = user.clone();
        let service = std::thread::spawn(move || {
            let mut connection = server.accept().expect("a client").expect("not stopping");
            connection.serve(&served, &handler).expect("served");
        });
        let error = call_at(&pipe, &user, &Command::TrialModel { provider: "groq", model: "fails".to_owned() }, None).expect_err("refused");
        assert!(error.to_string().contains("Nej."), "{error}");
        service.join().expect("the service thread");

        // A client whose token is not the user the installer named is refused, and nothing it sent
        // is read. This is the guard's own answer: that the access list already keeps such a client
        // from connecting at all is the kernel's job and cannot be seen from inside this process.
        let server = Server::at(&pipe, &user, stop_event()).expect("the access list");
        let nobody = |_: &Command, _: &[u8]| Ok(Vec::new());
        let service = std::thread::spawn(move || {
            let mut connection = server.accept().expect("a client").expect("not stopping");
            connection.serve("S-1-5-18", &nobody).expect("served");
        });
        let refused = call_at(&pipe, &user, &Command::ReadVocabulary, None).expect_err("refused");
        assert!(refused.to_string().contains("tog inte emot anropet"), "{refused}");
        service.join().expect("the service thread");

        // The other direction: a pipe of the user's own is not the service, and the panel sends it
        // nothing. Here the server does run as the user, so the client that expects SYSTEM is the
        // one that says no. Who answers is checked, not only who is let in.
        let server = Server::at(&pipe, &user, stop_event()).expect("the access list");
        let heard = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let heard_here = heard.clone();
        let served = user.clone();
        let service = std::thread::spawn(move || {
            let mut connection = server.accept().expect("a client").expect("not stopping");
            let quiet = |_: &Command, _: &[u8]| -> Result<Vec<u8>, String> {
                heard_here.store(true, std::sync::atomic::Ordering::SeqCst);
                Ok(Vec::new())
            };
            connection.serve(&served, &quiet).expect("served");
        });
        let wrong = call_at(&pipe, LOCAL_SYSTEM, &Command::ReadVocabulary, None).expect_err("refused");
        assert!(wrong.to_string().contains("Något annat än tjänsten"), "{wrong}");
        service.join().expect("the service thread");
        assert!(!heard.load(std::sync::atomic::Ordering::SeqCst), "the handler was reached");

        // The stop event ends a wait for a client that never comes, which is what makes
        // `sc.exe stop` return instead of hanging.
        let stop = stop_event();
        let server = Server::at(&pipe, &user, stop).expect("the access list");
        // SAFETY: `stop` came from `stop_event` above and is still open.
        assert!(unsafe { request_stop(stop) });
        assert!(server.accept().expect("no error").is_none());
    }

    /// An argument that is not a SID, or one carrying more than a SID, has no access list here.
    /// `S-1-5-21-1-2-3-1001)(A;;FA;;;WD` would otherwise add an entry for Everyone: the argument is
    /// read as a SID by Windows and the list is built from the SID's own text.
    #[test]
    fn a_service_without_a_usable_sid_refuses_to_start() {
        let stop = stop_event();
        for bad in ["inte-en-sid", "", "S-1-5-21-1-2-3-1001)(A;;FA;;;WD", "S-1-1-0)(A;;GA;;;WD"] {
            assert!(Server::at(&test_pipe(), bad, stop).is_err(), "{bad:?} became an access list");
        }
        assert!(Server::at(&test_pipe(), "S-1-5-21-1-2-3-1001", stop).is_ok());
        // The text handed back for the log is Windows' own form of the SID, not the argument.
        let server = Server::at(&test_pipe(), "s-1-5-18", stop).expect("SYSTEM's SID");
        assert_eq!(server.user(), "S-1-5-18");
    }
}
