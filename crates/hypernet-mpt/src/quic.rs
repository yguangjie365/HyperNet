//! E3 原型：基于 quinn 的真实 QUIC 传输层。
//!
//! 重要边界：quinn 0.11 **不支持 RFC 10069 多路径**（见 quinn issue #2512，
//! 截至 2026-12 仍在讨论）。本原型采用「每条物理路径一条 QUIC 连接，
//! 服务端按 SessionId 关联并重组」的简化模型——验证了除「单连接多路径」
//! 之外的全部架构收益（真实加密、可靠传输、多路径聚合、断链迁移、统一出口）。
//!
//! 每条路径用一条 QUIC 单向 stream 承载 `MptFrame`（JSON 编码），
//! 帧边界由 stream 上的长度前缀分隔。

use std::net::SocketAddr;
use std::sync::Arc;

use anyhow::{Context, Result};
use quinn::{ClientConfig, Endpoint, ServerConfig};
use rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer};

use crate::codec::JsonFrameCodec;
use crate::frame::{FrameHeader, FrameKind, MptFrame};
use crate::traits::FrameCodec;

/// 协议 ALPN，用于区分 HyperNet E3 与其它 QUIC 服务。
pub const ALPN: &[u8] = b"hypernet-mpt-01";

/// 生成自签名证书并返回服务端配置 + 证书 DER（客户端信任它）。
pub fn server_config() -> Result<(ServerConfig, Vec<u8>)> {
    let cert = rcgen::generate_simple_self_signed(vec!["localhost".into()])
        .context("生成自签名证书失败")?;
    let cert_der = CertificateDer::from(cert.cert);
    let key = PrivatePkcs8KeyDer::from(cert.key_pair.serialize_der());
    let mut cfg = ServerConfig::with_single_cert(vec![cert_der.clone()], key.into())
        .context("构造 QUIC 服务端配置失败")?;
    let transport = Arc::get_mut(&mut cfg.transport).expect("transport Arc 唯一");
    transport.max_concurrent_uni_streams(64u32.into());
    Ok((cfg, cert_der.as_ref().to_vec()))
}

/// 构造信任指定 DER 证书的客户端配置。
pub fn client_config(cert_der: &[u8]) -> Result<ClientConfig> {
    let mut roots = rustls::RootCertStore::empty();
    roots.add(CertificateDer::from(cert_der.to_vec())).context("加载根证书失败")?;
    Ok(ClientConfig::with_root_certificates(Arc::new(roots))?)
}

/// 建立一个绑定到 `local` 的 QUIC 客户端端点。
pub fn client_endpoint(local: SocketAddr, cert_der: &[u8]) -> Result<Endpoint> {
    let mut ep = Endpoint::client(local).context("创建 QUIC 客户端端点失败")?;
    ep.set_default_client_config(client_config(cert_der)?);
    Ok(ep)
}

/// 建立一个 QUIC 服务端端点，返回端点与证书 DER。
pub fn server_endpoint(local: SocketAddr) -> Result<(Endpoint, Vec<u8>)> {
    let (cfg, cert) = server_config()?;
    let ep = Endpoint::server(cfg, local).context("创建 QUIC 服务端端点失败")?;
    Ok((ep, cert))
}

/// 在一条 QUIC 连接上打开单向 stream 并写入一个帧（带 4 字节长度前缀）。
pub async fn send_frame(
    conn: &quinn::Connection,
    codec: &JsonFrameCodec,
    frame: &MptFrame,
) -> Result<()> {
    let mut stream = conn.open_uni().await.context("打开 QUIC 单向 stream 失败")?;
    let bytes = codec.encode(frame)?;
    let len = bytes.len() as u32;
    stream.write_all(&len.to_be_bytes()).await.context("写入帧长度失败")?;
    stream.write_all(&bytes).await.context("写入帧内容失败")?;
    stream.finish().context("结束 QUIC stream 失败")?;
    Ok(())
}

/// 从 QUIC 单向 stream 读取一个帧（带长度前缀）。
pub async fn recv_frame(stream: &mut quinn::RecvStream, codec: &JsonFrameCodec) -> Result<MptFrame> {
    let mut len_buf = [0u8; 4];
    stream.read_exact(&mut len_buf).await.context("读取帧长度失败")?;
    let len = u32::from_be_bytes(len_buf) as usize;
    if len > 64 * 1024 {
        anyhow::bail!("QUIC 帧过大: {len}");
    }
    let mut buf = vec![0u8; len];
    stream.read_exact(&mut buf).await.context("读取帧内容失败")?;
    codec.decode(&buf)
}

/// 构造一个最小的数据帧（测试/原型用）。
pub fn data_frame(session: u64, path: u32, stream: u64, seq: u64, data: Vec<u8>) -> MptFrame {
    MptFrame::Data {
        header: FrameHeader { session, path, kind: FrameKind::StreamData },
        payload: crate::frame::DataPayload {
            stream,
            seq,
            fin: false,
            data,
        },
    }
}
