//! Matter over TCP: a `NetTcpStack` over the standard TCP sockets, with either `async-io` or
//! `async-io-mini`.

use core::future::{ready, Future};
use core::net::SocketAddr;

use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::os::fd::AsRawFd;

#[cfg(not(feature = "async-io-mini"))]
use async_io::Async;
#[cfg(feature = "async-io-mini")]
use async_io_mini::Async;

use esp_idf_svc::sys;

use rs_matter::error::Error;
use rs_matter::stack::tcp::{
    NetTcpStack, TcpConfig, TcpKeepAlive, TcpNetwork, TcpNetworkBuffers, TcpNetworkRead,
    TcpNetworkSocket, TcpNetworkSockets, TcpNetworkWrite,
};
use rs_matter::transport::network::tcp::FRAME_HDR_LEN;
use rs_matter::transport::MAX_RX_BUF_SIZE;
use rs_matter::utils::sync::MaybeSend;
use rs_matter::utils::timers::Duration;

/// The frame buffers of Matter over TCP, for its one connection.
pub type EspMatterTcpBuffers =
    TcpNetworkBuffers<{ MAX_RX_BUF_SIZE }, 1, { MAX_RX_BUF_SIZE + FRAME_HDR_LEN }>;

/// Matter over TCP, over the TCP sockets of ESP-IDF.
#[derive(Clone, Copy)]
pub struct EspMatterTcpStack<'a> {
    buffers: &'a EspMatterTcpBuffers,
    config: &'a TcpConfig,
}

impl<'a> EspMatterTcpStack<'a> {
    /// Create a new instance of the `EspMatterTcpStack` type.
    pub const fn new(buffers: &'a EspMatterTcpBuffers, config: &'a TcpConfig) -> Self {
        Self { buffers, config }
    }
}

impl<'a> NetTcpStack for EspMatterTcpStack<'a> {
    type Tcp<'t>
        = TcpNetwork<'a, EspMatterTcpListener, { MAX_RX_BUF_SIZE }, 1>
    where
        Self: 't;

    fn bind(
        &self,
        addr: SocketAddr,
    ) -> impl Future<Output = Result<Self::Tcp<'_>, Error>> + MaybeSend {
        ready(
            EspMatterTcpListener::bind(&addr)
                .and_then(|listener| TcpNetwork::new(listener, self.buffers, self.config)),
        )
    }

    fn supports_client(&self) -> bool {
        true
    }
}

/// The Matter-over-TCP listener of `EspMatterTcpStack`.
pub struct EspMatterTcpListener(Async<TcpListener>);

impl EspMatterTcpListener {
    fn bind(addr: &SocketAddr) -> Result<Self, Error> {
        Ok(Self(Async::<TcpListener>::bind(*addr)?))
    }
}

impl TcpNetworkSockets for EspMatterTcpListener {
    type Socket = EspMatterTcpSocket;

    async fn accept(&self) -> Result<(SocketAddr, Self::Socket), Error> {
        let (stream, addr) = self.0.accept().await?;

        Ok((addr, EspMatterTcpSocket::new(stream)?))
    }

    async fn connect(&self, addr: SocketAddr) -> Result<Self::Socket, Error> {
        EspMatterTcpSocket::new(Async::<TcpStream>::connect(addr).await?)
    }
}

/// The TCP stream socket of `EspMatterTcpStack`.
pub struct EspMatterTcpSocket(Async<TcpStream>);

impl EspMatterTcpSocket {
    fn new(stream: Async<TcpStream>) -> Result<Self, Error> {
        set_option(&stream, sys::IPPROTO_TCP, sys::TCP_NODELAY, 1)?;

        Ok(Self(stream))
    }
}

impl TcpNetworkSocket for EspMatterTcpSocket {
    type Read<'a>
        = EspMatterTcpReader<'a>
    where
        Self: 'a;

    type Write<'a>
        = EspMatterTcpWriter<'a>
    where
        Self: 'a;

    fn split(&mut self) -> (Self::Read<'_>, Self::Write<'_>) {
        (EspMatterTcpReader(&self.0), EspMatterTcpWriter(&self.0))
    }

    fn close(&mut self) -> impl Future<Output = Result<(), Error>> + MaybeSend {
        ready(
            self.0
                .get_ref()
                .shutdown(Shutdown::Both)
                .map_err(Into::into),
        )
    }

    fn set_keep_alive(&mut self, keep_alive: Option<TcpKeepAlive>) -> Result<(), Error> {
        let Some(keep_alive) = keep_alive else {
            return set_option(&self.0, sys::SOL_SOCKET, sys::SO_KEEPALIVE, 0);
        };

        set_option(&self.0, sys::SOL_SOCKET, sys::SO_KEEPALIVE, 1)?;
        set_option(
            &self.0,
            sys::IPPROTO_TCP,
            sys::TCP_KEEPIDLE,
            secs(keep_alive.idle),
        )?;
        set_option(
            &self.0,
            sys::IPPROTO_TCP,
            sys::TCP_KEEPINTVL,
            secs(keep_alive.interval),
        )?;
        set_option(
            &self.0,
            sys::IPPROTO_TCP,
            sys::TCP_KEEPCNT,
            keep_alive.retries.try_into().unwrap_or(i32::MAX),
        )
    }
}

/// Readable half of `EspMatterTcpSocket`.
pub struct EspMatterTcpReader<'a>(&'a Async<TcpStream>);

impl TcpNetworkRead for EspMatterTcpReader<'_> {
    async fn read(&mut self, buf: &mut [u8]) -> Result<usize, Error> {
        Ok(self.0.read_with(|mut stream| stream.read(buf)).await?)
    }
}

/// Writable half of `EspMatterTcpSocket`.
pub struct EspMatterTcpWriter<'a>(&'a Async<TcpStream>);

impl TcpNetworkWrite for EspMatterTcpWriter<'_> {
    async fn write(&mut self, buf: &[u8]) -> Result<usize, Error> {
        Ok(self.0.write_with(|mut stream| stream.write(buf)).await?)
    }
}

/// Set an integer option of a socket of lwIP. The options of `std` use the values of the
/// `libc` crate, which are not always those of lwIP.
fn set_option(socket: &impl AsRawFd, level: u32, name: u32, value: i32) -> Result<(), Error> {
    let result = unsafe {
        sys::lwip_setsockopt(
            socket.as_raw_fd(),
            level as _,
            name as _,
            &value as *const _ as *const _,
            core::mem::size_of::<i32>() as _,
        )
    };

    if result == -1 {
        Err(io::Error::last_os_error().into())
    } else {
        Ok(())
    }
}

/// `duration` in the whole seconds of the keep-alive options of lwIP, at least one.
fn secs(duration: Duration) -> i32 {
    duration.as_secs().clamp(1, i32::MAX as u64) as i32
}
