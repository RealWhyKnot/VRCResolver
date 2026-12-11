use std::io;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::AsyncReadExt as _;
use tokio::net::{TcpListener, TcpStream};
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::Instant;
use vrcr_shared::console::Component;
use vrcr_shared::wire::{self, TcpIpcEndpoint};

use super::Mesh;
use super::server::{Ipc, should_warn_at_capacity};

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_HANDSHAKE_BYTES: usize = 256;
const MAX_CLIENTS: usize = 128;

pub struct TcpIpcServer {
    endpoint: TcpIpcEndpoint,
    handle: JoinHandle<()>,
    files: Arc<Mutex<Vec<PathBuf>>>,
}

impl TcpIpcServer {
    pub fn port(&self) -> u16 {
        self.endpoint.port
    }

    pub fn token(&self) -> &str {
        &self.endpoint.token
    }

    pub fn publish_to(&self, directory: &Path) -> io::Result<PathBuf> {
        let path = directory.join(wire::IPC_TCP_FILE);
        wire::write_tcp_endpoint(&path, &self.endpoint)?;
        let mut files = self
            .files
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !files.iter().any(|existing| existing == &path) {
            files.push(path.clone());
        }
        drop(files);
        Ok(path)
    }

    pub async fn stop(self) {
        self.handle.abort();
        let _ = self.handle.await;
        remove_files(&self.files);
    }

    pub fn abort_and_clean(&self) {
        self.handle.abort();
        remove_files(&self.files);
    }
}

fn remove_files(files: &Mutex<Vec<PathBuf>>) {
    let paths: Vec<PathBuf> = {
        let mut guard = files
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        std::mem::take(&mut *guard)
    };
    for path in paths {
        wire::remove_tcp_endpoint(&path);
    }
}

impl<Client: Mesh> Ipc<Client> {
    pub fn serve_tcp(self: &Arc<Self>, directories: &[PathBuf]) -> io::Result<TcpIpcServer> {
        let address = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0));
        let std_listener = std::net::TcpListener::bind(address)?;
        std_listener.set_nonblocking(true)?;
        let port = std_listener.local_addr()?.port();
        let listener = TcpListener::from_std(std_listener)?;
        let endpoint = TcpIpcEndpoint {
            port,
            token: wire::generate_ipc_token(),
        };
        let files = Arc::new(Mutex::new(Vec::new()));
        let server_ipc = Arc::clone(self);
        let expected_token = endpoint.token.clone();
        let handle = tokio::spawn(async move {
            server_ipc.accept_tcp_loop(listener, expected_token).await;
        });
        let server = TcpIpcServer {
            endpoint,
            handle,
            files,
        };
        for directory in directories {
            if let Err(error) = server.publish_to(directory) {
                self.console_warn_endpoint(directory, &error);
            }
        }
        Ok(server)
    }

    async fn accept_tcp_loop(self: Arc<Self>, listener: TcpListener, expected_token: String) {
        let mut clients = JoinSet::new();
        let mut last_capacity_warning = None;
        let expected = Arc::new(expected_token);
        loop {
            let (mut stream, _) = match listener.accept().await {
                Ok(accepted) => accepted,
                Err(error) => {
                    self.log_tcp_error(&format!("[ipc][warn] tcp accept failed: {error}"));
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                }
            };
            while clients.try_join_next().is_some() {}
            if clients.len() >= MAX_CLIENTS {
                drop(stream);
                if should_warn_at_capacity(&mut last_capacity_warning, Instant::now()) {
                    self.log_tcp_error("[ipc][warn] tcp client limit reached (128); dropped");
                }
                continue;
            }
            let server_ipc = Arc::clone(&self);
            let token = Arc::clone(&expected);
            clients.spawn(async move {
                if authenticate(&mut stream, &token).await {
                    server_ipc.handle(&mut stream).await;
                }
            });
        }
    }

    fn console_warn_endpoint(&self, directory: &Path, error: &io::Error) {
        self.log_tcp_error(&format!(
            "[ipc][warn] could not write {} in {}: {error}",
            wire::IPC_TCP_FILE,
            directory.display()
        ));
    }

    fn log_tcp_error(&self, message: &str) {
        self.console_log_warn(Component::Ipc, message);
    }
}

async fn authenticate(stream: &mut TcpStream, expected_token: &str) -> bool {
    let Ok(Ok(Some(line))) =
        tokio::time::timeout(HANDSHAKE_TIMEOUT, read_handshake_line(stream)).await
    else {
        return false;
    };
    let Some(provided) = line.strip_prefix(wire::IPC_TCP_TOKEN_PREFIX) else {
        return false;
    };
    wire::constant_time_eq(provided.as_bytes(), expected_token.as_bytes())
}

async fn read_handshake_line(stream: &mut TcpStream) -> io::Result<Option<String>> {
    let mut output = Vec::with_capacity(96);
    let mut byte = [0u8; 1];
    while output.len() < MAX_HANDSHAKE_BYTES {
        let count = stream.read(&mut byte).await?;
        if count == 0 {
            return Ok(None);
        }
        if byte[0] == b'\n' {
            if output.last() == Some(&b'\r') {
                output.pop();
            }
            return Ok(String::from_utf8(output).ok());
        }
        output.push(byte[0]);
    }
    Ok(None)
}
