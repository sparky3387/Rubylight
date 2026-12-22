//! Anonymous Linux datagrams inherited by a test worker.
use super::{Child, Command, Duration, Port, ProviderError, Stdio};
use std::{
    io::ErrorKind,
    os::{
        fd::{AsFd, OwnedFd},
        unix::net::UnixDatagram,
    },
};

pub(super) struct Bootstrap(UnixDatagram);

impl Bootstrap {
    pub(super) fn setup(self, bytes: &[u8]) {
        assert_eq!(self.0.send(bytes).unwrap(), bytes.len());
    }
}

pub(super) fn spawn(mut command: Command) -> (Child, Socket, Bootstrap) {
    let (host, child) = UnixDatagram::pair().unwrap();
    host.set_nonblocking(true).unwrap();
    let fd: OwnedFd = child.into();
    let process = command.stdin(Stdio::from(fd)).spawn().unwrap();
    let bootstrap = Bootstrap(host.try_clone().unwrap());
    (process, Socket(host), bootstrap)
}

pub(super) fn inherit() -> Option<(Socket, Vec<u8>)> {
    let fd = std::io::stdin().as_fd().try_clone_to_owned().unwrap();
    let socket = UnixDatagram::from(fd);
    socket
        .set_read_timeout(Some(Duration::from_secs(4)))
        .unwrap();
    let mut setup = [0u8; 1024];
    let len = socket.recv(&mut setup).unwrap();
    if len == 0 {
        return None;
    }
    Some((Socket(socket), setup[..len].to_vec()))
}

impl Socket {
    pub(super) fn close(&self) {
        let _ = self.0.send(&[]);
    }
}

pub(super) struct Socket(UnixDatagram);
impl Port for Socket {
    fn try_send(&mut self, data: &[u8]) -> Result<bool, ProviderError> {
        match self.0.send(data) {
            Ok(n) if n == data.len() => Ok(true),
            Err(e) if e.kind() == ErrorKind::WouldBlock => Ok(false),
            _ => Err(ProviderError::Unavailable),
        }
    }
    fn try_receive(&mut self) -> Result<Option<Vec<u8>>, ProviderError> {
        let mut bytes = vec![0; 65537];
        match self.0.recv(&mut bytes) {
            Ok(n @ 1..=65536) => {
                bytes.truncate(n);
                Ok(Some(bytes))
            }
            Err(e) if e.kind() == ErrorKind::WouldBlock => Ok(None),
            _ => Err(ProviderError::Unavailable),
        }
    }
}
