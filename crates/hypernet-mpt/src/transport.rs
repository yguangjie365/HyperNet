//! E3 原型：UDP 路径传输实现。
//!
//! 每个 `UdpPathTransport` 绑定一个本地地址（模拟一块物理网卡的源 IP），
//! 通过一个 UDP socket 收发 `MptFrame`。原型阶段用 JSON 编码，后续可换 QUIC。

use std::net::{SocketAddr, UdpSocket};
use std::time::Duration;

use anyhow::{Context, Result};

use crate::codec::JsonFrameCodec;
use crate::frame::MptFrame;
use crate::traits::{FrameCodec, PathTransport};

use crate::frame::PathId;

/// 绑定本地地址、连到远端地址的 UDP 路径。
pub struct UdpPathTransport {
    id: PathId,
    sock: UdpSocket,
    remote: SocketAddr,
    codec: JsonFrameCodec,
}

impl UdpPathTransport {
    /// 建立路径：绑定 `local`，后续发送到 `remote`。
    pub fn connect(id: PathId, local: SocketAddr, remote: SocketAddr) -> Result<Self> {
        let sock = UdpSocket::bind(local)
            .with_context(|| format!("UDP 路径 {id} bind {local} 失败"))?;
        sock.set_read_timeout(Some(Duration::from_millis(100)))?;
        Ok(Self { id, sock, remote, codec: JsonFrameCodec })
    }

    /// 服务端模式：绑定 `local` 接收，不预设远端（首个包决定对端）。
    pub fn listen(id: PathId, local: SocketAddr) -> Result<Self> {
        let sock = UdpSocket::bind(local)
            .with_context(|| format!("UDP 路径 {id} bind {local} 失败"))?;
        sock.set_read_timeout(Some(Duration::from_millis(100)))?;
        // 用一个占位 remote；服务端 recv_from 会更新它。
        Ok(Self { id, sock, remote: local, codec: JsonFrameCodec })
    }

    /// 当前远端地址（服务端收到首个包后更新）。
    pub fn remote_addr(&self) -> SocketAddr { self.remote }

    /// 实际绑定的本地地址（bind port=0 时由 OS 分配，测试需要读回）。
    pub fn sock_local_addr(&self) -> SocketAddr {
        self.sock.local_addr().expect("UDP local_addr")
    }

    /// 发送原始字节（测试用，绕过 FrameCodec 直接控制载荷）。
    pub fn send_raw(&self, bytes: &[u8], to: SocketAddr) -> Result<()> {
        self.sock.send_to(bytes, to).context("UDP send_raw 失败")?;
        Ok(())
    }

    /// 接收一帧，并返回发送方地址。
    pub fn recv_from(&self) -> Result<Option<(MptFrame, SocketAddr)>> {
        let mut buf = [0u8; 64 * 1024];
        match self.sock.recv_from(&mut buf) {
            Ok((n, from)) => {
                let frame = self.codec.decode(&buf[..n])?;
                Ok(Some((frame, from)))
            }
            Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => Ok(None),
            Err(e) => Err(e).context("UDP recv_from 失败"),
        }
    }

    /// 向指定地址发送一帧（服务端回包用）。
    pub fn send_to(&self, frame: &MptFrame, to: SocketAddr) -> Result<()> {
        let bytes = self.codec.encode(frame)?;
        self.sock.send_to(&bytes, to).context("UDP send_to 失败")?;
        Ok(())
    }
}

impl PathTransport for UdpPathTransport {
    fn id(&self) -> PathId { self.id }

    fn state(&self) -> crate::frame::PathState {
        crate::frame::PathState {
            id: self.id,
            validated: true,
            backup: false,
            rtt_ms: 0.0,
            loss_rate: 0.0,
            last_active_ms: 0,
        }
    }

    fn send(&self, frame: &MptFrame) -> Result<()> {
        self.send_to(frame, self.remote)
    }

    fn recv(&self) -> Result<Option<MptFrame>> {
        Ok(self.recv_from()?.map(|(f, _)| f))
    }

    fn close(&self) -> Result<()> {
        // UdpSocket 无显式 close；drop 时自动释放。原型阶段无需额外状态。
        Ok(())
    }
}
