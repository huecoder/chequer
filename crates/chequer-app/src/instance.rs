use std::io::{BufRead, BufReader, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

const LOCK_FILE: &str = "instance.txt";
const CONNECT_TIMEOUT: Duration = Duration::from_millis(400);
const REPLY_TIMEOUT: Duration = Duration::from_millis(1500);
const READ_TIMEOUT: Duration = Duration::from_secs(2);
const ACCEPTED: &str = "ok";

static LISTENER: Mutex<Option<(TcpListener, String)>> = Mutex::new(None);

pub fn forward_or_claim(files: &[PathBuf]) -> bool {
    let Some(lock) = crate::config::instance_lock_path(LOCK_FILE) else {
        return false;
    };
    if let Some((port, token)) = std::fs::read_to_string(&lock).ok().as_deref().and_then(parse_lock) {
        if send(port, &token, files) {
            return true;
        }
    }
    claim(&lock);
    false
}

fn parse_lock(text: &str) -> Option<(u16, String)> {
    let mut parts = text.split_whitespace();
    let port = parts.next()?.parse().ok()?;
    Some((port, parts.next()?.to_owned()))
}

fn send(port: u16, token: &str, files: &[PathBuf]) -> bool {
    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let Ok(mut stream) = TcpStream::connect_timeout(&address, CONNECT_TIMEOUT) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(REPLY_TIMEOUT));
    let mut message = format!("{token}\n");
    for file in files {
        let absolute = std::path::absolute(file).unwrap_or_else(|_| file.clone());
        message.push_str(&absolute.to_string_lossy());
        message.push('\n');
    }
    if stream.write_all(message.as_bytes()).is_err() || stream.shutdown(std::net::Shutdown::Write).is_err() {
        return false;
    }
    let mut reply = String::new();
    if BufReader::new(stream).read_line(&mut reply).is_err() || reply.trim() != ACCEPTED {
        return false;
    }
    allow_foreground();
    true
}

#[cfg(windows)]
fn allow_foreground() {
    unsafe {
        windows_sys::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow(u32::MAX);
    }
}

#[cfg(not(windows))]
fn allow_foreground() {}

fn claim(lock: &std::path::Path) {
    let Ok(listener) = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)) else {
        return;
    };
    let Ok(address) = listener.local_addr() else {
        return;
    };
    let token = make_token();
    if let Some(parent) = lock.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if std::fs::write(lock, format!("{} {token}", address.port())).is_err() {
        return;
    }
    *LISTENER.lock().unwrap_or_else(|e| e.into_inner()) = Some((listener, token));
}

fn make_token() -> String {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    format!("{:x}{:x}", nanos, std::process::id())
}

pub fn listen(on_opened: impl Fn(Vec<(PathBuf, bool)>) + Send + 'static) {
    let Some((listener, token)) = LISTENER.lock().unwrap_or_else(|e| e.into_inner()).take() else {
        return;
    };
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            if let Some(files) = receive(stream, &token) {
                on_opened(files);
            }
        }
    });
}

fn receive(mut stream: TcpStream, token: &str) -> Option<Vec<(PathBuf, bool)>> {
    let _ = stream.set_read_timeout(Some(READ_TIMEOUT));
    let mut lines = BufReader::new(stream.try_clone().ok()?).lines();
    if lines.next()?.ok()? != token {
        return None;
    }
    let files = lines.map_while(Result::ok).filter(|line| !line.is_empty()).map(|line| (PathBuf::from(line), true)).collect();
    let _ = writeln!(stream, "{ACCEPTED}");
    Some(files)
}
