//! Linux socket and Wayland request dispatch for LiquiDE.
//!
//! wayland-server implements the wire mechanics. LiquiDE owns the protocol
//! objects, policy and the surface-to-scene bridge built on this transport.

use std::{
    io,
    os::fd::{AsFd, BorrowedFd},
    path::Path,
    sync::Arc,
};

use wayland_server::{Display, DisplayHandle, ListeningSocket};

/// Owns the client listener and a dispatchable Wayland display.
pub struct WaylandTransport<State: 'static> {
    listener: ListeningSocket,
    display: Display<State>,
}

impl<State: 'static> WaylandTransport<State> {
    /// Bind an unused, absolute path in the session's private runtime directory.
    /// Never replace a socket (or another file) owned by a different session.
    pub fn bind(path: &Path) -> io::Result<Self> {
        if !path.is_absolute() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "expected an absolute Wayland socket path",
            ));
        }
        match path.symlink_metadata() {
            Ok(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::AddrInUse,
                    "Wayland socket path already exists",
                ));
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        let display = Display::new().map_err(io::Error::other)?;
        let listener = ListeningSocket::bind_absolute(path.to_owned()).map_err(io::Error::other)?;
        Ok(Self { listener, display })
    }

    /// The listener and display descriptors should both be monitored for reads.
    pub fn listener_fd(&self) -> BorrowedFd<'_> {
        self.listener.as_fd()
    }

    pub fn dispatch_fd(&self) -> BorrowedFd<'_> {
        self.display.as_fd()
    }

    pub fn handle(&self) -> DisplayHandle {
        self.display.handle()
    }

    /// Admit a bounded set of new clients, dispatch ready requests, and flush
    /// outgoing events. The compositor must call this from its event loop.
    pub fn dispatch(&mut self, state: &mut State) -> io::Result<usize> {
        for _ in 0..16 {
            let Some(stream) = self.listener.accept()? else {
                break;
            };
            self.display.handle().insert_client(stream, Arc::new(()))?;
        }
        let requests = self.display.dispatch_clients(state)?;
        self.display.flush_clients()?;
        Ok(requests)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{Read, Write},
        os::unix::{fs::FileTypeExt, net::UnixStream},
        time::Duration,
    };

    #[test]
    fn wire_roundtrip_replies_on_a_real_unix_socket() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("liquide-test");
        let mut transport = WaylandTransport::<()>::bind(&path).unwrap();
        assert!(path.symlink_metadata().unwrap().file_type().is_socket());
        assert!(matches!(
            WaylandTransport::<()>::bind(&path),
            Err(error) if error.kind() == io::ErrorKind::AddrInUse
        ));
        let mut client = UnixStream::connect(&path).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        transport.dispatch(&mut ()).unwrap(); // accept
        // wl_display#1.sync(new_id=2) from the public core protocol.
        for word in [1u32, 12 << 16, 2] {
            client.write_all(&word.to_ne_bytes()).unwrap();
        }
        transport.dispatch(&mut ()).unwrap();
        let mut reply = [0; 24];
        client.read_exact(&mut reply).unwrap();
        let word = |n: usize| u32::from_ne_bytes(reply[n * 4..n * 4 + 4].try_into().unwrap());
        // wl_callback#2.done, then wl_display#1.delete_id(2).
        assert_eq!((word(0), word(1)), (2, 12 << 16));
        assert_eq!((word(3), word(4), word(5)), (1, (12 << 16) | 1, 2));
        drop(transport);
        assert!(!path.exists());
    }
}
