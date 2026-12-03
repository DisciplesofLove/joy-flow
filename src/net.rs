//! A plain or encrypted line to a server, for the protocols Joy Flow speaks itself
//! (mail, PostgreSQL, the Browser's control line).
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

pub enum Line {
    Plain(TcpStream),
    Tls(Box<rustls::StreamOwned<rustls::ClientConnection, TcpStream>>),
    Gone,
}

impl Line {
    pub fn open(host: &str, port: u16, timeout: Duration) -> Result<Line, String> {
        let addr = (host, port).to_socket_addrs().map_err(|e| format!("can't find {host}: {e}"))?.next().ok_or_else(|| format!("can't find {host}"))?;
        let s = TcpStream::connect_timeout(&addr, timeout.min(Duration::from_secs(30))).map_err(|e| format!("can't reach {host}:{port}: {e}"))?;
        s.set_read_timeout(Some(timeout)).ok();
        s.set_write_timeout(Some(timeout)).ok();
        s.set_nodelay(true).ok();
        Ok(Line::Plain(s))
    }

    /// Switches the line to TLS (at once, or after the protocol's own "start TLS" step).
    pub fn secure(&mut self, host: &str) -> Result<(), String> {
        match std::mem::replace(self, Line::Gone) {
            Line::Plain(s) => {
                let name = rustls::pki_types::ServerName::try_from(host.to_string()).map_err(|_| format!("'{host}' is not a server name"))?;
                let conn = rustls::ClientConnection::new(crate::nodes::tls()?, name).map_err(|e| e.to_string())?;
                *self = Line::Tls(Box::new(rustls::StreamOwned::new(conn, s)));
                Ok(())
            }
            other => {
                *self = other;
                Ok(())
            }
        }
    }

    pub fn is_tls(&self) -> bool {
        matches!(self, Line::Tls(_))
    }

    pub fn send(&mut self, data: &[u8]) -> Result<(), String> {
        self.write_all(data).and_then(|_| self.flush()).map_err(|e| format!("the connection broke: {e}"))
    }

    pub fn bytes(&mut self, n: usize) -> Result<Vec<u8>, String> {
        let mut b = vec![0u8; n];
        self.read_exact(&mut b).map_err(|e| format!("the connection broke: {e}"))?;
        Ok(b)
    }

    /// One line, without its line end.
    pub fn line(&mut self) -> Result<String, String> {
        let mut out = Vec::new();
        let mut one = [0u8; 1];
        loop {
            match self.read(&mut one) {
                Ok(0) => return if out.is_empty() { Err("the server closed the connection".into()) } else { Ok(String::from_utf8_lossy(&out).to_string()) },
                Ok(_) if one[0] == b'\n' => {
                    if out.last() == Some(&b'\r') {
                        out.pop();
                    }
                    return Ok(String::from_utf8_lossy(&out).to_string());
                }
                Ok(_) => out.push(one[0]),
                Err(e) => return Err(format!("the server stopped answering: {e}")),
            }
            if out.len() > 1 << 20 {
                return Err("the server sent an endless line".into());
            }
        }
    }
}

impl Read for Line {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Line::Plain(s) => s.read(buf),
            Line::Tls(s) => s.read(buf),
            Line::Gone => Ok(0),
        }
    }
}

impl Write for Line {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            Line::Plain(s) => s.write(buf),
            Line::Tls(s) => s.write(buf),
            Line::Gone => Err(std::io::ErrorKind::NotConnected.into()),
        }
    }
    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Line::Plain(s) => s.flush(),
            Line::Tls(s) => s.flush(),
            Line::Gone => Ok(()),
        }
    }
}

pub fn local(host: &str) -> bool {
    matches!(host, "127.0.0.1" | "localhost" | "::1")
}
