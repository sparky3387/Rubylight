//! Windows-only transport for synthetic worker tests. Two anonymous byte pipes
//! replace the Linux datagram pair. The test harness owns stdout, so reserve the
//! child's piped stderr handle for replies. No listener or desktop is needed.
use super::{Child, Command, Duration, Port, ProviderError, Stdio};
use std::{
    fs::File,
    io::{self, Read, Write},
    os::windows::io::AsHandle,
    sync::mpsc::{self, Receiver, SyncSender, TryRecvError, TrySendError},
    thread,
};

const MAX_MESSAGE: usize = 65_536;
const CAPACITY: usize = 8;

pub(super) struct Bootstrap(SyncSender<Vec<u8>>);

impl Bootstrap {
    pub(super) fn setup(self, bytes: &[u8]) {
        assert!((1..=1024).contains(&bytes.len()));
        self.0.try_send(bytes.to_vec()).unwrap();
    }
}

pub(super) fn spawn(mut command: Command) -> (Child, Socket, Bootstrap) {
    let mut child = command
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let socket = Socket::new(
        child.stderr.take().unwrap(),
        child.stdin.take().unwrap(),
        false,
    );
    let setup = Bootstrap(socket.tx.clone());
    (child, socket, setup)
}

pub(super) fn inherit() -> Option<(Socket, Vec<u8>)> {
    // Use byte handles directly. The standard text streams perform console
    // conversion and may hold a global lock when the test runner exits.
    let reader = File::from(io::stdin().as_handle().try_clone_to_owned().unwrap());
    let writer = File::from(io::stderr().as_handle().try_clone_to_owned().unwrap());
    let mut socket = Socket::new(reader, writer, true);
    let setup = socket.try_receive().ok()??;
    assert!(setup.len() <= 1024);
    Some((socket, setup))
}

fn read_message(reader: &mut impl Read) -> io::Result<Vec<u8>> {
    let mut header = [0; 4];
    reader.read_exact(&mut header)?;
    let len = u32::from_le_bytes(header) as usize;
    if !(1..=MAX_MESSAGE).contains(&len) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut message = vec![0; len];
    reader.read_exact(&mut message)?;
    Ok(message)
}

pub(super) struct Socket {
    rx: Receiver<Vec<u8>>,
    tx: SyncSender<Vec<u8>>,
    worker: bool,
}

impl Socket {
    fn new(
        mut reader: impl Read + Send + 'static,
        mut writer: impl Write + Send + 'static,
        worker: bool,
    ) -> Self {
        // Blocking OS reads and writes stay off the thread that enforces the
        // bridge deadlines. The queues bound memory even if a peer stalls.
        let (incoming, rx) = mpsc::sync_channel(CAPACITY);
        thread::spawn(move || {
            while let Ok(message) = read_message(&mut reader) {
                if incoming.send(message).is_err() {
                    break;
                }
            }
        });
        let (tx, outgoing) = mpsc::sync_channel::<Vec<u8>>(CAPACITY);
        thread::spawn(move || {
            for message in outgoing {
                if message.is_empty()
                    || writer
                        .write_all(&(message.len() as u32).to_le_bytes())
                        .is_err()
                    || writer.write_all(&message).is_err()
                {
                    break;
                }
            }
        });
        Self { rx, tx, worker }
    }

    pub(super) fn close(&self) {
        // Close only our request writer. The worker sees EOF, then exits.
        let _ = self.tx.try_send(Vec::new());
    }
}

impl Port for Socket {
    fn try_send(&mut self, data: &[u8]) -> Result<bool, ProviderError> {
        if !(1..=MAX_MESSAGE).contains(&data.len()) {
            return Err(ProviderError::Unavailable);
        }
        match self.tx.try_send(data.to_vec()) {
            Ok(()) => Ok(true),
            Err(TrySendError::Full(_)) => Ok(false),
            Err(TrySendError::Disconnected(_)) => Err(ProviderError::Unavailable),
        }
    }

    fn try_receive(&mut self) -> Result<Option<Vec<u8>>, ProviderError> {
        if self.worker {
            // Match the inherited Linux test socket's bounded idle wait.
            return self
                .rx
                .recv_timeout(Duration::from_secs(4))
                .map(Some)
                .map_err(|_| ProviderError::Unavailable);
        }
        match self.rx.try_recv() {
            Ok(message) => Ok(Some(message)),
            Err(TryRecvError::Empty) => Ok(None),
            Err(TryRecvError::Disconnected) => Err(ProviderError::Unavailable),
        }
    }
}

#[test]
fn lengths_and_truncation_are_checked_before_accepting_a_pipe_message() {
    for mut bytes in [
        &[][..],
        &[1, 0, 0],
        &[0; 4],
        &[2, 0, 0, 0, 7],
        &[1, 0, 1, 0],
        &[255; 4],
    ] {
        assert!(read_message(&mut bytes).is_err());
    }
    let mut bytes = &[2, 0, 0, 0, 1, 2, 1, 0, 0, 0, 3][..];
    assert_eq!(read_message(&mut bytes).unwrap(), [1, 2]);
    assert_eq!(read_message(&mut bytes).unwrap(), [3]);
    assert!(bytes.is_empty());
}
