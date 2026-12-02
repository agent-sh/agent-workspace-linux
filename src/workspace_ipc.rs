use super::{IpcRequest, IpcResponse};
use anyhow::{bail, Context, Result};
use std::{
    io::{self, Read, Write},
    os::unix::{
        io::AsRawFd,
        net::{UnixListener, UnixStream},
    },
    sync::mpsc::{self, Receiver, RecvTimeoutError, Sender},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const IO_CHUNK_BYTES: usize = 8192;

struct Frame {
    stream: UnixStream,
    bytes: Vec<u8>,
    deadline: Instant,
}

impl Frame {
    fn read(&mut self, now: Instant) -> Result<Option<IpcRequest>> {
        if now >= self.deadline {
            bail!("workspace IPC request framing timed out");
        }
        // One ordinary buffered read per turn lets other ready clients proceed
        // while a caller is still sending a large or fragmented request.
        let mut buffer = [0; IO_CHUNK_BYTES];
        let count = match self.stream.read(&mut buffer) {
            Ok(count) => count,
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) =>
            {
                return Ok(None)
            }
            Err(e) => return Err(e.into()),
        };
        let newline = buffer[..count].iter().position(|&byte| byte == b'\n');
        self.bytes
            .extend_from_slice(&buffer[..newline.unwrap_or(count)]);
        if newline.is_none() && count != 0 {
            return Ok(None);
        }
        serde_json::from_slice(&self.bytes)
            .map(Some)
            .context("failed to parse workspace IPC request")
    }
}

struct Reply {
    stream: UnixStream,
    bytes: Vec<u8>,
    offset: usize,
    deadline: Instant,
    stop: bool,
}

impl Reply {
    fn write(&mut self, now: Instant) -> Result<bool> {
        if now >= self.deadline {
            bail!("workspace IPC reply delivery timed out");
        }
        // One nonblocking socket write per pass. Backpressure on this stream
        // leaves the other clients and the daemon thread available.
        let end = self.bytes.len().min(self.offset + IO_CHUNK_BYTES);
        match self.stream.write(&self.bytes[self.offset..end]) {
            Ok(0) => bail!("workspace IPC reply socket closed"),
            Ok(count) => self.offset += count,
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) => {}
            Err(e) => return Err(e.into()),
        }
        Ok(self.offset == self.bytes.len())
    }
}

type Request = (UnixStream, IpcRequest);

pub(super) struct RequestListener {
    incoming: Receiver<Request>,
    outgoing: Sender<Reply>,
    wake: UnixStream,
    worker: Option<JoinHandle<()>>,
    timeout: Duration,
}

impl RequestListener {
    pub(super) fn new(listener: UnixListener, timeout: Duration) -> Result<Self> {
        listener.set_nonblocking(true)?;
        let (wake, worker_wake) = UnixStream::pair()?;
        wake.set_nonblocking(true)?;
        worker_wake.set_nonblocking(true)?;
        let (requests, incoming) = mpsc::channel();
        let (outgoing, deliveries) = mpsc::channel();
        // wait-app and window actions may legitimately occupy the daemon for
        // many seconds. Framing is independent, so an already completed input
        // waits in the dispatch queue without inheriting a framing deadline.
        let worker = thread::Builder::new()
            .name("workspace-ipc".into())
            .spawn(move || {
                if let Err(error) =
                    serve_sockets(listener, worker_wake, requests, deliveries, timeout)
                {
                    eprintln!("workspace IPC transport failed: {error:#}");
                }
            })?;
        Ok(Self {
            incoming,
            outgoing,
            wake,
            worker: Some(worker),
            timeout,
        })
    }

    pub(super) fn next_until(&self, check_at: Instant) -> Result<Option<Request>> {
        match self
            .incoming
            .recv_timeout(check_at.saturating_duration_since(Instant::now()))
        {
            Ok(request) => Ok(Some(request)),
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => bail!("workspace IPC transport closed"),
        }
    }

    pub(super) fn respond(
        &self,
        stream: UnixStream,
        response: IpcResponse,
        stop: bool,
    ) -> Result<bool> {
        let delivery = (|| -> Result<()> {
            let mut bytes = serde_json::to_vec(&response)?;
            bytes.push(b'\n');
            self.outgoing
                .send(Reply {
                    stream,
                    bytes,
                    offset: 0,
                    deadline: Instant::now() + self.timeout,
                    stop,
                })
                .map_err(|_| anyhow::anyhow!("workspace IPC transport closed"))?;
            loop {
                match (&self.wake).write(&[1]) {
                    Ok(_) => return Ok(()),
                    // A wake is already pending. The transport drains the
                    // channel after reading its wake socket.
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(()),
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) => return Err(e.into()),
                }
            }
        })();
        if let Err(error) = delivery {
            if !stop {
                return Err(error);
            }
            eprintln!("workspace stop reply could not be queued: {error:#}");
        }
        Ok(stop)
    }
}

impl Drop for RequestListener {
    fn drop(&mut self) {
        let _ = self.wake.shutdown(std::net::Shutdown::Write);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn serve_sockets(
    listener: UnixListener,
    mut wake: UnixStream,
    requests: Sender<Request>,
    deliveries: Receiver<Reply>,
    timeout: Duration,
) -> Result<()> {
    let mut frames: Vec<Frame> = Vec::new();
    let mut replies: Vec<Reply> = Vec::new();
    let mut closing = false;
    loop {
        let mut signals = [0; 256];
        loop {
            match wake.read(&mut signals) {
                Ok(0) => {
                    closing = true;
                    break;
                }
                Ok(_) => continue,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) => return Err(e.into()),
            }
        }
        for reply in deliveries.try_iter() {
            closing |= reply.stop;
            replies.push(reply);
        }
        if closing {
            // The stop has already taken effect. Give its own acknowledgment
            // its bounded delivery window; other peers cannot delay shutdown.
            frames.clear();
        } else {
            match listener.accept() {
                Ok((stream, _)) => {
                    stream.set_nonblocking(true)?;
                    frames.push(Frame {
                        stream,
                        bytes: Vec::new(),
                        deadline: Instant::now() + timeout,
                    });
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                    ) => {}
                Err(e) => {
                    eprintln!("workspace IPC accept failed: {e}");
                    thread::sleep(Duration::from_millis(50));
                }
            }
            let mut index = 0;
            while index < frames.len() {
                match frames[index].read(Instant::now()) {
                    Ok(None) => index += 1,
                    Ok(Some(request)) => {
                        if requests
                            .send((frames.remove(index).stream, request))
                            .is_err()
                        {
                            return Ok(());
                        }
                    }
                    Err(error) => {
                        frames.remove(index);
                        eprintln!("workspace IPC request failed: {error:#}");
                    }
                }
            }
        }
        replies.retain_mut(|reply| match reply.write(Instant::now()) {
            Ok(done) => !done && (!closing || reply.stop),
            Err(error) => {
                eprintln!("workspace IPC reply failed: {error:#}");
                false
            }
        });
        if closing && replies.is_empty() {
            return Ok(());
        }
        let fd = |fd, events| libc::pollfd {
            fd,
            events,
            revents: 0,
        };
        let mut fds = Vec::with_capacity(frames.len() + replies.len() + 2);
        if !closing {
            fds.push(fd(wake.as_raw_fd(), libc::POLLIN));
            fds.push(fd(listener.as_raw_fd(), libc::POLLIN));
        }
        fds.extend(
            frames
                .iter()
                .map(|frame| fd(frame.stream.as_raw_fd(), libc::POLLIN)),
        );
        fds.extend(
            replies
                .iter()
                .map(|reply| fd(reply.stream.as_raw_fd(), libc::POLLOUT)),
        );
        let deadline = frames
            .iter()
            .map(|frame| frame.deadline)
            .chain(replies.iter().map(|reply| reply.deadline))
            .min();
        let millis = deadline.map_or(-1, |limit| {
            limit
                .saturating_duration_since(Instant::now())
                .as_nanos()
                .div_ceil(1_000_000)
                .min(i32::MAX as u128) as i32
        });
        // SAFETY: all pollfds are initialized and their sockets remain owned here throughout poll.
        if unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as _, millis) } < 0 {
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::Interrupted {
                return Err(error).context("wait for workspace IPC");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn the_workspace_check_can_run_between_request_fragments() {
        use std::os::{linux::net::SocketAddrExt, unix::net::SocketAddr};
        let name = format!("awl-frame-check-{}", std::process::id());
        let address = SocketAddr::from_abstract_name(name.as_bytes()).unwrap();
        let listener = UnixListener::bind_addr(&address).unwrap();
        let requests = RequestListener::new(listener, Duration::from_secs(2)).unwrap();
        let mut sender = UnixStream::connect_addr(&address).unwrap();
        sender.write_all(b"{\"method\":").unwrap();
        assert!(requests
            .next_until(Instant::now() + Duration::from_millis(20))
            .unwrap()
            .is_none());
        sender.write_all(b"\"status\"}\n").unwrap();
        assert!(matches!(
            requests
                .next_until(Instant::now() + Duration::from_secs(2))
                .unwrap(),
            Some((_, IpcRequest::Status))
        ));
    }

    #[test]
    fn a_valid_frame_can_span_multiple_reads() {
        let (stream, mut sender) = UnixStream::pair().unwrap();
        stream.set_nonblocking(true).unwrap();
        let detail = "résumé".repeat(2048);
        let request = IpcRequest::RecordEvent {
            kind: "test".into(),
            detail: detail.clone().into(),
        };
        let mut bytes = serde_json::to_vec(&request).unwrap();
        bytes.push(b'\n');
        sender.write_all(&bytes).unwrap();
        let start = Instant::now();
        let mut frame = Frame {
            stream,
            bytes: Vec::new(),
            deadline: start + Duration::from_secs(1),
        };
        assert!(frame.read(start).unwrap().is_none());
        let received = loop {
            if let Some(request) = frame.read(Instant::now()).unwrap() {
                break request;
            }
        };
        assert!(
            matches!(received, IpcRequest::RecordEvent { detail: value, .. } if value == detail)
        );
    }

    #[test]
    fn partial_progress_does_not_extend_the_framing_deadline() {
        let (stream, mut sender) = UnixStream::pair().unwrap();
        stream.set_nonblocking(true).unwrap();
        let start = Instant::now();
        let deadline = start + Duration::from_secs(10);
        let mut frame = Frame {
            stream,
            bytes: Vec::new(),
            deadline,
        };
        sender.write_all(b"{").unwrap();
        assert!(frame.read(start).unwrap().is_none());
        sender.write_all(b"\"method\":").unwrap();
        assert!(frame
            .read(deadline - Duration::from_millis(1))
            .unwrap()
            .is_none());
        assert!(frame.read(deadline).is_err());
    }

    #[test]
    fn partial_delivery_keeps_its_original_deadline() {
        let (stream, _reader) = UnixStream::pair().unwrap();
        stream.set_nonblocking(true).unwrap();
        let now = Instant::now();
        let deadline = now + Duration::from_secs(2);
        let mut reply = Reply {
            stream,
            bytes: vec![b'a'; IO_CHUNK_BYTES + 1],
            offset: 0,
            deadline,
            stop: false,
        };
        assert!(!reply.write(now).unwrap());
        assert!(reply.offset > 0);
        assert!(reply.write(deadline).is_err());
    }
}
