use super::IpcRequest;
use anyhow::{bail, Context, Result};
use std::{
    io::{self, Read},
    os::unix::{
        io::AsRawFd,
        net::{UnixListener, UnixStream},
    },
    time::{Duration, Instant},
};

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
        let mut buffer = [0; 8192];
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

pub(super) struct RequestListener {
    listener: UnixListener,
    pending: Vec<Frame>,
    framing_timeout: Duration,
}

impl RequestListener {
    pub(super) fn new(listener: UnixListener, framing_timeout: Duration) -> Result<Self> {
        listener.set_nonblocking(true)?;
        Ok(Self {
            listener,
            pending: Vec::new(),
            framing_timeout,
        })
    }

    pub(super) fn next_until(
        &mut self,
        check_at: Instant,
    ) -> Result<Option<(UnixStream, IpcRequest)>> {
        loop {
            match self.listener.accept() {
                Ok((stream, _)) => {
                    stream.set_nonblocking(true)?;
                    self.pending.push(Frame {
                        stream,
                        bytes: Vec::new(),
                        deadline: Instant::now() + self.framing_timeout,
                    });
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                    ) => {}
                Err(e) => {
                    eprintln!("workspace IPC accept failed: {e}");
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
            let mut index = 0;
            while index < self.pending.len() {
                match self.pending[index].read(Instant::now()) {
                    Ok(None) => index += 1,
                    Ok(Some(request)) => {
                        let stream = self.pending.remove(index).stream;
                        stream.set_nonblocking(false)?;
                        return Ok(Some((stream, request)));
                    }
                    Err(e) => {
                        self.pending.remove(index);
                        eprintln!("workspace IPC request failed: {e:#}");
                    }
                }
            }
            let now = Instant::now();
            if now >= check_at {
                return Ok(None);
            }
            let wake_at = self
                .pending
                .iter()
                .fold(check_at, |next, frame| next.min(frame.deadline));
            let pollfd = |fd| libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            };
            let mut fds = Vec::with_capacity(self.pending.len() + 1);
            fds.push(pollfd(self.listener.as_raw_fd()));
            fds.extend(
                self.pending
                    .iter()
                    .map(|frame| pollfd(frame.stream.as_raw_fd())),
            );
            let millis = wake_at
                .saturating_duration_since(now)
                .as_nanos()
                .div_ceil(1_000_000)
                .min(i32::MAX as u128) as i32;
            // SAFETY: fds owns each initialized element, and the sockets stay open throughout poll.
            if unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as _, millis) } < 0 {
                let error = io::Error::last_os_error();
                if error.kind() != io::ErrorKind::Interrupted {
                    return Err(error).context("wait for workspace IPC");
                }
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
        let mut requests = RequestListener::new(listener, Duration::from_secs(2)).unwrap();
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
}
